import { InvalidInputError } from './errors.js';

const MAX_TEXT_LENGTH = 2000;
const MAX_PATH_LENGTH = 2048;
export const ID_PATTERN = /^[a-z0-9_-]{1,40}$/;
const VARIABLE_PATTERN = /^[A-Za-z0-9_]{1,40}$/;
const PATH_FORBIDDEN = /\\|\s|[\u0000-\u001f\u007f]|#|\.\.|:\/\//;

export function fail(where, message) {
  throw new InvalidInputError(`${where}: ${message}`);
}

export function requireObject(value, where) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    fail(where, 'must be an object');
  }
  return value;
}

export function readFields(value, where, required, optional = []) {
  requireObject(value, where);
  const allowed = [...required, ...optional];
  for (const key of Object.keys(value)) {
    if (!allowed.includes(key)) {
      fail(where, `unknown key "${key}"`);
    }
  }
  for (const key of required) {
    if (!Object.hasOwn(value, key)) {
      fail(where, `missing key "${key}"`);
    }
  }
  return value;
}

export function requireText(value, where, { min = 1, max = MAX_TEXT_LENGTH } = {}) {
  if (typeof value !== 'string' || value.length < min || value.length > max) {
    fail(where, `must be a string of ${min} to ${max} characters`);
  }
  return value;
}

export function requireEnum(value, options, where) {
  if (!options.includes(value)) {
    fail(where, `must be one of ${options.join(', ')}`);
  }
  return value;
}

export function requireInteger(value, where, min, max) {
  if (!Number.isInteger(value) || value < min || value > max) {
    fail(where, `must be an integer from ${min} to ${max}`);
  }
  return value;
}

export function requireFiniteNumber(value, where) {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    fail(where, 'must be a finite number');
  }
  return value;
}

export function requireId(value, where) {
  if (typeof value !== 'string' || !ID_PATTERN.test(value)) {
    fail(where, 'must match [a-z0-9_-]{1,40}');
  }
  return value;
}

export function requireVariable(value, where) {
  if (typeof value !== 'string' || !VARIABLE_PATTERN.test(value)) {
    fail(where, 'must match [A-Za-z0-9_]{1,40}');
  }
  return value;
}

export function requirePath(value, where) {
  if (typeof value !== 'string' || !value.startsWith('/') || value.startsWith('//')) {
    fail(where, 'must start with a single "/"');
  }
  if (value.length > MAX_PATH_LENGTH || PATH_FORBIDDEN.test(value)) {
    fail(where, 'contains a forbidden character or sequence');
  }
  return value;
}

export function requireAbsolutePath(value, where) {
  if (typeof value !== 'string' || !value.startsWith('/') || value.includes('\0')) {
    fail(where, 'must be an absolute path');
  }
  return value;
}
