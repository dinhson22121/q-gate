import { describe, test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const HTML_PATH = path.resolve(import.meta.dirname, "../src/api/assets/flows.html");

function loadFlowsHelpers() {
  const html = fs.readFileSync(HTML_PATH, "utf8");
  const match = html.match(/<script>([\s\S]*?)<\/script>/);
  assert.ok(match, "flows.html must contain an inline script");
  const sandbox = { globalThis: {} };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(match[1], sandbox);
  assert.ok(sandbox.QgateFlows, "QgateFlows helpers must be exposed");
  return sandbox.QgateFlows;
}

describe("stepSentence", () => {
  const api = loadFlowsHelpers();
  const titles = new Map([["s1", "Read initial stock"], ["s2", "Reserve stock"]]);

  test("describes open_page, click, and fill with role and label targets", () => {
    assert.equal(
      api.stepSentence({ action: { kind: "open_page", path: "/" } }, titles),
      "Open page /",
    );
    assert.equal(
      api.stepSentence({ action: { kind: "click", target: { role: { role: "button", name: "Reserve" } } } }, titles),
      "Click button Reserve",
    );
    assert.equal(
      api.stepSentence({ action: { kind: "fill", target: { label: { text: "Quantity" } }, value: "2" } }, titles),
      "Type 2 into Quantity",
    );
  });

  test("keeps secret placeholders verbatim in fill values", () => {
    assert.equal(
      api.stepSentence(
        { action: { kind: "fill", target: { label: { text: "Password" } }, value: "{{secret.password}}" } },
        titles,
      ),
      "Type {{secret.password}} into Password",
    );
  });

  test("describes api_call, remember, checks, and wait_until", () => {
    assert.equal(
      api.stepSentence({ action: { kind: "api_call", request: { method: "GET", path: "/api/stock" } } }, titles),
      "GET /api/stock",
    );
    assert.equal(
      api.stepSentence({ action: { kind: "remember", name: "before", step: "s1", pointer: "/stock" } }, titles),
      "Remember /stock of 'Read initial stock' as before",
    );
    assert.equal(
      api.stepSentence({ action: { kind: "check", check: { type: "text_visible", text: "Reserved 2" } } }, titles),
      "Check: text 'Reserved 2' is visible",
    );
    assert.equal(
      api.stepSentence({ action: { kind: "check", check: { type: "text_absent", text: "Old name" } } }, titles),
      "Check: text 'Old name' is not on the page",
    );
    assert.equal(
      api.stepSentence({ action: { kind: "check", check: { type: "status_is", step: "s2", status: 200 } } }, titles),
      "Check: status of 'Reserve stock' is 200",
    );
    assert.equal(
      api.stepSentence(
        {
          action: {
            kind: "check",
            check: { type: "value_is", step: "s1", pointer: "/stock", expected: { remembered: { name: "before", plus: -2 } } },
          },
        },
        titles,
      ),
      "Check: /stock of 'Read initial stock' equals before - 2",
    );
    assert.equal(
      api.stepSentence(
        {
          action: {
            kind: "check",
            check: { type: "value_is", step: "s1", pointer: "/ok", expected: { literal: { value: true } } },
          },
        },
        titles,
      ),
      "Check: /ok of 'Read initial stock' equals true",
    );
    assert.equal(
      api.stepSentence(
        {
          action: {
            kind: "wait_until",
            request: { method: "GET", path: "/api/job/1" },
            pointer: "/state",
            expected: { literal: { value: "done" } },
            timeout_secs: 30,
          },
        },
        titles,
      ),
      "Wait until /state of GET /api/job/1 equals 'done' (up to 30s)",
    );
  });

  test("falls back to raw JSON for unknown action, check, target, or expected", () => {
    const unknownAction = { kind: "mystery", foo: 1 };
    assert.equal(api.stepSentence({ action: unknownAction }, titles), JSON.stringify(unknownAction));

    const unknownCheck = { type: "custom_check", x: 2 };
    assert.equal(api.stepSentence({ action: { kind: "check", check: unknownCheck } }, titles), "Check: " + JSON.stringify(unknownCheck));

    const unknownTarget = { css: "#btn" };
    assert.equal(api.stepSentence({ action: { kind: "click", target: unknownTarget } }, titles), "Click " + JSON.stringify(unknownTarget));
  });
});

describe("stepRisk and flowRisk", () => {
  const api = loadFlowsHelpers();

  test("derives risk from declared risk, click, and HTTP method", () => {
    assert.equal(api.stepRisk({ action: { kind: "open_page", path: "/" } }), "read_only");
    assert.equal(api.stepRisk({ action: { kind: "click", target: { label: { text: "Go" } } } }), "writes");
    assert.equal(api.stepRisk({ action: { kind: "api_call", request: { method: "POST", path: "/x" } } }), "writes");
    assert.equal(api.stepRisk({ action: { kind: "api_call", request: { method: "DELETE", path: "/x" } } }), "dangerous");
    assert.equal(api.stepRisk({ risk: "dangerous", action: { kind: "open_page", path: "/" } }), "dangerous");
  });

  test("computes worst risk across a flow", () => {
    const flow = {
      title: "Mixed",
      steps: [
        { id: "1", title: "Open", action: { kind: "open_page", path: "/" } },
        { id: "2", title: "Delete", action: { kind: "api_call", request: { method: "DELETE", path: "/a" } } },
      ],
    };
    assert.equal(api.flowRisk(flow), "dangerous");
  });

  test("exposes API request headers and body details only when present", () => {
    assert.equal(api.stepDetails({ action: { kind: "api_call", request: { method: "GET", path: "/a" } } }), null);
    const details = api.stepDetails({
      action: {
        kind: "api_call",
        request: { method: "POST", path: "/a", headers: { "X-Auth": "{{secret.password}}" }, body: { qty: 2 } },
      },
    });
    assert.deepEqual(JSON.parse(JSON.stringify(details)), {
      headers: { "X-Auth": "{{secret.password}}" },
      body: { qty: 2 },
    });
  });
});

test("every POST and PUT of the page sends a JSON body", () => {
  const calls = fs.readFileSync(HTML_PATH, "utf8").match(/call\("(?:POST|PUT)",[^\n]*/g);
  assert.ok(calls.length >= 3);
  for (const line of calls) assert.match(line, /, \{.*\}\)/, line);
});
