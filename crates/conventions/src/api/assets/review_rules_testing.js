function createTesting({ $, el, replace, chip, call, attempt, scope, scored }) {
  const POLL_MS = 5000;
  const HASH_CHARS = 12;
  const EMPTY = { rules: [], baseline: null, last_run: null };
  const METRICS = [["Precision", "precision"], ["Recall", "recall"], ["F1", "f1"], ["AC accuracy", "ac_accuracy"]];
  let scores = EMPTY;
  let runs = [];
  let timer = null;
  let seq = 0;

  const list = (value) => (Array.isArray(value) ? value : []);
  const isNum = (value) => typeof value === "number" && Number.isFinite(value);
  const pct = (value) => (isNum(value) ? (value * 100).toFixed(1) + "%" : "–");
  const spread = (value, sd) => pct(value) + (isNum(value) && isNum(sd) && sd > 0 ? " ±" + (sd * 100).toFixed(1) : "");
  const usd = (value) => (isNum(value) ? "$" + value.toFixed(2) : "–");
  const time = (iso) => new Date(iso).toLocaleString();
  const short = (hash) => String(hash || "").slice(0, HASH_CHARS);
  const normal = (title) => title.split(/[^\p{L}\p{N}]+/u).filter(Boolean).join(" ").toLowerCase();
  const send = (method, path, body) => call(method, path, body, "eval");

  function table(heads, rows) {
    return el("div", { class: "table-wrap" }, el("table", {},
      el("thead", {}, el("tr", {}, heads.map((h) => el("th", { scope: "col" }, h)))), el("tbody", {}, rows)));
  }
  const row = (...cells) => el("tr", {}, cells.map((c) => el("td", {}, c)));
  const counts = (c) => "caught " + c.tp + " · missed " + c.fn + " · false alarms " + c.fp + " · unlabeled " + c.unlabeled;
  const scoreClass = (part) => "score " + (part.caught === part.total ? "good" : "low");

  function score(rule, source) {
    const wanted = source === "global" ? "global" : "repository";
    const found = scores.rules.find((r) => r.scope === wanted && normal(r.title) === normal(rule.title));
    return found && found.total
      ? el("span", { class: scoreClass(found) }, "caught " + found.caught + "/" + found.total)
      : el("span", { class: "score" }, "not tested yet");
  }

  function renderBaseline() {
    const { baseline } = scores;
    const part = (name, value) => el("div", { class: "stat" },
      el("div", { class: "value " + (value.total ? scoreClass(value) : "") }, value.total ? value.caught + "/" + value.total : "–"),
      el("div", { class: "name" }, name));
    replace($("baseline"), baseline ? el("div", { class: "stats" },
      part("Bugs caught", baseline.bugs), part("Security caught", baseline.security),
      el("div", { class: "stat" }, el("div", { class: "value" }, baseline.false_alarms), el("div", { class: "name" }, "False alarms")))
      : el("p", { class: "empty" }, "Not tested yet."));
  }

  function provenance(p) {
    return p && el("span", { class: "mono" }, [p.model, "CLI " + (p.cli_version || p.claude_cli_version || ""), "prompt " + short(p.prompt_hash)].join(" · "));
  }

  function renderStatus(status) {
    const { latest } = status;
    const unmeasured = list(status.models).filter((m) => !m.has_eval);
    $("test-all").disabled = Boolean(status.running);
    replace($("test-status"),
      status.running && el("p", { class: "banner info" }, "Testing the rules… this page refreshes when it is done."),
      !status.running && status.last_error && el("p", { class: "banner bad" }, "The last test run failed: " + status.last_error),
      latest && status.regression && el("p", { class: "banner bad" }, "The latest run is worse than the one before. Open it below to see what was lost."),
      latest && !status.matches_current && el("p", { class: "banner warn" }, (status.note || "The current model or prompt has not been tested") + "."),
      unmeasured.length > 0 && el("p", { class: "banner warn" }, "In use but never tested with this CLI version and prompt: " +
        unmeasured.map((m) => m.model + (list(m.repos).length ? " (" + m.repos.join(", ") + ")" : "")).join("; ") + "."),
      latest && el("p", { class: "muted" }, "Last full run: " + time(latest.created_at) + " ", provenance(latest.provenance)));
  }

  function renderRuns(selected) {
    replace($("runs"), runs.length ? table(["Run", "Date", "Model", "Cases × runs", "Precision", "Recall", "F1", "AC accuracy", "Cost", ""],
      runs.map((run) => row(
        el("button", { type: "button", class: "ghost", "aria-pressed": String(run.id === selected), onclick: attempt(() => openRun(run.id)) }, "#" + run.id),
        time(run.created_at), run.provenance ? run.provenance.model : "–",
        run.case_count + " × " + run.runs_per_case + (run.with_tests ? " + tests" : ""),
        pct(run.summary.precision), pct(run.summary.recall), spread(run.summary.f1, run.summary.f1_stddev), pct(run.summary.ac_accuracy), usd(run.cost_usd),
        [run.partial && chip("partial", "info"), run.regression && chip("regression", "bad")])))
      : el("div", { class: "empty-state" }, el("div", { class: "art eval", "aria-hidden": "true" }), el("p", { class: "title" }, "No test runs yet")));
  }

  function comparison(cmp) {
    if (!cmp) return el("p", { class: "muted" }, "No earlier run to compare with.");
    const points = (value) => (isNum(value) ? (value > 0 ? "+" : "") + (value * 100).toFixed(1) + " pp" : "–");
    const notes = [
      ["regression", "bad", list(cmp.regressions)],
      ["lost catch", "bad", list(cmp.lost_catches).map((l) => l.case_id + ": " + l.label)],
      ["lost criterion", "bad", list(cmp.lost_criteria).map((l) => l.case_id + " AC " + l.index + ": " + l.text)],
      ["changed", "warn", list(cmp.provenance_changes)],
      ["case edited, not compared", "warn", list(cmp.changed_cases)],
      ["only in this run", "info", list(cmp.only_in_current)],
      ["only in the earlier run", "info", list(cmp.only_in_baseline)],
      ["note", "neutral", list(cmp.notes)],
    ];
    return [
      el("p", {}, chip(cmp.regressed ? "regressed" : "no regression", cmp.regressed ? "bad" : "ok"), " compared with run #" + cmp.baseline_id + ", allowed drop " + pct(cmp.max_drop)),
      table(["Metric", "Earlier", "This run", "Change"], METRICS.map(([label, key]) =>
        row(label, pct((cmp.baseline || {})[key]), pct((cmp.current || {})[key]), points((cmp.deltas || {})[key])))),
      notes.flatMap(([label, cls, items]) => items.map((text) => el("p", {}, chip(label, cls), " " + text))),
    ];
  }

  function caseRow(c) {
    const wrong = list(c.criteria_detail).filter((d) => !d.correct);
    return row(el("span", { class: "mono" }, c.case_id), counts(c.counts), pct(c.f1),
      list(c.expected).map((e) => [chip((e.caught ? "caught " : "missed ") + e.label, e.caught ? "ok" : "bad"), " "]),
      wrong.map((d) => el("div", {}, "AC " + d.index + " expected " + d.expect + ": " + d.text)), usd(c.cost_usd));
  }

  async function openRun(id) {
    const run = await call("GET", "/api/eval/runs/" + id);
    renderRuns(id);
    const byCategory = Object.entries(run.metrics.by_category || {}).sort(([a], [b]) => a.localeCompare(b));
    replace($("run-detail"),
      el("h3", {}, "Run #" + run.id), el("p", { class: "muted" }, time(run.created_at) + " · " + usd(run.metrics.cost_usd) + " ", provenance(run.provenance)),
      el("h4", {}, "Comparison"), comparison(run.comparison),
      el("h4", {}, "By category"), table(["Category", "Counts", "Precision", "Recall", "F1"],
        byCategory.map(([name, m]) => row(name, counts(m.counts), pct(m.precision), pct(m.recall), pct(m.f1)))),
      el("h4", {}, "By case"), table(["Case", "Counts", "F1", "Expected findings", "Wrong criteria", "Cost"], list(run.metrics.cases).map(caseRow)));
  }

  async function load() {
    clearTimeout(timer);
    const turn = ++seq;
    const repo = scope();
    const [found, status, listing] = await Promise.all([
      call("GET", "/api/eval/rules" + (repo ? "?repo=" + encodeURIComponent(repo) : "")),
      call("GET", "/api/eval/status"),
      call("GET", "/api/eval/runs"),
    ]);
    if (turn !== seq) return;
    scores = { ...EMPTY, ...found };
    runs = list(listing.runs);
    renderBaseline();
    renderStatus(status);
    renderRuns(null);
    scored();
    if (status.running) timer = setTimeout(attempt(load), POLL_MS);
  }

  function ask() {
    const repo = scope();
    const start = attempt(async () => {
      replace($("test-confirm"));
      await send("POST", "/api/eval/runs", { repo: repo || null, confirm_cost: true });
      await load();
    });
    replace($("test-confirm"), el("div", { class: "banner warn confirm", role: "alert" },
      el("p", {}, repo ? "This runs the learned and approved test cases of " + repo + " with Claude and uses your quota."
        : "This reviews every test case of every repository, and the baseline, with Claude. It can take a while and uses your quota."),
      el("div", { class: "row" },
        el("button", { type: "button", class: "primary", onclick: start }, "Start testing"),
        el("button", { type: "button", class: "ghost", onclick: () => replace($("test-confirm")) }, "Cancel"))));
  }

  $("test-all").addEventListener("click", ask);
  return { load, score };
}

function createLearning({ $, el, replace, call, attempt, scope, learned }) {
  const POLL_MS = 3000;
  const PATH = "/api/eval/learn";
  const STEPS = { rules: "Step 1 of 2: reading the repository and drafting rules…", cases: "Step 2 of 2: writing test cases for the rules…" };
  let timer = null;
  let running = false;
  let seq = 0;
  const usd = (value) => "$" + value.toFixed(2);

  const start = (casesOnly) => attempt(async () => {
    replace($("learn-confirm"));
    await call("POST", PATH, { repo: scope(), cases_only: casesOnly }, "eval");
    await load();
  });

  function render(view) {
    const retry = !view.step && (view.last_error || view.without_case.length > 0);
    $("learn").disabled = Boolean(view.step);
    replace($("learn-status"),
      view.step && el("p", { class: "banner info" }, STEPS[view.step]),
      !view.step && view.last_error && el("p", { class: "banner bad" }, "Learning stopped: " + view.last_error + ". Rules already found are kept."),
      view.learned_at && el("p", { class: "muted" }, "Learned " + new Date(view.learned_at).toLocaleString() + " · " + view.cases + " test case(s) · rules " +
        usd(view.rules_cost_usd) + ", cases " + usd(view.cases_cost_usd)),
      !view.step && view.without_case.length > 0 && el("details", {}, el("summary", {}, view.without_case.length + " rule(s) without a test case"),
        el("ul", {}, view.without_case.map((title) => el("li", {}, title)))),
      retry && el("button", { type: "button", onclick: start(true) }, "Write the missing test cases"));
  }

  async function load() {
    clearTimeout(timer);
    const turn = ++seq;
    const repo = scope();
    replace($("learn-confirm"));
    if (!repo) {
      running = false;
      replace($("learn-status"));
      return;
    }
    $("learn").disabled = true;
    let view;
    try {
      view = await call("GET", PATH + "?repo=" + encodeURIComponent(repo));
    } catch (err) {
      if (turn === seq) replace($("learn-status"), el("p", { class: "muted" }, "qgate cannot learn from this repository: " + err.message + "."));
      return;
    }
    if (turn !== seq) return;
    render(view);
    const finished = running && !view.step;
    running = Boolean(view.step);
    if (running) timer = setTimeout(attempt(load), POLL_MS);
    if (finished) await learned();
  }

  $("learn").addEventListener("click", () => replace($("learn-confirm"), el("div", { class: "banner warn confirm", role: "alert" },
    el("p", {}, "qgate reads a sample of the code with Claude, proposes rules and writes a test case for each. This uses your quota. Proposed rules block nothing until you approve them."),
    el("div", { class: "row" },
      el("button", { type: "button", class: "primary", onclick: start(false) }, "Learn from this repository"),
      el("button", { type: "button", class: "ghost", onclick: () => replace($("learn-confirm")) }, "Cancel")))));
  return { load };
}
