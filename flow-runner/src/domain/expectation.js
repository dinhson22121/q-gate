import { FailedError } from './errors.js';
import { isFiniteNumber, jsonEqual } from './json.js';
import { describeValue } from './messages.js';

export function resolveExpected(expected, memory) {
  if (expected.kind === 'literal') {
    return { value: expected.value, numeric: false };
  }
  if (!memory.has(expected.name)) {
    throw new FailedError(`no value was remembered as "${expected.name}"`);
  }
  const base = memory.get(expected.name);
  if (expected.plus === 0) {
    return { value: base, numeric: false };
  }
  if (!isFiniteNumber(base)) {
    throw new FailedError(`remembered "${expected.name}" is not a finite number: ${describeValue(base)}`);
  }
  return { value: base + expected.plus, numeric: true };
}

export function compareToExpected({ pointer, found, actual, expected }) {
  if (!found) {
    return { matched: false, reason: `pointer "${pointer}" found nothing in the response` };
  }
  if (expected.numeric && !isFiniteNumber(actual)) {
    return { matched: false, reason: `pointer "${pointer}" is not a finite number: ${describeValue(actual)}` };
  }
  return {
    matched: jsonEqual(actual, expected.value),
    reason: `expected ${describeValue(expected.value)}, actual ${describeValue(actual)}`,
  };
}
