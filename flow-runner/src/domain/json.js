export function parseJsonText(text) {
  try {
    return { ok: true, value: JSON.parse(text) };
  } catch {
    return { ok: false };
  }
}

export function isFiniteNumber(value) {
  return typeof value === 'number' && Number.isFinite(value);
}

export function jsonEqual(actual, expected) {
  if (Array.isArray(actual)) {
    return (
      Array.isArray(expected) &&
      actual.length === expected.length &&
      actual.every((item, index) => jsonEqual(item, expected[index]))
    );
  }
  if (actual !== null && typeof actual === 'object') {
    if (expected === null || typeof expected !== 'object' || Array.isArray(expected)) {
      return false;
    }
    const keys = Object.keys(actual);
    return (
      keys.length === Object.keys(expected).length &&
      keys.every((key) => Object.hasOwn(expected, key) && jsonEqual(actual[key], expected[key]))
    );
  }
  return actual === expected;
}
