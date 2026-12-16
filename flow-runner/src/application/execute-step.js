import { FailedError } from '../domain/errors.js';
import { stepFileBase } from '../domain/evidence.js';
import { firstLine } from '../domain/messages.js';
import { BLOCKED, FAILED, PASSED } from '../domain/outcome.js';
import { isUiStep } from '../domain/flow-rules.js';
import { dispatch } from './dispatch.js';

export async function executeStep(step, index, ctx) {
  const at = { index, id: step.id, names: [] };
  const result = await performStep(step, at, ctx);
  if (isUiStep(step)) {
    await captureScreenshot(at, ctx);
  }
  return { ...result, evidence: at.names };
}

async function performStep(step, at, ctx) {
  try {
    const message = await dispatch(step, at, ctx);
    return { outcome: PASSED, message };
  } catch (error) {
    const outcome = error instanceof FailedError ? FAILED : BLOCKED;
    return { outcome, message: firstLine(error.message) };
  }
}

async function captureScreenshot(at, ctx) {
  if (!ctx.ui) {
    return;
  }
  const name = `${stepFileBase(at.index, at.id)}.png`;
  try {
    await ctx.ui.screenshot(name);
    at.names.push(name);
  } catch (error) {
    ctx.log(`screenshot ${name} failed: ${firstLine(error.message)}`);
  }
}
