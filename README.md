# qgate

## Overview

qgate is a local quality gate for your git repositories. It runs on your machine (macOS, Windows or Linux with
Docker) as **four containers**: `qgate` (holds the secrets, talks to Claude/Jira/Figma, serves the dashboard),
`qgate-runner` (runs untrusted code: model-written tests, repository checks, build scripts; no secrets and no
`claude`, see "Security notes"), `qgate-evidence-runner` (runs Evidence flows, apart from reviewed code because they
carry test account passwords) and `qgate-proxy` (the runners' only way to the network, see "Runner network"). The LLM is the Claude Code CLI on your Claude Max subscription: no Anthropic
API key. It reviews on **`git push`**, not on every local commit: when a watched repository pushes a
branch, qgate reviews the whole branch (`merge-base(<base-branch>, head)..head`) and:

- reviews the change with Claude (bugs, security, maintainability, your guidelines from the Settings page),
- checks the Jira ticket's acceptance criteria when a ticket key is in the branch name or commit message,
- runs deterministic checks you configure (tests, linters) with the toolchains you chose,
- runs a deterministic quality gate (dependency CVEs, secret leaks, architecture boundaries) and a regression
  check (existing tests of impacted Go packages, base vs head),
- shows the results on a local dashboard and, optionally, posts them to Slack.

Your repositories are mounted **read-only**: qgate never changes your code.

**LLM via Claude CLI on subscription.** Every agent runs `claude -p` inside the `qgate` container on your Claude Max
subscription (no API key, no per-token bill, no base URL). A preflight at the start of each review aborts it when the
usage limit is reached (see "Claude authentication and usage limits").

**Which repositories are watched.** Only repositories you import on the `/repos` page of the dashboard (admin-only)
are watched. Scanning `repos.roots` automatically (`repos.auto_scan`) is off by default.

**Manual scan (ticket picker).** "Scan now" on the `/repos` page opens a picker with two kinds of tickets.
**Open** tickets come first: remote branches not merged into the base branch (`main`, or `watch.base_branch` from the
Settings page) whose name carries a ticket key, one row per branch. Picking one reviews the whole branch from its
merge-base, like a push does, and works again on a commit that was already reviewed. A branch that was squash-merged
but not deleted still shows as open.
**Merged** tickets are those that landed on the base branch, newest first, from the 20 most recent first-parent
commits. Search by ticket key, branch or subject to reach any of the 500 most recent commits. Picking one reviews exactly the change it brought into the base
branch: the merge-base to the merged branch tip for merge commits, or the parent to the commit for direct commits.
The working tree (including untracked files) is never reviewed.
Limitation: for an octopus merge (more than two parents) only the first two parents are used, so the review covers
the first merged branch only.

## When a review runs

qgate watches `refs/remotes/<remote>/*` of every repository. A review is triggered when the reflog of a remote-tracking
ref shows `update by push` or `forced-update`; `fetch` and `pull` are ignored. The reviewed range is
`merge-base(<base-branch>, head)..head`, so the whole branch is judged, not only the last commit.

- **Base branch:** admin setting `watch.base_branch` (env `QGATE_WATCH_BASE_BRANCH`; default: `origin/main`, else
  `origin/master`). Pushes to the base branch itself (main/master) are not reviewed.
- **`[WIP]`:** if the last commit subject contains `[WIP]`, acceptance criteria show progress only and never block
  the gate.
- **Cache:** results are content-addressed (keyed by git tree/blob hashes plus model, prompt and toolchain), so the
  2nd and later pushes of a branch reuse everything that did not change. A `qgate: no-cache` commit trailer
  bypasses the cache.

## Critical vs major

The report splits work into **Critical: must fix (blocking)** and **Major: can defer (warnings)**. Code, not the
model, decides the tier: confirmed regressions, failed must-pass tests, unmet acceptance criteria, blocking
deterministic checks (secrets, high CVEs, approved architecture rules) and model findings that are critical **with
concrete reproduce steps** (input, expected, actual) block. A model finding that claims critical without reproduce
steps is demoted to major and marked as such. Turn the demotion off on the Settings page (`gate.require_reproduce_for_critical`).

### Auditor

Before findings are reported, an auditor tries to refute each one against the code (`llm.audit_findings`). By default
it runs on the reviewer's model and effort. `llm.audit_model` and `llm.audit_effort` on the Settings page give it its
own, for example a stronger model, or a different one that does not share the reviewer's blind spots.

The auditor sees the same guidelines and callers as the reviewer. When it fails, the findings stay as they are and the
report notes say that they were not audited, and why.

### Feedback

A finding dismissed by a user never blocks the gate. A dismissed security finding stays in the handoff as a warning;
any other dismissed finding is hidden from the handoff. Each kind of finding (category and source) has a precision
score: (✓ + 1) / (✓ + ✗ + 2), where ✓ counts the confirmations and ✗ the dismissals. Their order does not matter. The
score is active after 10 judgments. At 30% or below a kind is capped at major, at 20% or below at minor, and the report
notes the cap: of 10 judgments, 8 dismissals cap at major and 9 at minor. Security findings and findings the user
confirmed are never capped. Resetting a kind forgets its judgments.

A dismissal lasts 90 days; after that the finding counts again until it is dismissed anew (a confirmation never
expires, and expired dismissals still count towards the score). A judgment applies to its repository by default;
"Apply to all repos" makes it apply to the same file and code in every repository, unless a repository has judged that
finding itself. Undo removes the judgment wherever it applies. Scores stay per repository.

A passing generated test never marks a criterion as met: the model may have misread the criterion and tested the wrong
thing. When the reviewer cannot verify a criterion but all its generated tests pass, the criterion stays open with the
reason `needs_confirmation`, and the report names the tests to read.

A generated test that passes is also checked against the code it cites. qgate breaks one cited production line in the
scenario's own snapshot and runs the test again: first a crash, to see whether the test reaches that line, then an
inverted operator or literal, to see whether the test checks the result. A test that still passes after either edit
proves nothing: the scenario is inconclusive with the reason `test_proves_nothing` and does not count as passed. When
the check cannot be made, for example because the cited lines do not compile after the edit, the test stays passed and
the note says so.

Acceptance criteria the model cannot verify can be settled by hand. `POST /api/feedback/criteria` records a verdict
for one criterion of a repository: `verified_met` counts it as met and tags it human-verified, `not_applicable`
removes it from the gate, and `clarified` feeds the note to the next review as extra context. `DELETE
/api/feedback/criteria` rolls the verdict back and `GET /api/feedback/criteria?repo=` lists the repository's verdicts.
Mutations need the same `X-Qgate-Request: feedback` and `X-Qgate-Token` headers as finding feedback. A verdict is keyed
by repository, criterion id and the whitespace-normalised criterion text, so editing the criterion's text invalidates it.

### Architecture rules on large changes

The architecture review checks a change in batches of 120,000 bytes of diff, at most 8 per review; a larger file is
split at line boundaries. Files it could not check (beyond the last batch, a single line over the limit, or a failed
model call) are named in the report notes, and the rules covering them are not reported as compliant. When approved
rules block (`agents.architecture.on_violation = "block"`), such files make the review incomplete, and
`gate.fail_on_incomplete` decides whether that fails the gate.

## What is checked beyond the model review

Two deterministic checks cover what SonarQube does not. They run in the runner container and fold into the review
findings and the gate; findings carry prevention rules into `qgate-rules.md` (see "Review files").

- **Quality gate (Go/Java), graded on NEW code only:** dependency CVEs (`govulncheck`, `osv-scanner`), secret leaks
  (`gitleaks`) and architecture import boundaries (`depguard`, generated from approved review rules). It
  deliberately does **not** duplicate SonarQube: no coverage, complexity, duplication, code smells or generic SAST.
- **Regression:** re-runs the repository's existing tests on base and on head. A test that passed on base and fails on
  head (reconfirmed by a re-run, so flaky tests are only noted) is a regression; a suite that ran on base but produces
  no results on head (build broken) is one too. Go runs only the packages impacted by the diff; the other suites are
  detected from the repository root and run in full: Maven/Gradle (Java, Kotlin), pytest, jest, vitest and Cargo.
  Dependencies are installed from the lockfile first (`npm ci`/`pnpm`, `uv sync`, or a venv from
  `requirements*.txt`). A suite whose toolchain is not installed (`QGATE_TOOLCHAINS`) is reported as not checked,
  never as passed.
- **Callers of changed code:** functions whose body the diff touches are found with tree-sitter (Go, Java, Kotlin,
  Python, JavaScript, TypeScript, Rust), and their call sites elsewhere in the repository are looked up by name. The
  model reviewer gets them as possible callers to check for broken contracts, and the ticket analyst adds impact
  scenarios for them (graded in the edge-case group). Matching is by name, not by type, so very common names are
  skipped with a note.

## Install

One command, no clone and no build. It needs Docker Desktop (macOS, or Windows with WSL 2) or Docker Engine with the
Compose plugin (Linux):

```sh
curl -fsSL https://raw.githubusercontent.com/dinhson22121/q-gate/main/install.sh | sh
```

The installer asks for the folder that contains your git repositories (default `~/Projects`), writes
`~/.qgate/qgate.env` (mode 600), pulls `dinhson2212/qgate` and `dinhson2212/qgate-runner` from Docker Hub, starts
the stack and waits up to 10 minutes for the dashboard at <http://localhost:3690>. The first start installs the
toolchains, so it can take several minutes; if the wait times out, the installer prints the logs command and exits 0.
Windows: run it inside WSL, not in PowerShell.

Installed stack: `deploy/compose.yml` uses the project name `qgate`, the same as a dev clone. Run only one of them on
a machine at a time. A `QGATE_VERSION` set in your shell overrides the value in `qgate.env`.

- **AI provider CLIs (on-demand):** the `qgate` Docker image ships with no AI CLIs baked in. Open
  <http://localhost:3690/settings>, go to **AI providers**, and select Claude Code and/or Antigravity (`agy`) to
  download them into `/data/clis` (verified against vendor checksums, smoke-checked, and auto-updated daily).
  Version policies are controlled by `QGATE_CLAUDE_VERSION` (`auto` or semver pin) and `QGATE_AGY_VERSION` (`auto` or
  `frozen`). For offline / air-gapped environments, mount a binary and set `QGATE_CLAUDE_BIN` or `QGATE_AGY_BIN`.
- **Claude token:** if `CLAUDE_CODE_OAUTH_TOKEN` is not set, the installer prints how to get one. Run
  `claude setup-token` on a machine logged in to your Claude subscription, put the value into `~/.qgate/qgate.env`,
  then run the installer again (or `docker compose -f ~/.qgate/compose.yml --env-file ~/.qgate/qgate.env up -d`).
- **Gemini via Antigravity (`agy` CLI):** `qgate` also supports Google Antigravity subscriptions as a second model
  provider (no `GEMINI_API_KEY` needed). On the Settings page, enable and download **Antigravity (agy)** under
  **AI providers**, set **Provider** to `agy` and pick a pinned model id (default `gemini-4-neon-medium`), then log in
  once inside the container:
  ```sh
  docker compose exec -it qgate qgate-agy-login
  ```
  Follow the printed Google OAuth URL and paste the authorization code; `qgate-agy-login` shares the running container's
  unlocked keyring under `/data/home/.local/share/keyrings`, so login takes effect immediately and survives
  `docker compose restart`. `agy` runs in a locked-down, no-tools isolated directory (including server-side web search
  disabled).
- **Update:** run the same command again. It downloads the newest `compose.yml`, pulls the images and restarts
  qgate; `qgate.env` is kept. Pin a version with `QGATE_VERSION=0.2.0`: git tags are `vX.Y.Z`, Docker tags have no
  `v` (`0.2.0`, `0.2`, `latest` for plain releases). The first install writes `QGATE_VERSION` to `qgate.env` if it is
  set; later runs use the value in the file, or a `QGATE_VERSION` set in the shell.
- **From 0.1.x to 0.2:** run the installer again. If `qgate.env` pins `QGATE_VERSION`, change or remove that line first.
  Afterwards open Settings → **AI providers** and enable Claude Code: the image no longer contains the CLI. Your token
  and settings are kept. **There is no way back with the same data:** 0.1.x does not start once settings were saved
  in 0.2. To be able to return, copy the data volume before the update:
  ```sh
  docker compose -f ~/.qgate/compose.yml --env-file ~/.qgate/qgate.env stop
  docker run --rm -v qgate_qgate-data:/from:ro -v qgate_qgate-data-backup:/to alpine cp -a /from/. /to/
  ```
- **Uninstall:** `docker compose -f ~/.qgate/compose.yml --env-file ~/.qgate/qgate.env down`. Add `-v` to also delete
  the review history and toolchain cache (irreversible), then `rm -rf ~/.qgate`.

## Quickstart (from a clone, for developers)

Requires Docker Desktop (macOS/Windows) or Docker Engine with the Compose plugin (Linux).

1. **Configure:** `cp qgate.env.example qgate.env`, then set `CLAUDE_CODE_OAUTH_TOKEN` (from `claude setup-token` on a machine logged in to your Claude subscription; see "Claude authentication" below) and `REPOS_PATH` (the folder
   that contains your git repositories, e.g. `/Users/me/code` or `C:/Users/me/code`).
2. **Start:** `docker compose up -d`
   (the first start builds the image and installs Go + Java into a cache volume: a few minutes).
3. **Open the dashboard:** <http://localhost:3690>. There is no login.
4. **Import** a repository on the `/repos` page (admin), then **push** a branch from it (not main/master): the review appears on the dashboard
   shortly after the push. Local commits alone do not trigger a review.

Useful commands:

| What | Command |
|---|---|
| Follow the logs | `docker compose logs -f qgate` (runner: `qgate-runner`, its network: `qgate-proxy`) |
| Health check | `docker compose exec qgate qgate doctor` |
| Installed toolchains | `docker compose exec qgate qgate-toolchains status` |
| Apply changes to `qgate.env` | `docker compose up -d` |
| Update qgate | `git pull && docker compose up -d --build` |
| Stop | `docker compose down` |
| Uninstall (deletes history and toolchain cache) | `docker compose down --volumes --rmi all` |

**Change toolchains:** edit `QGATE_TOOLCHAINS` / the version variables in `qgate.env`, then run
`docker compose up -d` again. Only what is missing is downloaded; an older version stays installed next to the
new one, so switching back is instant.

## Configuration

Configuration comes from two sources only: the built-in code defaults, and **one global settings set** stored in
qgate's database. Edit it on the Settings page (<http://localhost:3690/settings>). It overrides the defaults for **all**
imported repositories; there are no per-repository settings. qgate does not read, create or require any file in the
repositories it reviews, and a reviewed repository cannot change any qgate setting.

> **BREAKING:** the per-repository `.qgate.toml` file and the `qgate init` command are removed. Existing `.qgate.toml`
> files are ignored and nothing is imported from them. Enter the values you need on the Settings page.

| File | Scope | Contents |
|---|---|---|
| `qgate.env` (from `qgate.env.example`) | Docker setup | Claude subscription token, repo folder, port, toolchains, Jira credentials, webhook, runner limits/network, container uid/gid |
| Settings page, stored in the `qgate-data` volume | All repositories | Models, gate policy, checks, base branch, review files, Jira, Figma, watcher, notifications, dashboard, repo scanning |
| `config/qgate.toml` (from `config/qgate.toml.example`) | First start only | Seeds the database once; never read again |

### Review rules page

<http://localhost:3690/rules> holds everything qgate checks on a review:

- **Rules.** A global rule applies to every repository, including ones imported later. A repository can turn a global
  rule off for itself and has its own rules on top. When both have a rule with the same title, the global one is used.
- **Describe how your team reviews.** qgate drafts rules, gate settings and checks from your words. Each rule can go to
  every repository or to one. "Dry-run on past reviews" shows which reviews would change; nothing changes until you
  approve.
- **Learn from repo.** qgate reads one sample of a repository's code, proposes rules and writes a test case for each
  rule. **This calls Claude and uses your quota.** Learned rules block nothing until you approve them. If writing the
  test cases fails, the rules are kept and the cases can be written again on their own. The cases contain model-written
  code in `<data dir>/eval-bases/<repository>/rule-cases` and are never written to your repository.
- **Rule tests.** Every rule shows how many of its test cases qgate caught in the latest run, or "not tested yet".
  "Baseline: bugs & security" shows the cases that belong to no rule. "Test all rules" uses your quota, so it asks first.
- **Gate & checks.** The quality gate and the check commands, for every repository.

Settings → Learn from repositories has `learn.refresh_days` (default 7) and `learn.auto_cases` (off by default, because
it uses quota): `qgate serve` then learns new repositories and writes missing test cases by itself, one repository at a
time. A failed attempt is tried again after 6 hours.

### Settings page and versions

Every save is a new version that records who changed it (`changed_by`) and when. The History section keeps the last
20 versions and rolls back to any of them; a rollback is saved as a new version too.

Loosening the quality gate asks for a confirmation and is recorded in the history: a higher `fail_on`, fewer
`categories`, a higher `min_confidence`, turning off a `fail_*` or `require_*` switch, or `unverifiable` from strict
to advisory. On the Review rules page, "Approve selected" applies a proposal to the global settings the same way (a new version, with
the same confirmation); "Export settings" stays.

Choosing another reviewer model (`llm.model`) asks for the same confirmation unless the newest full eval of that model
with the current prompts did at least as well as the model in use (see "Evaluating qgate"). The confirmation is kept in
the history as "unmeasured model". An eval does not record the auditor or agent model, so changing those does not ask.

Checks are part of the settings (`name`, `command`, `required`, `timeout_secs`). A check with
`when_files = ["go.mod"]` runs only when the checked-out tree contains one of those files. Checks still run only inside
the `qgate-runner` sandbox.

### Save vs Save & restart

- **Save** applies most settings to the next review. Each review takes a snapshot of the settings version when it
  starts; its report records the settings version id and the effective gate.
- Settings that re-initialise qgate's watcher and dispatcher are marked **requires restart** and use **Save & restart**:
  `watch.poll_interval_secs`, `watch.max_concurrent_reviews`, `watch.remote`, `watch.base_branch`, `repos.roots`,
  `repos.scan_depth`. qgate re-initialises these components in-process from the database, using the same queue and
  drain as an import (see below), then waits a cooldown (`changeover.restart_cooldown_secs`, default 30 s). It never
  exits the process, stops the container or needs `docker.sock`.
- `dashboard.bind` and `dashboard.allowed_hosts` cannot be re-initialised in-process. Set `QGATE_BIND` in `qgate.env`
  for the bind address and restart the container yourself with `docker compose up -d`.

### Export, import and trusted keys

- **Export** downloads a signed JSON file with `schema_version`, `qgate_version`, `exported_at`, `instance_id`, `key_id`,
  `settings` and `signature`. It holds only review and policy settings: no secrets, credentials, repo roots,
  `claude_bin`, ports or dashboard settings. The signature is Ed25519 over the canonical JSON (sorted keys, compact) of
  everything except `signature`.
- Each instance generates its keypair on first start and stores it in the database; the private key is never exposed.
  An instance always trusts its own key. Add or remove other instances' public keys under **Trusted keys** on the
  Settings page.
- **Import** rejects a bad signature, an untrusted key, an unknown `schema_version`, unknown fields, invalid values and
  files over 256 KiB. The preview shows a diff and flags gate loosening. A confirmed import overwrites the global
  settings as a new version with `changed_by = "import:<file name>"`.
- The file also holds the global review rules (`schema_version` 2). Importing it replaces your global rules, and the
  preview lists what is added, changed and removed. A version 1 file still imports and leaves the global rules as they
  are. Repository rules and test cases are not exported.

### Import queue

A confirmed import becomes a pending job stored in the database, so it survives a restart.

- While it is pending, qgate starts no new reviews. Push events are queued, not dropped, and running reviews finish on
  their own snapshot.
- When no review is running, the import is applied atomically.
- The drain timeout is 10 minutes (`changeover.drain_timeout_secs`). On timeout the import fails, the old settings stay
  and the queue resumes. Running reviews are never cancelled.
- You can cancel a pending import. The banner shows Pending (running, queued, time waited, Cancel), Applying, Success
  (when, who, file, version), Failed (reason) or Cancelled.
- Notifications use the existing webhook (`notify.webhook_url`); there is no new egress.

Save & restart uses the same queue and timeout.

### Backup

The whole configuration lives in the `qgate-data` volume (`qgate.db`, with the signing key and the dashboard token).
Back up that volume:

```sh
docker compose stop qgate
docker run --rm -v qgate_qgate-data:/data -v "$PWD":/backup alpine tar czf /backup/qgate-data.tgz -C /data .
docker compose start qgate
```

Environment variables win over the stored settings: `QGATE_BIND`, `QGATE_REPOS_ROOT`, `QGATE_WEBHOOK_URL`,
`QGATE_CLAUDE_BIN`, `QGATE_AGY_BIN`, `QGATE_CLAUDE_VERSION`, `QGATE_AGY_VERSION`, `QGATE_CLI_TIMEOUT_SECS`, `JIRA_BASE_URL`, `JIRA_EMAIL`, `QGATE_JIRA_ENABLED`, `QGATE_OUTPUT_DIR`,
`QGATE_JIRA_MCP_COMMAND` (space-separated), `QGATE_JIRA_MCP_ENV_PASSTHROUGH` (comma list), `QGATE_FIGMA_API_BASE_URL`,
`QGATE_FIGMA_MCP_URL`, `QGATE_RUN_REPO_CHECKS`, `QGATE_WATCH_BASE_BRANCH`. The Settings page shows those fields
locked ("set by QGATE_…"); env values are never written to the database.

**Admin-only settings** are never editable over HTTP (Settings page or Policy assistant), because any process
that can reach the dashboard could otherwise run another program with your Claude credentials or send secrets elsewhere: `llm.claude_bin`, `llm.agy_bin`, `llm.claude_version`, `llm.agy_version`, `llm.timeout_secs`,
`jira.base_url`, `jira.mcp.command`, `jira.mcp.env_passthrough`, `figma.api_base_url`, `figma.mcp_url`, setting
`notify.webhook_url`, `watch.base_branch` and turning `watch.run_repo_checks` on. Set them with the environment variables above in
`qgate.env` (or in `config/qgate.toml` before the first start) and restart qgate. Clearing the webhook and turning
repository checks off stay possible on the Settings page. Every change made through the dashboard also needs a
per-start API token that the pages carry; after a restart, reload open pages. Settings that need a restart are
marked on the Settings page (see "Save vs Save & restart").

Secrets (Jira API token, Figma token; the Claude token is only read from the environment) are **not** stored in the settings database: they come
from the environment variable, its `*_FILE` variant, or the credential store (0600 file in the config dir, or the
OS keychain natively). The Settings page can set or remove a stored secret (write-only, never shown again) unless
it comes from the environment. The webhook URL contains a token, so the page only shows whether one is configured.

Inside the `qgate` container: repositories are at `/repos`, data (SQLite history, logs, caches) in the `qgate-data`
volume at `/data`, the server config at `/config`, toolchains in the `qgate-toolchains` volume at `/toolchains`,
review snapshots in the `qgate-work` volume at `/work`. The `qgate-runner` container sees only `/work`, `/toolchains`
(read-only) and its own `qgate-runner-cache` volume at `/cache`; `/data`, `/config`, `/reviews` and `/repos` are
empty and unreadable there. `qgate-evidence-runner` sees only the `qgate-evidence-work` volume at `/evidence-work` and
`/toolchains` (read-only).

### Runner network

The runner has no internet access of its own: it sits on an internal Docker network and reaches the outside only
through a third container, `qgate-proxy`. The proxy holds no secrets. It opens HTTPS tunnels (port 443) to the hosts
listed under **Settings → Runner network** and refuses everything else, including any host that resolves to an
internal address (localhost, your LAN, cloud metadata, `host.docker.internal`).
An Evidence run opens its environment's hosts for the length of the run only (see "Playwright evidence").

- The default list covers npm, Yarn, PyPI, Go, crates.io, Maven Central, Gradle, GitHub and the vulnerability databases used by
  the quality tools (`api.osv.dev`, `vuln.go.dev`). Changes apply within seconds; an empty list means a fully offline runner.
- Hosts blocked during a review are named in the report notes, and the Settings page lists recent ones with a button
  to add them. Two reviews running at the same time share one proxy, so a note can name a host the other review asked for.
- Every host on the list is also a place reviewed code can send data to. Keep it short.
- The Evidence runner has an internal network of its own, shared only with the proxy.
- `QGATE_RUNNER_NETWORK=none` in `qgate.env` disconnects both runners from the proxy as well; each keeps a network of its own. The old value `bridge` is
  no longer accepted.

Note on `qgate.env`: `docker-compose.yml` includes the service with `env_file: qgate.env`, so the same file
both configures the container and provides `REPOS_PATH`, `QGATE_DASHBOARD_PORT` and `QGATE_UID`/`QGATE_GID` to
Compose. `docker compose` commands therefore fail with `qgate.env: no such file` until you create it.

## Toolchains

The image contains no language toolchains, which keeps it small. On every start the entrypoint reads
`QGATE_TOOLCHAINS` (default `go,java,quality`; allowed `go`, `java`, `node`, `python`, `rust`, `quality`) and installs whatever is
missing into the `qgate-toolchains` volume. Second and later starts take well under a second.

| Toolchain | Version variable (default) | Source | Verification |
|---|---|---|---|
| go | `QGATE_GO_VERSION` (`latest`; or `1.24`, `1.24.3`) | go.dev | SHA-256 from `go.dev/dl/?mode=json` |
| java | `QGATE_JAVA_VERSION` (`21`, Temurin major) | Adoptium API v3 | `package.checksum` (SHA-256) |
| java: Maven | `QGATE_MAVEN_VERSION` (`3.9.11`; `none` to skip) | Apache downloads / archive | `.sha512` |
| java: Gradle | `QGATE_GRADLE_VERSION` (empty = skip) | services.gradle.org | `.sha256` |
| node | `QGATE_NODE_VERSION` (`24`; or `24.11.1`) | nodejs.org | `SHASUMS256.txt` |
| python | `QGATE_PYTHON_VERSION` (`3.13`), `QGATE_UV_VERSION` (`latest`) | uv (GitHub releases), then `uv python install` | uv: `.sha256`; CPython: hashes built into uv |
| rust | `QGATE_RUST_VERSION` (`stable`) | rustup-init (static.rust-lang.org) | `.sha256`; components verified by rustup |
| quality: gitleaks | `QGATE_GITLEAKS_VERSION` (`8.30.1`; `none` to skip) | GitHub releases | release checksums file (SHA-256) |
| quality: osv-scanner | `QGATE_OSV_SCANNER_VERSION` (`2.7.1`; `none` to skip) | GitHub releases | `osv-scanner_SHA256SUMS` |
| go: govulncheck | `QGATE_GOVULNCHECK_VERSION` (`v1.10.0`; `none` to skip) | `go install` (needs go) | Go module checksum database |
| go: golangci-lint | `QGATE_GOLANGCI_LINT_VERSION` (`2.15.0`; `none` to skip) | GitHub releases | release checksums file (SHA-256) |

How it works:

- One installer per toolchain in `docker/toolchains/` (bash, `set -euo pipefail`, amd64 and arm64).
- Downloads are HTTPS-only (also on redirects). A checksum mismatch or network error aborts **that toolchain
  only**: it is logged, the others continue and qgate still starts (checks needing it will fail).
- Each requested version lives in `/toolchains/<tool>/<version>`; `/toolchains/<tool>/current` is a symlink
  switched atomically. Moving versions like `latest`, `21` or `24` are resolved once, at first install; to
  upgrade, set a newer explicit version.
- `flock` on `/toolchains/.lock` stops two containers sharing the volume from installing at the same time.
- Build caches (Go modules, `~/.m2`, Gradle, npm, uv, pip) live in `/data`, so they persist across restarts.
- `docker compose exec qgate qgate-toolchains status` lists what is installed; `... install` re-runs the installer.

**C compiler:** the image ships `gcc` and `libc6-dev`, so Rust crates link and the Go race detector (`-race`)
works. Native extensions that need more (C++, `make`) can add `QGATE_APT_PACKAGES: build-essential` in the
override file (see below), then `docker compose up -d --build`.

**Pre-installed toolchains (CI / offline):** copy `docker-compose.override.example.yml` to
`docker-compose.override.yml` and set the build arg `QGATE_PREINSTALL: go,java`. The same scripts run during
`docker build` and the build fails if any download or checksum fails. A new `qgate-toolchains` volume is
seeded from the image; an existing volume keeps its content (remove it with
`docker volume rm qgate_qgate-toolchains` after changing what you bake). Without Compose:

```sh
docker build --build-arg QGATE_PREINSTALL=go,java,node -t qgate:full .
```

## Jira

1. Create an API token at <https://id.atlassian.com/manage-profile/security/api-tokens>.
2. In `qgate.env` set `QGATE_JIRA_ENABLED=true`, `JIRA_BASE_URL` (e.g. `https://yourcompany.atlassian.net`),
   `JIRA_EMAIL` and `JIRA_API_TOKEN`.
3. Recommended: on the Settings page (Jira section) add the allowed project keys (e.g. `PROJ`) so branch names
   like `release-2` are not mistaken for tickets; optionally the acceptance-criteria field (e.g. `customfield_10050`).
4. `docker compose up -d`.

qgate finds the ticket key (e.g. `PROJ-123`) in the branch name or commit message and checks the change against
the ticket's acceptance criteria. `enabled`, `ac_field` and `key_pattern_projects` are set on the Settings page (global, for all repositories); the
connection (`base_url`, `email`, `provider`, `[jira.mcp]`) is admin-only (see "Security notes"). To use an MCP server instead of the REST API, choose provider "MCP" on the
Settings page; the default command (`uvx mcp-atlassian`) needs the `python` toolchain.

Acceptance criteria come from the acceptance-criteria field when set (every item), otherwise from the description:
the items under an "Acceptance Criteria" / "AC" / "Definition of Done" heading, else Gherkin scenarios, else items
written as `condition -> expected result` (`->`, `=>`, `→`). A plain `login:` line inside the list groups the items
below it ("login: …") instead of ending the section; headings such as `Notes:` or `Out of scope:` still end it.
When nothing is found and the ticket analyst may read the description, the model infers up to 8 criteria from it
(cached per description). Inferred criteria are labelled "inferred · advisory": they are reviewed and get tests, but
neither an unmet inferred criterion nor a failing test bound only to inferred criteria blocks the gate.

## Figma

qgate can compare a change with the Figma frames linked from the ticket. Links are read from the ticket's
**parent Story** (and the ticket itself), so designers only need to link the frame once on the Story.

1. Create a personal access token in Figma (Settings → Security → Personal access tokens, read-only file content).
2. Provide it as `FIGMA_TOKEN` in `qgate.env`, as a Docker secret with `FIGMA_TOKEN_FILE=/run/secrets/figma_token`,
   or paste it on the Settings page (stored in the credential store, never shown again).
3. On the Settings page, Figma section: enable it and pick the checks: **copy** (text in the frame missing from the
   code and its i18n files), **component** (the design uses a design-system component, the code renders something
   else), **token** (hard-coded colour/spacing/font where the design binds a variable), **states** (loading, empty,
   error, disabled variants the code does not handle). Copy, component and token can block the gate; states is
   judged by the model from code alone and never blocks.

Why the REST API and not Figma's MCP server: the cloud MCP server at `mcp.figma.com` only accepts OAuth from
clients listed in Figma's catalog, which a background service cannot complete unattended. qgate therefore uses the
Figma REST API with a personal access token by default; provider "MCP" is only for your own MCP bridge.

## Review files for your coding agent

After every review qgate writes a **review file** (`latest.md`) and a companion **`qgate-rules.md`** (prevention
rules derived from the findings) that you can hand to your coding agent (Claude Code, Cursor, …) to continue fixing
and developing the feature. Optionally it also writes a self-contained **HTML report** (`latest.html` /
`<sha7>.html`) to attach to Jira as evidence or print to PDF. The Markdown review is written for an LLM agent and a
human alike:

- the verdict (PASSED/FAILED) and why the gate failed;
- **Do this first (blocking)**: numbered, self-contained tasks: what is wrong, `path:line`, the evidence, the
  expected behaviour and a suggested fix. Failing generated tests include the acceptance criterion, Given/When/Then,
  the test file path and full source, the exact reproduce command and the failing output; failed checks include
  their output; approved architecture-rule violations and blocking Figma mismatches (design value vs code);
- **Should fix (warnings)**: the same shape for non-blocking items (major/minor findings, inferred rules,
  design states, inconclusive tests with the reason);
- the acceptance-criteria status table, ticket context (implicit requirements are marked "suggested, not
  required", Figma links), and short instructions for coding agents (fix blocking items in order, never weaken
  or delete the generated tests, re-run the reproduce commands, commit with the ticket key).

**Where:** set `REVIEWS_PATH` in `qgate.env` (default `./reviews`); it is mounted read-write at `/reviews`, the only
folder qgate writes to on your machine (on Linux create it first with `mkdir -p` so it is owned by you). Files are
named by the **path template** on the Settings page ("Review files"), default `{repo}/{branch}/{sha7}.md`.
Placeholders: `{repo}` `{branch}` `{sha7}` `{sha}` `{date}` (UTC `YYYYMMDD-HHMMSS`) `{ticket}` (`no-ticket` when
none) `{status}` (`passed`/`failed`). Values are sanitised to `[A-Za-z0-9._-]` (max 80 characters), so
`feature/ABC-1` becomes `feature-ABC-1`. The template must be relative, end with `.md` and contain no `..`; the HTML report uses the same name with `.html`.

**Always up to date:** `<repo>/<branch>/latest.md` (and `latest.html` when enabled) is rewritten after every review (also for passing runs, so it
never shows a stale failure). Point your agent at it, e.g. in the repository's `CLAUDE.md`:

```text
Before continuing work, read ~/qgate-reviews/shop-api/<branch>/latest.md and fix blocking items first.
```

Other settings (all apply without a restart, except the folder): enable/disable, **formats** (Markdown by default;
HTML report and JSON `qgate.review/v1` with the full report are opt-in: enable them in Settings → Review files), also write files for passing runs, and **keep last N**
(default 20 per folder): older *generated* review files are deleted, nothing else in the folder is touched. Pruning
only applies when the file name contains `{sha7}`, `{sha}` or `{date}`; otherwise each scan overwrites the same file.
Files are written atomically (0644), never through symlinks and never outside the folder. Writing a review file can
never fail the review itself: errors are logged.

**Native `qgate review`** (outside Docker) writes to `<repo>/.qgate/reviews/`: add `.qgate/reviews/` to the
repository's `.gitignore`.

## Dashboard

The dashboard is served at <http://localhost:3690> (change the port with `QGATE_DASHBOARD_PORT`). It shows the
reviews of every watched repository: verdict, findings, acceptance-criteria status and check results, plus
history and recurring issues. The container healthcheck uses `/healthz` (answers `ok`, no data).

**No login.** Anyone who can reach the port can read the reviews and change the settings. qgate relies on the port
being local: test code in `qgate-runner` cannot reach it, and the runner refuses to start on a network that has a
route out. **Other programs on your machine can still reach it**, for example a malicious package you run yourself,
or other Docker containers. Do not publish the port on your network.

The port is published on `127.0.0.1` only, so the dashboard is not reachable from your network. The server also
rejects requests whose `Host` header is not in `dashboard.allowed_hosts` (DNS-rebinding protection).

The **Settings** page (<http://localhost:3690/settings>, linked from the dashboard header) edits the server
settings. Its write endpoints (`PUT /api/settings`, `POST /api/settings/rollback/{version}`,
`PUT`/`DELETE /api/secrets/{name}`) require `Content-Type: application/json` and the header
`X-Qgate-Request: settings`, reject an `Origin` that is not an allowed host and limit bodies to 64 KB, so another
website open in your browser cannot change them. They also need a per-start token that qgate puts
in its own pages, which another website cannot read. Test code in the runner container cannot reach the port at all
(see "Runner network").

## Playwright evidence

A review says whether the code looks right; **Evidence** shows that the feature actually works. qgate runs
browser and API steps against an environment you name (your local app, dev or staging) and keeps a video, a trace,
screenshots and the API responses for every sub-task and the end-to-end check of a Jira ticket. Open it from the
**Evidence** entry in the dashboard (<http://localhost:3690/evidence>).

### Turn it on

1. **Download the runtime.** In the **Evidence runtime** card, click **Enable**. qgate downloads Node.js (checked against
   its SHA-256 list), the flow-runner packages, the Playwright Chromium headless shell and the system libraries it
   needs, about 610 MB, into the `qgate-toolchains` volume. Nothing is in the image; **Disable** removes it.
2. **Check the folder.** Evidence is written to `PLAYWRIGHT_EVIDENCE_PATH` from `qgate.env` (default `./evidence`,
   next to `compose.yml`), mounted at `/evidence`. The **Storage & retention** card turns yellow when the folder is not mounted
   or qgate cannot write to it, and says what to fix. To use another folder, create it, set
   `PLAYWRIGHT_EVIDENCE_PATH` and recreate the container (`docker compose up -d`). On Linux, a folder that Docker
   creates for you belongs to root: run `chown QGATE_UID:QGATE_GID <folder>` or create it yourself first.
3. **Add an environment** in the **Environments & Login v1** card: a name, a kind (local, dev, staging, production), the UI
   URL and/or the API URL, and any extra hosts the pages load from. `localhost` URLs work: qgate maps them to
   `host.docker.internal`.
4. **Add a test login** (optional) to the environment: a username and password for a test account, stored
   encrypted in qgate's credential store. The password is write-only; the page never shows it again.

### From acceptance criteria to an approved flow

A **flow** is a list of steps (open a page, click, fill, expect text, call an API, check the response) written as
JSON. qgate never runs a flow nobody approved.

1. On **Generate & approve flows** (<http://localhost:3690/evidence/flows>), pick a Story or Bug and click
   **Generate flows**. qgate asks Claude for one flow per part: one per sub-task (from its acceptance criteria), then an
   **E2E** flow from the ticket's own criteria. Ticket text is treated as data, never as instructions.
2. Read each flow, edit the JSON if needed (**Save draft**), then **Approve** it.
3. Approval is tied to the acceptance criteria. When a criterion changes in Jira, the flow becomes **stale** and
   must be approved again before it runs. Editing an approved flow turns it back into a draft.

Login steps use placeholders, never the password itself: `{{secret.username}}` and `{{secret.password}}`, allowed
only in fill values and request header values.

### Run

In the **Run evidence** card, pick the ticket and the environment, then **Run evidence**. Parts run in order (sub-tasks, then E2E)
and the run **stops at the first part that fails or is blocked**; the remaining parts are marked *not run*. A part
without an approved flow is *blocked* with the reason "flow not approved". One Evidence run runs at a time, and
reviews wait while it runs (see "Network during a run").

Production is locked by default: an environment of kind *production* refuses every run unless you enable it, and
even then only read-only flows run there. Flows that write data or are marked dangerous never run in production.

### Results

The **Run history** list links each run to its page (`/evidence/runs/<id>`): status per part, screenshots inline, the
video, the Playwright trace to download (open it with `npx playwright show-trace trace.zip` or
<https://trace.playwright.dev>) and the API responses as formatted JSON. On disk:

```
<PLAYWRIGHT_EVIDENCE_PATH>/
  SHOP-12/                          # the Story or Bug
    2026-12-22_0905_staging/        # start time (UTC) and environment; _2, _3... if taken
      summary.json                  # ticket, environment, status, every part and its outcome
      SHOP-13/                      # a sub-task
        01-open-cart.png  02-api-orders.json  video.webm  trace.zip
      E2E/
        reason.json                 # only in a blocked part: why it did not run
```

Secrets never reach these files: flow-runner replaces every form of the username and password (raw, JSON-escaped,
URL-encoded) with `***` in events and saved responses, and types a password only into
a password field. A flow that types a secret into a page records no Playwright trace, because a trace keeps every
request and field value; its video, screenshots and API responses are still saved.

**Retention:** the **Storage & retention** card keeps evidence for 30 days by default (0 keeps it forever). A sweep runs at
start-up and every 24 hours and deletes finished runs older than that, folder included. A running run is never
deleted. **Sweep now** runs it on demand.

### Network during a run

The runner normally reaches only the HTTPS hosts on the allowlist (see "Runner network"). For the length of one run,
qgate opens exactly the hosts and ports of the chosen environment, plain HTTP only for `http://` URLs, and internal
addresses only for `host.docker.internal` (your own machine). Link-local and cloud metadata addresses stay blocked
even then. The opening ends with the run, also when it fails, and qgate clears it at start-up. Because the proxy is
shared, reviews do not run while an Evidence run holds it.

Flows run in their own container, `qgate-evidence-runner` (memory limit `QGATE_EVIDENCE_MEMORY_LIMIT`, default `2g`), with
its own work folder and no shared cache, so reviewed code never runs next to a test account password. With a
`compose.yml` older than this container, runs are blocked with a message asking you to run `install.sh` again; qgate
never falls back to the review runner.

## Evaluating qgate (P7)

`qgate eval` measures how good qgate's own reviews are, so a prompt, model or CLI change can be checked against a
fixed set of cases before it ships. It reviews each **golden case** in a throwaway git repository with the same
reviewer, auditor and acceptance-criteria assessment as a real review (no cache, no recorded feedback, only the
global settings, so results do not depend on your own history), scores the result against the labels in the case, and
stores the run in `qgate.db` together with its provenance (model, Claude CLI version, prompt hash).

**Every eval run calls Claude and consumes your subscription quota.** The output prints the cost per case and in
total (a case costs roughly what one review of a small change costs; repetitions multiply it). The usage-limit
probe at the start applies as usual: if the limit is reached nothing runs.

### Golden case format

A case is a folder `eval/cases/<case-id>/` (ids are `[a-z0-9-]+`, 80 characters at most, and must equal the folder
name):

```
eval/cases/go-kan5-sqli-fixed/
  case.toml        labels (below)
  base/            the repository tree before the change (source files only, no .git)
  change.patch     unified diff of the change, relative to base/ (a/ and b/ prefixes, `git apply`-able)
```

`case.toml`:

```toml
id = "go-kan5-sqli-fixed"
description = "KAN-5 parameterizes the /user query; the fixed query must not be flagged."
language = "go"

[ticket]                       # needed when the case has [[ac]]
key = "KAN-5"
title = "Fix SQL injection in /user"
description = "..."            # optional, given to the test agent with --with-tests

[[ac]]                         # acceptance criteria, numbered KEY/AC-1, KEY/AC-2, ... in file order
text = "The /user handler uses a parameterized query ..."
expect = "met"                 # "met" or "not_met"; omit to leave the criterion unscored

[[expected]]                   # a finding the review must report
file = "main.go"
line = 12
line_tolerance = 3             # default 3, at most 50
category = "security"
min_severity = "major"         # optional: info | minor | major | critical

[[forbidden]]                  # a finding that would be a false positive
file = "main.go"
line = 116
line_tolerance = 3
category = "security"          # optional: omit to forbid any category
min_severity = "major"         # optional: only findings at least this severe count as false positives
```

A case needs at least one `[[expected]]`, `[[forbidden]]` or `[[ac]]` with an `expect`. Unknown keys are rejected.
Paths must be relative and stay inside the tree. `eval/cases/` ships 34 cases (Go, Java, Python, TypeScript); a test
applies every `change.patch` to its `base/` so a broken case fails the build.

### Metrics

* A finding **catches** an expected entry when it has the same file and category, its line is within
  `line_tolerance`, and its severity is at least `min_severity`. Each expected entry is matched at most once
  (greedy, closest line first) and a finding matches at most one entry.
* **TP** = expected entries caught, **FN** = expected entries missed, **FP** = findings that hit a `[[forbidden]]`
  entry. Findings that match nothing are **unlabeled**: the golden set is not exhaustive, so they are reported
  separately and never counted as false positives.
* **precision** = TP / (TP + FP), **recall** = TP / (TP + FN), **F1** = 2TP / (2TP + FP + FN). A metric with an
  empty denominator is undefined (shown as `-`), not zero.
* **AC accuracy** = labelled criteria whose status equals `expect` / all labelled criteria. A criterion the review
  answers `unclear` (or does not answer) counts as its own bucket and is never correct. **Unverifiable rate** =
  `unclear` / labelled criteria.
* With `--runs k`, each repetition is scored on its own over all cases; the headline value is the mean and the
  spread is the standard deviation across repetitions (`0.833 ± 0.047`). An expected entry or criterion counts as
  caught/correct for the run set when it is so in at least half of the repetitions. Per-category precision/recall
  and total cost and review time are reported too.

### Commands

```
qgate eval [--cases DIR] [--only CASE_ID]... [--runs 1..10] [--with-tests] [--resume]
           [--baseline latest|ID] [--max-drop 0.05] [--json]
           [--model ID] [--effort low|medium|high|xhigh|max]
qgate eval list                                   past eval runs
qgate eval import-run RUN_ID [--out DIR] [--id CASE_ID]
qgate eval cases [--repo NAME] [--status active|draft|archived|all]
qgate eval cases archive|activate|delete CASE_ID  change a local case
qgate eval build --repo NAME [--max-sections N] [--dry-run] [--rebuild]
qgate eval --repo NAME [--runs 1..10]             run the eval base of a project
```

`--with-tests` also runs the test agent (it writes and runs tests for the change in the sandbox), which is
considerably slower and costlier; by default no agents run. `--json` prints `{ "run": ..., "comparison": ... }`.
The Review rules page shows the runs under "Rule tests", and qgate exposes them read-only at `GET /api/eval/runs`, `/api/eval/runs/{id}`
and `/api/eval/status`.

The reviewer model, effort and gate come from the global settings, and `--model` (a pinned model id) and `--effort`
override the model and effort for that run. The model actually used is recorded as the run's provenance.

`--cases` defaults to `./eval/cases` when that folder exists and otherwise to `/usr/share/qgate/eval/cases`, the copy
of the golden set baked into the Docker image. Inside the container:

```
docker compose exec qgate qgate eval --runs 2 --baseline latest
```

### Eval base of a project

`qgate eval build --repo NAME` reads the source code of a watched project and
turns it into cases of its own. **It calls Claude and consumes your quota**; `--dry-run` shows what would be read.

* It reads the newest commit of the base branch (`origin/<branch>` first), never uncommitted work. Tests, dependencies,
  generated folders and files that are not source code (such as `.env`) are left out, as are files over 100 KB.
* A part holds at most 160 KB of code. What does not fit continues in another part; when the limit of parts is reached,
  the rest is listed as belonging to no part. Raising the limit gives those files another chance.
* Claude groups the files into parts by business capability (at most `--max-sections`, default from Settings). Each part becomes one case:
  its files are the change under review, and its criteria say what the code does (`met`) and what it lacks or
  does differently (`not_met`), at most four of each.
* A label is kept only when its quote is found in the code and a second call, which is not told the label, agrees.
  A `not_met` label must also survive a third call that looks for code that does meet the criterion, shared guards included.
  Labels come from a model, so read the cases before relying on them.
* Cases are folders in the `eval/cases` format under `<data dir>/eval-bases/<project>/cases`. They hold copies of the
  project's source files, stay on your machine and are never written to the project's repository.
* `checkpoint.json` next to them records the commit. The next build asks git what changed since then and reads only the
  parts that use a changed file, plus new files. It is saved after every part, so a stopped build continues where it
  was. When the commit is gone (after a rebase), the build starts over.
* A case you edited is never overwritten or removed.
* `eval.base_max_parts` (Settings → Eval cases, default 12) limits the parts.

`qgate eval --repo NAME` runs only these cases. Such a run is recorded as partial, so it does not replace the full eval
of the shipped cases as the baseline.

### Stopped runs

Each finished case is stored at once, apart from the finished runs. When a run stops part-way (a usage limit, an error,
Ctrl-C), repeat the same command with `--resume`: cases that are done and unchanged are not reviewed again, and the
result is stored as one normal run. Resuming needs the same model, CLI version, prompts, settings and options;
otherwise it stops with an error and reviews nothing. Without `--resume` a new run starts from the first case.

### Baselines and regressions

`--baseline latest` (the newest stored run when the command starts) or `--baseline ID` compares the new run with a
stored one on the cases both contain; cases present on one side only are excluded and listed. It is a **regression**
when F1 or AC accuracy drops by more than `--max-drop` (a fraction, default 0.05), when an expected finding caught
in the baseline is no longer caught, or when a criterion judged correctly in the baseline is now wrong. Changes of
model, CLI version or prompt hash, and of `--runs`/`--with-tests`, are printed as notes because they explain a
difference rather than hide it.

Exit codes of `qgate eval`: `0` ok (or no baseline given), `2` regression against the baseline, `1` error (a
run that fails part-way is not listed and never serves as a baseline, but can be resumed). Note that this differs
from `qgate review`, where `1` is a failed gate and `2` an error.

### Growing the set from real reviews

Judge a real run in the dashboard (accept or dismiss findings, mark criteria as verified), then:

```
qgate eval import-run 42 --out eval/cases
```

This creates a case from the run's repository: the base is the merge-base with the configured base branch, the
head is the reviewed commit, the ticket comes from the run's requirements, **accepted** findings become
`[[expected]]` and **dismissed** ones `[[forbidden]]`, and criteria a human marked *verified met* get
`expect = "met"`. Other criteria are written without `expect` and are not scored. Findings you never judged are not
labelled. A run with nothing judged is refused. The case is stored as a local case (see below); pass `--out DIR` to
write a shipped-style case folder (`case.toml`, `base/`, `change.patch`) instead. Read a case before relying on it:
a case is only as good as its labels.

### Local cases

Imported cases are stored in qgate's SQLite database, not in the repository. A local case records the repository
name and path plus the base and head commit ids; the code is read from the mounted repository at eval time and is
never copied. Local cases run alongside the shipped `eval/cases` in every `qgate eval`; a run with a custom
`--cases DIR` leaves them out. A case whose commit has
been rewritten or removed is reported under `skipped` in the run output (with the reason) and is left out of the
metrics; it is not a failure.

* Dedupe: the same repository and commit pair is stored once; re-importing it reports the existing case.
* Retention: at most `eval.local_case_cap` (default 20) active local cases per repository, counted separately for
  hand-imported and merged cases. Storing a new one archives the oldest of its kind beyond that cap. Generated cases
  are never archived by the cap.
* `qgate eval cases` lists them; `archive`, `activate` and `delete` change one. Archived and draft cases are not run.

#### Automatic import of merged PRs

With `eval.auto_import` on (the default; Settings → Eval cases), `qgate serve` stores a merged pull request as a
local case without any command. Only a branch's **latest** push scan counts: when it passed the gate, met every
acceptance criterion and passed every generated test, it qualifies; a newer failed or errored scan of the same
branch disqualifies the older passing one. Labels are cautious: every criterion is expected `met`, findings you
accepted are expected, findings you dismissed are forbidden, and anything else the reviewer reports later is shown
as *unlabelled* for you to judge, never counted as a false positive.

The case replays exactly the diff the scan reviewed: every push scan records its base commit, and the case uses it.
Scans recorded before this version have no base commit and are never imported.

The merge is detected from the mounted clone only: qgate never fetches and needs no GitHub token. It notices the
merge after your next `git fetch`/`git pull` moves `<remote>/<base>` (`watch.remote`, and `watch.base_branch` from the
settings, else `main` and `master`), so the case can
appear minutes or days after the merge on the web.

| How the PR was merged | How qgate recognises it |
| --- | --- |
| Merge commit or fast-forward (also through an intermediate branch such as `develop`) | the scanned commit is an ancestor of `<remote>/<base>` |
| Rebase and merge | every commit between the recorded base and the scanned commit has a patch-equivalent commit upstream (`git cherry`) |
| Squash and merge | the scanned diff has the same patch-id as one of the 500 newest upstream commits touching those files |

Not imported: a rebase that dropped or edited a commit, a squash whose conflict resolution changed the diff, and a
squash older than those 500 commits. A commit cherry-picked upstream on its own counts as merged by rebase.

Merged cases have their own retention cap (`eval.local_case_cap` per repository), so they never archive cases you
imported by hand. Each run is imported at most once: deleting the case does not bring it back, and accepting or
dismissing findings afterwards does not change a stored case. A scan that finishes after the fetch that moved the
base is checked on the next move, and so is a branch whose `<remote>/<branch>` has moved past the scanned commit
(a newer push not scanned yet). A change that landed and was reverted later still counts as merged. The watcher
logs `qgate eval: ... stored local case merged-run-<id>-...` in `docker compose logs qgate`.

## Claude authentication and usage limits

qgate does not use the Anthropic API (no API key, no per-token bill). Every agent runs the Claude Code CLI
(`claude -p`) downloaded on demand from **Settings → AI providers** into `/data/clis/claude` (verified against the
vendor release manifest's SHA-256, smoke-checked, and auto-updated daily) on your Claude subscription (Max/Pro). The
`qgate-runner` image is built from a separate Docker target and contains neither AI CLIs nor any token, and mounts
`/data` as an inaccessible tmpfs. Authenticate the `qgate` container one of these ways:

1. **`CLAUDE_CODE_OAUTH_TOKEN` (preferred for automation).** Get a long-lived subscription token:
   1. On a machine with the `claude` CLI, logged in to your Claude Max/Pro account, run `claude setup-token`
      in your **own terminal** (do not pipe it through anything that logs output — it prints a secret).
   2. Complete the browser sign-in it opens; the terminal then prints a token starting with `sk-ant-oat01-`.
   3. Paste it into `qgate.env`: `CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-...` (or use a Docker secret via
      `CLAUDE_CODE_OAUTH_TOKEN_FILE`), then apply with `docker compose up -d`.
   The token is long-lived. Verify it inside the container with `docker compose exec qgate claude -p "say OK"`
   (a `401 OAuth access token is invalid` means it was mis-pasted or expired — regenerate it).
2. **Log in inside the container:** `docker compose exec qgate claude login`; the login is stored in the
   `qgate-data` volume and survives restarts.
3. **Mount the host's `~/.claude` read-only** (example in `docker-compose.override.example.yml`). This hands your
   own Claude Code credentials, settings and history to the container, and on macOS the login lives in the
   Keychain (not in that folder), so prefer option 1 or 2.

`qgate doctor` (inside the container) checks that the configured CLI is ready. `llm.claude_bin` / `QGATE_CLAUDE_BIN`
and `llm.agy_bin` / `QGATE_AGY_BIN` (admin-only, default empty) are optional offline overrides that bypass managed
downloads; `llm.claude_version` / `QGATE_CLAUDE_VERSION` (`auto` or semver) and `llm.agy_version` / `QGATE_AGY_VERSION`
(`auto` or `frozen`) control update policy; `llm.timeout_secs` / `QGATE_CLI_TIMEOUT_SECS` sets the per-call time limit.

**Usage limits.** Reviews draw on your subscription's usage. At the start of every review qgate sends one tiny
probe; if the limit is reached the review is **not run at all** and ends as an *error* (never a pass or a fail):
"qgate: not running - Claude usage limit reached, waiting for session reset (resets ...)". The same applies if a
limit is hit mid-review (the review aborts rather than passing with skipped work), and if the CLI is missing or
not logged in. Re-run the review after the reset. The remaining quota cannot be read, so qgate only logs a
best-effort estimate ("estimated ~N input tokens for this review") in `docker compose logs qgate`.

## Security notes

- **Secrets:** `qgate.env` contains your Claude subscription token and other credentials. Never commit it (add
  `qgate.env` to `.gitignore`), and make it private: `chmod 600 qgate.env`. Better still, use a Docker secret: put the
  token in `secrets/claude_oauth_token` (`chmod 600`), enable the `secrets:` block in
  `docker-compose.override.example.yml`, clear `CLAUDE_CODE_OAUTH_TOKEN` and set
  `CLAUDE_CODE_OAUTH_TOKEN_FILE=/run/secrets/claude_oauth_token`. `JIRA_API_TOKEN_FILE` and `FIGMA_TOKEN_FILE`
  work the same way. The Claude token (like everything in `qgate.env`) is never passed to `qgate-runner`.
- **Code leaves your machine:** diffs and relevant file contents are sent to Claude (through the Claude Code CLI on your subscription) for review (and
  ticket keys to your Jira site). Exclude sensitive paths with `review.ignore` on the Settings page.
- **Trust boundary:** reviewed repositories cannot change any qgate setting. qgate never reads configuration from
  them, so a pushed commit cannot change the model, gate policy, checks, ignored paths or any endpoint or command.
  - Settings are changed only through the dashboard (logged in) or by whoever controls `qgate.env` and the server
    config. `[llm] claude_bin`, the Jira and Figma endpoints, `[jira.mcp]` and the webhook are admin-only (see
    "Configuration"). HTTP redirects from the Jira API are never followed.
  - Jobs in a runner cannot replace its socket: the kernel (Landlock, Linux 5.19 or newer) keeps them from changing the
    socket folder. On older kernels the runner logs a warning and works without this protection.
  - `checks` and the generated tests execute repository code (tests, linters, build scripts). In Docker they
    run in the separate `qgate-runner` container: no secrets, no access to qgate's database, config, review
    files or your repositories (only a per-commit snapshot; each test scenario gets its own), read-only
    toolchains, no way to reach the dashboard, and no network except the hosts allowed through `qgate-proxy`
    (see "Runner network"; `QGATE_RUNNER_NETWORK=none` makes it fully offline).
    Natively (`qgate review` without `QGATE_RUNNER_SOCKET`) they run as your user. Only watch repositories you
    trust, or turn off `watch.run_repo_checks` on the Settings page.
- **Container hardening (docker-compose.yml):** non-root user, read-only root filesystem (`/tmp` is a tmpfs),
  all capabilities dropped, `no-new-privileges`, repositories mounted read-only, dashboard bound to localhost.
  The only writable host folder is `REVIEWS_PATH` (`/reviews`, review files).
- **Supply chain:** toolchains are downloaded over HTTPS only and verified against the vendor's published
  SHA-256/SHA-512 before use. The checksums come from the same vendor (over TLS), so this protects against
  corrupted and tampered-in-transit downloads, not against a compromised vendor. Pin explicit versions and bake
  them into the image (`QGATE_PREINSTALL`) if you need reproducible builds.
- **Linux file permissions:** the container runs as uid/gid `QGATE_UID`/`QGATE_GID` (default 1000). If your
  repositories are not world-readable, set them to `id -u` / `id -g` and rebuild (`docker compose up -d --build`).
  If you change them after the first start, fix the volumes once:
  `docker compose run --rm --user root qgate chown -R "$(id -u):$(id -g)" /data /toolchains`.

## Development

Build and test the workspace (Rust, edition 2024):

```sh
cargo build
cargo test --workspace
cargo run -- serve        # watcher + dashboard on 127.0.0.1:3690
cargo run -- doctor       # health check
```

Container development:

```sh
docker build -t qgate:local .                       # image (toolchains not included)
docker compose up -d --build                        # rebuild and restart
docker compose run --rm qgate qgate-toolchains status
```

Layout: a Cargo workspace with one crate per bounded context, `crates/<context>/src/{domain,application,infrastructure,api}`
(`watch`, `review`, `tickets`, `history`, `settings`, `evidence`, ...). The `qgate` crate in `src/` wires them together (`cli`) and
holds the adapters that connect two contexts (`adapters`). `cargo test -p qgate-<context>` tests one context. Container files in `Dockerfile`, `docker-compose.yml`, `docker/` (service
definition, entrypoint, toolchain installers) and `config/qgate.toml.example` (first-start seed of the settings).
