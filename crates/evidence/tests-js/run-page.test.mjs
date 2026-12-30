import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const here = dirname(fileURLToPath(import.meta.url));
const page = readFileSync(join(here, "..", "src", "api", "assets", "evidence-run.html"), "utf8");
const script = page.match(/<script>([\s\S]*?)<\/script>/)[1];

function stubNode() {
  return {
    textContent: "",
    hidden: false,
    dataset: {},
    className: "",
    addEventListener() {},
    append() {},
    replaceChildren() {},
    setAttribute() {},
    select() {},
    remove() {},
  };
}

function loadPage() {
  const sandbox = {
    location: { pathname: "/evidence/runs/7" },
    document: { getElementById: stubNode, createElement: stubNode, addEventListener() {}, hidden: false },
    navigator: {},
    fetch: () => new Promise(() => {}),
    AbortSignal,
    setTimeout,
    clearTimeout,
  };
  vm.createContext(sandbox);
  vm.runInContext(script, sandbox);
  return (expression) => vm.runInContext(expression, sandbox);
}

const api = loadPage();

const run = {
  ticket: "QES-100",
  environment: "dev",
  status: "blocked",
  folder: "QES-100/2026-12-30-0900",
  started_at: "2026-12-30T09:00:00Z",
  finished_at: "2026-12-30T09:05:00Z",
};

const passedPart = {
  label: "QES-101",
  outcome: "passed",
  files: [
    { name: "01-get.png", kind: "png", size: 10 },
    { name: "run.webm", kind: "webm", size: 10 },
    { name: "trace.zip", kind: "zip", size: 10 },
    { name: "result.json", kind: "json", size: 10 },
  ],
};

const failedPart = {
  label: "QES-102",
  outcome: "failed",
  files: [{ name: "02-order.png", kind: "png", size: 10 }],
};

const blockedPart = {
  label: "E2E",
  outcome: "blocked",
  files: [{ name: "reason.json", kind: "json", size: 10 }],
};

const failedResult = {
  title: "Buy",
  outcome: "failed",
  timed_out: false,
  steps: [
    { id: "open", title: "Open the shop", outcome: "passed", message: null, duration_ms: 12, evidence: [] },
    { id: "order", title: "Create the order", outcome: "failed", message: "status 500", duration_ms: 320, evidence: [] },
  ],
  not_run: [{ id: "check", title: "Order accepted" }],
};

const results = {
  "QES-101": { result: null, reason: null },
  "QES-102": { result: failedResult, reason: null },
  E2E: { result: null, reason: "flow not approved" },
};

test("joins the host path and the run folder with a single slash", () => {
  const joinPath = api("joinPath");

  assert.equal(joinPath("/home/me/.qgate/evidence/", "/QES-100/run"), "/home/me/.qgate/evidence/QES-100/run");
  assert.equal(joinPath("/home/me/.qgate/evidence", "QES-100/run"), "/home/me/.qgate/evidence/QES-100/run");
});

test("treats a leading slash or a drive letter as absolute and nothing else", () => {
  const isAbsolutePath = api("isAbsolutePath");

  assert.equal(isAbsolutePath("/home/me/evidence"), true);
  assert.equal(isAbsolutePath("C:\\qgate\\evidence"), true);
  assert.equal(isAbsolutePath("./evidence"), false);
  assert.equal(isAbsolutePath(null), false);
});

test("copies the joined absolute path, or the bare folder when no host path is known", () => {
  const copyPathValue = api("copyPathValue");

  assert.equal(copyPathValue("/home/me/evidence", "QES-100/run"), "/home/me/evidence/QES-100/run");
  assert.equal(copyPathValue("./evidence", "QES-100/run"), "./evidence/QES-100/run");
  assert.equal(copyPathValue(null, "QES-100/run"), "QES-100/run");
});

test("formats durations in milliseconds below one second and in seconds above", () => {
  const formatDuration = api("formatDuration");

  assert.equal(formatDuration(0), "0 ms");
  assert.equal(formatDuration(999), "999 ms");
  assert.equal(formatDuration(1500), "1.5 s");
  assert.equal(formatDuration(undefined), "—");
});

test("finds the first failed or blocked step", () => {
  const failingStep = api("failingStep");

  assert.equal(failingStep(failedResult).id, "order");
  assert.equal(failingStep({ steps: [{ outcome: "passed" }] }), null);
});

test("summary lists each part with its failing step, files and folder", () => {
  const summaryText = api("summaryText");
  const folder = "/home/me/evidence/QES-100/run";

  const text = summaryText(run, [passedPart, failedPart, blockedPart], results, folder);

  const lines = text.split("\n");
  assert.equal(lines[0], "Ticket: QES-100");
  assert.equal(lines[1], "Status: blocked");
  assert.equal(lines[2], "Environment: dev");
  assert.equal(lines[3], "Started: " + new Date(run.started_at).toLocaleString());
  assert.equal(lines[4], "Finished: " + new Date(run.finished_at).toLocaleString());
  assert.ok(lines.includes("QES-101: passed"));
  assert.ok(lines.includes("  Files: 01-get.png, run.webm, trace.zip"));
  assert.ok(lines.includes("QES-102: failed"));
  assert.ok(lines.includes("  Failed step: Create the order - status 500"));
  assert.ok(lines.includes("E2E: blocked"));
  assert.ok(lines.includes("  Reason: flow not approved"));
  assert.equal(lines.at(-1), "Folder: " + folder);
});

test("summary marks a part that never ran as not run and leaves out json files", () => {
  const summaryText = api("summaryText");
  const notRunPart = { label: "QES-103", outcome: null, files: [{ name: "result.json", kind: "json", size: 1 }] };

  const text = summaryText(run, [notRunPart], {}, "./evidence/QES-100/run");

  assert.ok(text.includes("QES-103: not run"));
  assert.ok(text.includes("  Files: none"));
  assert.ok(!text.includes("result.json"));
});
