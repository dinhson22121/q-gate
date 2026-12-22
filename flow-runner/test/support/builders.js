export function step(id, action, risk = 'read_only') {
  return { id, title: `Step ${id}`, risk, action };
}

export function apiCall(path, method = 'GET', extra = {}) {
  return { kind: 'api_call', request: { method, path, ...extra } };
}

export function checkStatus(stepId, status, id = 'status-check') {
  return step(id, { kind: 'check', check: { type: 'status_is', step: stepId, status } });
}

export function environment(overrides = {}) {
  return {
    ui_url: null,
    api_url: 'http://127.0.0.1:1',
    allowed_hosts: ['127.0.0.1'],
    allowed_risk: 'writes',
    ...overrides,
  };
}

export function runDocument({ steps, environment: env = environment(), outputDir = '/tmp/flow-runner-test', stepTimeoutMs, secrets } = {}) {
  return {
    flow: { title: 'Test flow', steps },
    environment: env,
    output_dir: outputDir,
    ...(stepTimeoutMs === undefined ? {} : { step_timeout_ms: stepTimeoutMs }),
    ...(secrets === undefined ? {} : { secrets }),
  };
}

export function runText(options) {
  return JSON.stringify(runDocument(options));
}
