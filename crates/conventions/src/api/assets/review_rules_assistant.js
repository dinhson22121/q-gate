function createAssistant({ $, el, replace, chip, call, words, scope, repos, applied }) {
  const PATH = "/api/policy/proposals";
  const MAX_CHARS = 8000;
  const GLOBAL = "global";
  const STATUS_CLASS = { draft: "warn", applied: "ok", rejected: "neutral" };
  const LINE_CLASS = { added: "added", removed: "removed", note: "note", context: "" };
  const WARNINGS = {
    endpoint: "changes where code, tickets or credentials are sent",
    mcp_command: "changes the program qgate runs with your Jira credentials",
    repo_checks: "changes whether qgate runs commands from repository files",
    webhook: "changes where review results are posted",
    output_location: "changes where qgate writes its report and rule files",
    check_commands: "adds or changes commands that qgate runs on your code",
    gate_loosening: "loosens the gate or review coverage: fewer problems will be examined or block a merge",
  };
  const panel = $("assistant");
  const description = $("description");
  let current = null;

  const time = (iso) => new Date(iso).toLocaleString();
  const send = (method, path, body) => call(method, path, body, "policy");
  const inputs = (name) => [...panel.querySelectorAll("[data-" + name + "]")];
  const setLocked = (locked) => panel.querySelectorAll("button").forEach((b) => { b.disabled = locked; });

  function showError(message) {
    $("assistant-error").hidden = !message;
    $("assistant-error").textContent = message || "";
  }

  async function busy(label, work) {
    showError("");
    $("assistant-busy").textContent = label;
    setLocked(true);
    try { await work(); } catch (err) { showError(err.message); }
    finally {
      $("assistant-busy").textContent = "";
      setLocked(false);
    }
  }

  const count = () => { $("description-count").textContent = description.value.length + " / " + MAX_CHARS; };

  function settingItem(change, index, editable) {
    const old = change.old === null ? "(hidden)" : JSON.stringify(change.old);
    return el("div", { class: "item" },
      el("label", { class: "head" },
        editable && el("input", { type: "checkbox", "data-setting": index, checked: true, onchange: renderConfirm }),
        el("span", { class: "title mono" }, change.path),
        change.sensitivity.map((s) => chip(words(s), "bad")),
        change.restart_required && chip("restart needed", "warn")),
      el("p", { class: "mono" }, old, " → ", JSON.stringify(change.new)),
      change.reason && el("p", { class: "muted" }, change.reason));
  }

  function targetSelect(index, own) {
    const options = [...new Set([...repos(), ...(own ? [own] : [])])];
    return el("label", {}, "Applies to", el("select", { "data-target": index },
      el("option", { value: GLOBAL, selected: !own }, "Every repository"),
      options.map((repo) => el("option", { value: "repo:" + repo, selected: repo === own }, repo))));
  }

  function ruleItem(rule, index, editable, own) {
    const edits = rule.action === "edit";
    return el("div", { class: "item" },
      el("label", { class: "head" },
        editable && el("input", { type: "checkbox", "data-rule": index, checked: true }),
        el("span", { class: "title" }, rule.title),
        chip(edits ? "edits " + rule.replaces[0] : "new", "info")),
      el("p", {}, rule.description),
      el("p", { class: "muted" }, "Files: ", el("span", { class: "mono" }, rule.scope_globs.length ? rule.scope_globs.join(", ") : "all files")),
      rule.reason && el("p", { class: "muted" }, rule.reason),
      editable && el("div", { class: "row" },
        edits ? el("span", { class: "muted" }, "Applies to: " + (own || "every repository")) : targetSelect(index, own),
        el("label", {}, "Status", el("select", { "data-rule-status": index },
          el("option", { value: "approved" }, "Approved: used from the next review"),
          el("option", { value: "proposed" }, "Proposed: decide later")))));
  }

  const chosenSettings = () => inputs("setting").filter((c) => c.checked).map((c) => Number(c.dataset.setting));

  function renderConfirm() {
    const box = $("confirm-box");
    if (!box || !current) return;
    const sensitive = chosenSettings().map((i) => current.proposal.content.settings[i]).filter((c) => c.sensitivity.length);
    box.hidden = !sensitive.length;
    replace($("confirm-list"), sensitive.map((c) => el("li", {}, el("span", { class: "mono" }, c.path), ": ",
      c.sensitivity.map((s) => WARNINGS[s] || words(s)).join("; "))));
  }

  function notices(view) {
    const { proposal } = view;
    const { outcome } = proposal;
    const draft = proposal.status === "draft";
    return [
      draft && view.stale && el("p", { class: "banner warn" },
        "The settings changed since this proposal was made (v" + proposal.settings_version + " → v" + view.current_settings_version + "). Check it again before approving."),
      draft && view.expired && el("p", { class: "banner warn" }, "This proposal expired. Check it again or describe the change anew."),
      draft && (view.stale || view.expired) && el("button", { type: "button", onclick: repreview }, "Check again"),
      outcome && el("p", { class: "banner " + (outcome.errors.length ? "warn" : "info") }, [
        outcome.settings_version && "Settings saved as version " + outcome.settings_version + ".",
        outcome.rules_written.length && "Rules saved: " + outcome.rules_written.join(", ") + ".",
        outcome.restart_required.length && "Restart needed for: " + outcome.restart_required.join(", ") + ".",
        ...outcome.errors,
      ].filter(Boolean).join(" ")),
    ];
  }

  function diff(sections) {
    return sections.length ? el("details", {}, el("summary", {}, "Exact changes"),
      sections.map((section) => [el("h4", {}, section.title),
        el("pre", { class: "diff" }, section.lines.map((l) => el("span", { class: LINE_CLASS[l.kind] }, l.text || " ")))])) : null;
  }

  const group = (title, items) => (items.length ? [el("h4", {}, title), items] : null);

  function renderProposal(view) {
    current = view;
    const { proposal } = view;
    const { content } = proposal;
    const draft = proposal.status === "draft";
    const editable = draft && !view.expired && !view.stale;
    const nothing = !content.settings.length && !content.rules.length;
    $("dry-run").hidden = true;
    $("proposal").hidden = false;
    replace($("proposal"),
      el("div", { class: "rule-head" },
        el("h3", { class: "title" }, "Proposal #" + proposal.id),
        chip(proposal.status, STATUS_CLASS[proposal.status]),
        el("span", { class: "muted" }, time(proposal.created_at) + " · " + (proposal.repo || "global"))),
      notices(view),
      el("p", {}, content.summary || "No summary."),
      nothing && el("p", { class: "empty" }, "Nothing in the description maps to a qgate rule, gate setting or check."),
      group("Rules", content.rules.map((r, i) => ruleItem(r, i, editable, proposal.repo))),
      group("Gate, checks and settings (every repository)", content.settings.map((s, i) => settingItem(s, i, editable))),
      group("Not applicable", content.rejected.map((r) => el("p", { class: "muted" }, chip(r.kind, "neutral"), " ", el("span", { class: "mono" }, r.subject), ": " + r.reason))),
      group("Cannot be automated", content.unsupported.map((u) => el("p", { class: "muted" }, u))),
      diff(view.preview),
      el("div", { class: "banner bad confirm", id: "confirm-box", hidden: true },
        el("strong", {}, "Sensitive changes need your explicit confirmation:"),
        el("ul", { id: "confirm-list" }),
        el("label", {}, el("input", { type: "checkbox", id: "confirm-sensitive" }), "I understand and want to apply these changes.")),
      draft && el("div", { class: "row" },
        editable && !nothing && el("button", { type: "button", class: "primary", onclick: approve }, "Approve selected"),
        el("button", { type: "button", class: "ghost", onclick: reject }, "Reject"),
        el("button", { type: "button", onclick: dryRun }, "Dry-run on past reviews")));
    renderConfirm();
  }

  const act = (name) => PATH + "/" + current.proposal.id + "/" + name;

  function chosenRules() {
    return inputs("rule").filter((c) => c.checked).map((c) => {
      const index = Number(c.dataset.rule);
      const status = panel.querySelector('[data-rule-status="' + index + '"]').value;
      const target = panel.querySelector('[data-target="' + index + '"]');
      if (!target) return { index, status };
      const own = target.value === GLOBAL ? { scope: GLOBAL } : { scope: "repository", repo: target.value.slice("repo:".length) };
      return { index, status, target: own };
    });
  }

  const approve = () => busy("Applying…", async () => {
    const body = { settings: chosenSettings(), rules: chosenRules(), confirm_sensitive: $("confirm-sensitive").checked };
    renderProposal(await send("POST", act("approve"), body));
    await Promise.all([applied(), loadRecent()]);
  });

  const reject = () => busy("Rejecting…", async () => {
    renderProposal(await send("POST", act("reject")));
    await loadRecent();
  });

  const repreview = () => busy("Checking again…", async () => {
    renderProposal(await send("POST", act("repreview")));
    await loadRecent();
  });

  const dryRun = () => busy("Replaying past reviews…", async () => renderDryRun(await send("GET", act("dry-run"))));

  const verdict = (passed) => el("td", {}, chip(passed ? "pass" : "fail", passed ? "ok" : "bad"));

  function renderDryRun(report) {
    $("dry-run").hidden = false;
    replace($("dry-run"),
      el("h3", {}, "Dry-run"),
      el("p", {}, "Replayed " + report.evaluated + " review(s)" + (report.skipped ? " (" + report.skipped + " without a report skipped)" : "") + ": ",
        chip(report.pass_to_fail + " pass → fail", report.pass_to_fail ? "bad" : "neutral"), " ",
        chip(report.fail_to_pass + " fail → pass", report.fail_to_pass ? "warn" : "neutral")),
      report.drifted ? el("p", { class: "muted" }, report.drifted + " review(s) would already be decided differently with today's settings.") : null,
      report.caveats.map((c) => el("p", { class: "muted" }, c)),
      report.flips.length ? el("div", { class: "table-wrap" }, el("table", {},
        el("thead", {}, el("tr", {}, ["Review", "Repository", "When", "Recorded", "Now", "With proposal"].map((h) => el("th", { scope: "col" }, h)))),
        el("tbody", {}, report.flips.map((f) => el("tr", {},
          el("td", {}, el("a", { href: "/#run=" + f.run_id }, "#" + f.run_id)),
          el("td", {}, f.repo_name),
          el("td", {}, time(f.created_at)),
          verdict(f.recorded_passed), verdict(f.before_passed), verdict(f.after_passed))))))
        : el("p", { class: "empty" }, "No review would change outcome."));
  }

  const open = (id) => busy("Loading…", async () => renderProposal(await send("GET", PATH + "/" + encodeURIComponent(id))));

  async function loadRecent() {
    const { proposals } = await send("GET", PATH);
    replace($("recent"), proposals.length
      ? proposals.map((p) => el("div", { class: "recent-row" },
        el("button", { type: "button", class: "ghost", onclick: () => open(p.id) }, "#" + p.id),
        chip(p.status, STATUS_CLASS[p.status]),
        el("span", { class: "muted" }, time(p.created_at) + " · " + (p.repo || "global")),
        el("span", {}, p.summary)))
      : el("p", { class: "empty" }, "No proposals yet."));
  }

  const propose = () => busy("Drafting a proposal… this can take a minute.", async () => {
    renderProposal(await send("POST", PATH, { description: description.value, repo: scope() || null }));
    await loadRecent();
  });

  function setScope() {
    $("assistant-scope").textContent = "Rules go to " + (scope() || "every repository") + " unless you choose otherwise in the proposal.";
  }

  function prefill(text) {
    description.value = text;
    count();
    description.focus();
  }

  description.addEventListener("input", count);
  $("propose").addEventListener("click", propose);
  count();
  loadRecent().catch((err) => replace($("recent"), el("p", { class: "empty" }, "Could not load proposals: " + err.message)));
  return { open, prefill, setScope };
}
