import { fail } from './parse-common.js';

const ARRAY_INDEX = /^(0|[1-9]\d*)$/;
const NOT_FOUND = Symbol('not-found');

export function parsePointer(pointer, where = 'pointer') {
  if (typeof pointer !== 'string') {
    fail(where, 'must be a string');
  }
  if (pointer === '') {
    return [];
  }
  if (!pointer.startsWith('/')) {
    fail(where, 'must be empty or start with "/"');
  }
  const rawTokens = pointer.slice(1).split('/');
  if (rawTokens.some((token) => /~(?![01])/.test(token))) {
    fail(where, 'contains an invalid "~" escape');
  }
  return rawTokens.map((token) => token.replaceAll('~1', '/').replaceAll('~0', '~'));
}

export function requirePointer(pointer, where) {
  parsePointer(pointer, where);
  return pointer;
}

export function resolvePointer(document, pointer) {
  if (document === undefined) {
    return { found: false };
  }
  let current = document;
  for (const token of parsePointer(pointer)) {
    current = childOf(current, token);
    if (current === NOT_FOUND) {
      return { found: false };
    }
  }
  return { found: true, value: current };
}

function childOf(node, token) {
  if (Array.isArray(node)) {
    return ARRAY_INDEX.test(token) && Number(token) < node.length ? node[Number(token)] : NOT_FOUND;
  }
  if (node !== null && typeof node === 'object' && Object.hasOwn(node, token)) {
    return node[token];
  }
  return NOT_FOUND;
}
