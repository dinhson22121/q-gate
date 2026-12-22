import { fail, readFields, requireAbsolutePath, requireInteger } from './parse-common.js';
import { parseEnvironment } from './parse-environment.js';
import { parseFlow } from './parse-flow.js';
import { parseSecrets } from './secrets.js';

export const DEFAULT_STEP_TIMEOUT_MS = 15000;
const MIN_STEP_TIMEOUT_MS = 100;
const MAX_STEP_TIMEOUT_MS = 600000;

export function parseRunText(text, inContainer) {
  const document = parseDocument(text);
  const input = readFields(document, 'input', ['flow', 'environment', 'output_dir'], ['step_timeout_ms', 'secrets']);
  return {
    flow: parseFlow(input.flow),
    environment: parseEnvironment(input.environment, inContainer),
    outputDir: requireAbsolutePath(input.output_dir, 'output_dir'),
    stepTimeoutMs:
      input.step_timeout_ms === undefined
        ? DEFAULT_STEP_TIMEOUT_MS
        : requireInteger(input.step_timeout_ms, 'step_timeout_ms', MIN_STEP_TIMEOUT_MS, MAX_STEP_TIMEOUT_MS),
    secrets: parseSecrets(input.secrets),
  };
}

function parseDocument(text) {
  try {
    return JSON.parse(text);
  } catch {
    return fail('input', 'stdin is not valid JSON');
  }
}
