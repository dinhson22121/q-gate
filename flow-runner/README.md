# flow-runner

Executes one approved qgate Flow against an app deployed to a test server, with Playwright. It never evaluates code or selectors taken from the flow. It is started by the Rust side in a later slice.

## Input

One JSON document on stdin:

```json
{
  "flow": { "title": "...", "steps": [ { "id": "stock-before", "title": "...", "risk": "read_only", "action": { "kind": "api_call", "request": { "method": "GET", "path": "/stock" } } } ] },
  "environment": { "ui_url": null, "api_url": "https://test.example/api", "allowed_hosts": ["test.example"], "allowed_risk": "writes" },
  "output_dir": "/abs/evidence",
  "step_timeout_ms": 15000
}
```

Actions: `api_call`, `open_page`, `fill`, `click`, `remember`, `check` (`text_visible`, `text_absent`, `status_is`, `value_is`), `wait_until`. `risk` is optional and defaults to `read_only`. A `click` is at least `writes`, and a request is at least the risk of its method (GET read_only, POST/PUT/PATCH writes, DELETE dangerous).

Pages are opened with the language `en-US` and `prefers-reduced-motion: reduce`.

## Output

One JSON event per line on stdout, nothing else. Diagnostics go to stderr.

- `step_started` `{ id }`
- `step_finished` `{ id, outcome, message, duration_ms, evidence }`
- `flow_finished` `{ outcome, video, trace, not_run }`

Outcomes: `passed`, `failed` (the app answered and did not behave as expected), `blocked` (it could not be checked: network, timeout connecting, refused host, invalid input, missing browser). Exit code: 0 passed, 1 failed, 2 blocked.

Evidence in `output_dir`: `NN-<step id>.png` for page steps, `NN-<step id>.json` for API steps, one `video.webm` and one `trace.zip` when the flow has a page step. A flow that types a secret has no `trace.zip`.

## Limits

- Host allowlist applies to API calls, page navigations, subresources and WebSockets. A page or redirect that leaves the allowlist blocks the step. Other resources (fonts, analytics) are refused without stopping the flow; a step that then fails to find its element names the refused hosts.
- A flow may not set `Authorization`, `Cookie`, `Host` or `Proxy-Authorization` headers. `wait_until` only repeats GET requests, for at most 120 seconds.
- Traces and videos are not masked. Header and JSON-key masking applies only to the JSON evidence files and to messages.
- At most 99 steps, the whole run is capped at 10 minutes, and each step is capped by `step_timeout_ms`.
- `FLOW_RUNNER_IN_CONTAINER=1` maps localhost, 127.0.0.1 and [::1] to host.docker.internal.

## Layout

`src/domain` (pure), `src/application` (run a flow through ports), `src/infrastructure` (Playwright, files, stdio), `src/compose.js` (wiring), `src/main.js` (entry).

## Tests

```sh
npm ci
npx playwright install --with-deps chromium
npm test
```

Unit and application tests use fakes. Integration tests start local servers on 127.0.0.1 and localhost and need Chromium.
