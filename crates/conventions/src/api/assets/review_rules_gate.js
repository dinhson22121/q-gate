function createGate({ $, el, replace, call, words, attempt }) {
  const SEVERITIES = ["info", "minor", "major", "critical"];
  const CONFIDENCE = ["low", "medium", "high"];
  const CATEGORIES = ["security", "correctness", "concurrency", "data_loss", "performance", "error_handling", "maintainability", "testing", "architecture"];
  const SWITCHES = [
    ["fail_on_unmet_criteria", "Fail when an acceptance criterion is not met"],
    ["fail_on_incomplete", "Fail when a review is incomplete"],
    ["require_reproduce_for_critical", "Critical findings need a reproduction"],
  ];
  const UNVERIFIABLE = [["strict", "Block the merge"], ["advisory", "Never block"]];
  const lines = (text) => text.split("\n").map((s) => s.trim()).filter(Boolean);

  function selectField(label, options, value, disabled) {
    const select = el("select", { disabled }, options.map(([key, text]) => el("option", { value: key, selected: key === value }, text)));
    return { select, node: el("label", {}, label, select) };
  }

  function checkField(label, checked, disabled) {
    const input = el("input", { type: "checkbox", checked, disabled });
    return { input, node: el("label", {}, input, label) };
  }

  function checkCard(check, disabled, remove) {
    const text = (value, type) => el("input", { type, value, autocomplete: "off", spellcheck: "false", disabled });
    const area = (value) => {
      const node = el("textarea", { rows: "2", spellcheck: "false", disabled });
      node.value = (value || []).join("\n");
      return node;
    };
    const name = text(check.name || "", "text");
    const timeout = text(check.timeout_secs || "", "number");
    const command = area(check.command);
    const whenFiles = area(check.when_files);
    const required = checkField("Required: a failing run blocks the merge", check.required, disabled);
    const read = () => {
      const label = name.value.trim() || "A new check";
      const args = lines(command.value);
      if (!name.value.trim()) throw new Error("Every check needs a name.");
      if (!args.length) throw new Error(label + " needs a command.");
      if (!/^\d+$/.test(timeout.value.trim())) throw new Error(label + " needs a timeout in whole seconds.");
      return { name: name.value.trim(), command: args, required: required.input.checked, timeout_secs: Number(timeout.value), when_files: lines(whenFiles.value) };
    };
    const node = el("details", { class: "item", open: !check.name },
      el("summary", {}, check.name || "New check", check.required && " · required"),
      el("div", { class: "gate-grid" }, el("label", {}, "Name", name), el("label", {}, "Timeout (seconds)", timeout)),
      el("label", {}, "Command (one argument per line)", command),
      el("label", {}, "Run only if one of these files exists (one per line, blank = always)", whenFiles),
      el("div", { class: "checks" }, required.node),
      el("div", { class: "row" }, el("button", { type: "button", class: "ghost", disabled, onclick: remove }, "Remove check")));
    return { node, read };
  }

  function render(settings) {
    const { gate } = settings.config;
    const lockedFields = new Set(settings.locked.concat(settings.admin_only).map((f) => f.field));
    const isLocked = (path) => lockedFields.has(path);
    const options = (values) => values.map((v) => [v, words(v)]);
    const failOn = selectField("Block a merge at severity", options(SEVERITIES), gate.fail_on, isLocked("gate.fail_on"));
    const confidence = selectField("Minimum confidence", options(CONFIDENCE), gate.min_confidence, isLocked("gate.min_confidence"));
    const unverifiable = selectField("Findings that cannot be verified", UNVERIFIABLE, gate.unverifiable, isLocked("gate.unverifiable"));
    const categories = CATEGORIES.map((c) => [c, checkField(words(c), gate.categories.includes(c), isLocked("gate.categories"))]);
    const switches = SWITCHES.map(([name, label]) => [name, checkField(label, gate[name], isLocked("gate." + name))]);
    const checksLocked = isLocked("checks");
    const list = el("div", {});
    const confirmSlot = el("div", {});
    let checks = [];

    function addCheck(check) {
      const card = checkCard(check, checksLocked, () => {
        checks = checks.filter((c) => c !== card);
        card.node.remove();
      });
      checks = [...checks, card];
      list.append(card.node);
    }
    (settings.config.checks || []).forEach(addCheck);

    async function send(confirmed) {
      const editedChecks = checks.map((card) => card.read());
      const fresh = await call("GET", "/api/settings");
      const edited = {
        ...fresh.config.gate,
        fail_on: failOn.select.value,
        min_confidence: confidence.select.value,
        unverifiable: unverifiable.select.value,
        categories: categories.filter(([, field]) => field.input.checked).map(([name]) => name),
        ...Object.fromEntries(switches.map(([name, field]) => [name, field.input.checked])),
      };
      const config = { ...fresh.config, gate: edited, checks: checksLocked ? fresh.config.checks : editedChecks };
      const result = await call("PUT", "/api/settings", { config, webhook: { action: "keep" }, confirm_loosening: confirmed }, "settings");
      render(result.settings);
    }

    const save = attempt(async () => {
      replace(confirmSlot);
      try {
        await send(false);
      } catch (err) {
        if (err.code !== "loosening_unconfirmed") throw err;
        replace(confirmSlot, el("div", { class: "banner warn confirm", role: "alert" },
          "This change can lower the quality of reviews:",
          el("ul", {}, (err.loosening || []).map((item) => el("li", {}, item))),
          el("button", { type: "button", class: "danger", onclick: attempt(() => send(true)) }, "Save anyway")));
      }
    });

    replace($("gate"),
      el("div", { class: "gate-grid" }, failOn.node, confidence.node, unverifiable.node),
      el("fieldset", {}, el("legend", {}, "Categories that can block"), el("div", { class: "checks" }, categories.map(([, field]) => field.node))),
      el("fieldset", {}, el("legend", {}, "Also block"), el("div", { class: "checks" }, switches.map(([, field]) => field.node))),
      el("fieldset", {}, el("legend", {}, "Checks: commands run on every review"), list,
        el("button", { type: "button", disabled: checksLocked, onclick: () => addCheck({}) }, "Add check")),
      (checksLocked || [...lockedFields].some((f) => f.startsWith("gate."))) && el("p", { class: "muted" }, "Greyed-out fields are set in qgate.env or by an administrator."),
      el("div", { class: "row" },
        el("button", { type: "button", class: "primary", onclick: save }, "Save gate and checks"),
        el("a", { href: "/settings" }, "Version history and rollback are in Settings")),
      confirmSlot);
  }

  const load = () => call("GET", "/api/settings").then(render)
    .catch((err) => replace($("gate"), el("p", { class: "empty" }, "Could not load the gate: " + err.message)));
  return { load };
}
