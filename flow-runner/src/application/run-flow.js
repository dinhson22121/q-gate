import { isUiStep } from '../domain/flow-rules.js';
import { BLOCKED } from '../domain/outcome.js';
import { parseRunText } from '../domain/parse-run.js';
import { findPreflightProblem } from '../domain/preflight.js';
import { scrubString, scrubValue, secretValues, typesSecret } from '../domain/secrets.js';
import { runSteps } from './run-steps.js';

/**
 * @typedef {{ outcome: string, video: string|null, trace: string|null, notRun: string[] }} RunResult
 * @typedef {{
 *   log: (message: string) => void,
 *   events: { emit: (event: object) => void },
 *   clock: { now: () => number, sleep: (ms: number) => Promise<void> },
 *   createEvidenceWriter: (dir: string) => Promise<{ writeJson: (name: string, value: unknown) => Promise<void> }>,
 *   openApi: (options: { timeoutMs: number }) => Promise<{ send: Function, close: () => Promise<void> }>,
 *   openBrowser: (options: object) => Promise<{ ui: object, close: () => Promise<{ video: string|null, trace: string|null }> }>,
 * }} Ports
 */

/**
 * @param {string} text the JSON document read from stdin
 * @param {{ ports: Ports, signal: AbortSignal, inContainer: boolean }} options
 * @returns {Promise<RunResult>}
 */
export async function runFlowFromText(text, { ports, signal, inContainer }) {
  let run;
  try {
    run = parseRunText(text, inContainer);
  } catch (error) {
    ports.log(error.message);
    return finish(ports, blocked([]));
  }
  const values = secretValues(run.secrets);
  const scrubbedPorts = wrapPorts(ports, values);
  const problem = findPreflightProblem(run.flow, run.environment);
  if (problem) {
    scrubbedPorts.log(problem);
    return finish(scrubbedPorts, blocked(stepIds(run.flow)));
  }
  return executeRun(run, { ports: scrubbedPorts, signal });
}

function wrapPorts(ports, values) {
  if (!values.length) {
    return ports;
  }
  return {
    ...ports,
    log: (message) => ports.log(scrubString(String(message), values)),
    events: { emit: (event) => ports.events.emit(scrubValue(event, values)) },
    createEvidenceWriter: async (dir) => {
      const writer = await ports.createEvidenceWriter(dir);
      return {
        writeJson: (name, value) => writer.writeJson(name, scrubValue(value, values)),
      };
    },
  };
}

async function executeRun(run, { ports, signal }) {
  const resources = { browser: null, api: null };
  let result = blocked(stepIds(run.flow));
  try {
    result = await runWithResources(run, { ports, signal, resources });
  } catch (error) {
    ports.log(`run blocked: ${error.message}`);
  } finally {
    result = { ...result, ...(await closeResources(resources)) };
  }
  return finish(ports, result);
}

async function runWithResources(run, { ports, signal, resources }) {
  const evidence = await ports.createEvidenceWriter(run.outputDir);
  const needsBrowser = run.flow.steps.some(isUiStep);
  resources.browser = needsBrowser
    ? await ports.openBrowser({
        outputDir: run.outputDir,
        allowedHosts: run.environment.allowedHosts,
        timeoutMs: run.stepTimeoutMs,
        recordTrace: !typesSecret(run.flow.steps),
        log: ports.log,
      })
    : null;
  resources.api = await ports.openApi({ timeoutMs: run.stepTimeoutMs });
  const ctx = {
    env: run.environment,
    secrets: run.secrets || {},
    ui: resources.browser?.ui ?? null,
    api: resources.api,
    evidence,
    clock: ports.clock,
    log: ports.log,
    state: { results: new Map(), memory: new Map() },
  };
  return runSteps(run.flow.steps, ctx, { signal, events: ports.events });
}

async function closeResources({ browser, api }) {
  if (api) {
    await api.close().catch(() => {});
  }
  return browser ? browser.close() : { video: null, trace: null };
}

function blocked(notRun) {
  return { outcome: BLOCKED, video: null, trace: null, notRun };
}

function finish(ports, result) {
  ports.events.emit({
    event: 'flow_finished',
    outcome: result.outcome,
    video: result.video,
    trace: result.trace,
    not_run: result.notRun,
  });
  return result;
}

function stepIds(flow) {
  return flow.steps.map((step) => step.id);
}
