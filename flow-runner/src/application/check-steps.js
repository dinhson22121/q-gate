import { BlockedError, FailedError } from '../domain/errors.js';
import { compareToExpected, resolveExpected } from '../domain/expectation.js';
import { resolvePointer } from '../domain/pointer.js';

export function runRemember(action, ctx) {
  const result = resultOf(ctx, action.step);
  const found = resolvePointer(result.json, action.pointer);
  if (!found.found) {
    throw new FailedError(`pointer "${action.pointer}" found nothing in step "${action.step}"`);
  }
  ctx.state.memory.set(action.name, found.value);
  return `remembered ${action.name}`;
}

export function runStoredCheck(check, ctx) {
  const result = resultOf(ctx, check.step);
  return check.type === 'status_is' ? checkStatus(check, result) : checkValue(check, result, ctx);
}

function checkStatus(check, result) {
  if (result.status !== check.status) {
    throw new FailedError(`expected status ${check.status}, actual ${result.status}`);
  }
  return `status is ${check.status}`;
}

function checkValue(check, result, ctx) {
  const expected = resolveExpected(check.expected, ctx.state.memory);
  const found = resolvePointer(result.json, check.pointer);
  const verdict = compareToExpected({
    pointer: check.pointer,
    found: found.found,
    actual: found.value,
    expected,
  });
  if (!verdict.matched) {
    throw new FailedError(verdict.reason);
  }
  return `value matched at "${check.pointer}"`;
}

function resultOf(ctx, id) {
  const result = ctx.state.results.get(id);
  if (!result) {
    throw new BlockedError(`step "${id}" has no recorded response`);
  }
  return result;
}
