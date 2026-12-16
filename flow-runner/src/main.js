#!/usr/bin/env node
import { runFlowFromText } from './application/run-flow.js';
import { exitCodeFor, BLOCKED } from './domain/outcome.js';
import { createPorts } from './compose.js';
import { readStdin } from './infrastructure/events.js';

const RUN_LIMIT_MS = 10 * 60 * 1000;

async function main() {
  const controller = new AbortController();
  const stop = () => controller.abort();
  process.once('SIGTERM', stop);
  process.once('SIGINT', stop);
  const timer = setTimeout(stop, RUN_LIMIT_MS);
  try {
    const text = await readStdin(process.stdin);
    const result = await runFlowFromText(text, {
      ports: createPorts({ stdout: process.stdout, stderr: process.stderr }),
      signal: controller.signal,
      inContainer: process.env.FLOW_RUNNER_IN_CONTAINER === '1',
    });
    process.exitCode = exitCodeFor(result.outcome);
  } catch (error) {
    process.stderr.write(`flow runner failed: ${error.message}\n`);
    process.stdout.write(
      `${JSON.stringify({ event: 'flow_finished', outcome: BLOCKED, video: null, trace: null, not_run: [] })}\n`,
    );
    process.exitCode = exitCodeFor(BLOCKED);
  } finally {
    clearTimeout(timer);
  }
}

await main();
// An interrupted step may still be polling; without this the process would outlive its result.
process.exit();
