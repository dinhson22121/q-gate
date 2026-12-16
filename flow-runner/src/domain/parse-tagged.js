// The only module that knows the externally tagged shape of targets and expected values.
import { fail, readFields, requireFiniteNumber, requireObject, requireText, requireVariable } from './parse-common.js';

const ROLE_PATTERN = /^[a-z]+(-[a-z]+)*$/;
const MAX_ROLE_NAME_LENGTH = 40;

function singleTag(value, where, tags) {
  requireObject(value, where);
  const keys = Object.keys(value);
  if (keys.length !== 1 || !tags.includes(keys[0])) {
    fail(where, `must have exactly one of ${tags.join(', ')}`);
  }
  return keys[0];
}

export function parseTarget(value, where) {
  const tag = singleTag(value, where, ['role', 'label']);
  if (tag === 'label') {
    const label = readFields(value.label, `${where}.label`, ['text']);
    return { kind: 'label', text: requireText(label.text, `${where}.label.text`) };
  }
  const role = readFields(value.role, `${where}.role`, ['role', 'name']);
  if (typeof role.role !== 'string' || role.role.length > MAX_ROLE_NAME_LENGTH || !ROLE_PATTERN.test(role.role)) {
    fail(`${where}.role`, 'must be a lower-case ARIA role such as "button"');
  }
  return { kind: 'role', role: role.role, name: requireText(role.name, `${where}.role.name`) };
}

export function parseExpected(value, where) {
  const tag = singleTag(value, where, ['literal', 'remembered']);
  if (tag === 'literal') {
    return { kind: 'literal', value: readFields(value.literal, `${where}.literal`, ['value']).value };
  }
  const remembered = readFields(value.remembered, `${where}.remembered`, ['name'], ['plus']);
  const plus = remembered.plus === undefined ? 0 : requireFiniteNumber(remembered.plus, `${where}.remembered.plus`);
  return {
    kind: 'remembered',
    name: requireVariable(remembered.name, `${where}.remembered.name`),
    plus,
  };
}
