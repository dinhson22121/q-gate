import { BLOCKED, PASSED } from '../domain/outcome.js';
import { executeStep } from './execute-step.js';
import { untilAborted } from './race.js';

export async function runSteps(steps, ctx, { signal, events }) {
  for (const [index, step] of steps.entries()) {
    if (signal.aborted) {
      return { outcome: BLOCKED, notRun: idsFrom(steps, index) };
    }
    events.emit({ event: 'step_started', id: step.id });
    const started = ctx.clock.now();
    const result = await untilAborted(executeStep(step, index, ctx), signal);
    events.emit({
      event: 'step_finished',
      id: step.id,
      outcome: result.outcome,
      message: result.message,
      duration_ms: ctx.clock.now() - started,
      evidence: result.evidence,
    });
    if (result.outcome !== PASSED) {
      return { outcome: result.outcome, notRun: idsFrom(steps, index + 1) };
    }
  }
  return { outcome: PASSED, notRun: [] };
}

function idsFrom(steps, from) {
  return steps.slice(from).map((step) => step.id);
}
