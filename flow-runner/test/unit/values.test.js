import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { FailedError, InvalidInputError } from '../../src/domain/errors.js';
import { compareToExpected, resolveExpected } from '../../src/domain/expectation.js';
import { jsonEqual } from '../../src/domain/json.js';
import { describeValue, truncate } from '../../src/domain/messages.js';
import { parsePointer, resolvePointer } from '../../src/domain/pointer.js';
import { BLOCKED, FAILED, PASSED, exitCodeFor } from '../../src/domain/outcome.js';

describe('parsePointer and resolvePointer (RFC 6901)', () => {
  test('parses escapes and rejects a bad tilde', () => {
    assert.deepEqual(parsePointer(''), []);
    assert.deepEqual(parsePointer('/a~1b/~0'), ['a/b', '~']);
    assert.throws(() => parsePointer('/a~2'), InvalidInputError);
    assert.throws(() => parsePointer('a'), InvalidInputError);
  });

  const doc = { stock: 4, items: [{ id: 'x' }], 'a/b': { '~': 7 } };
  const cases = [
    ['', { found: true, value: doc }],
    ['/stock', { found: true, value: 4 }],
    ['/items/0/id', { found: true, value: 'x' }],
    ['/a~1b/~0', { found: true, value: 7 }],
    ['/items/1', { found: false }],
    ['/items/-', { found: false }],
    ['/missing', { found: false }],
    ['/stock/deeper', { found: false }],
  ];
  for (const [pointer, expected] of cases) {
    test(`resolves "${pointer}"`, () => assert.deepEqual(resolvePointer(doc, pointer), expected));
  }
});

test('an answer that is not JSON has nothing to find, even at the root', () => {
  assert.deepEqual(resolvePointer(undefined, ''), { found: false });
});

describe('jsonEqual', () => {
  const cases = [
    [1, 1, true],
    [{ a: [1, { b: null }] }, { a: [1, { b: null }] }, true],
    [{ a: 1 }, { a: 1, b: 2 }, false],
    [[1, 2], [2, 1], false],
    ['1', 1, false],
    [{ a: 1 }, [1], false],
  ];
  for (const [actual, expected, same] of cases) {
    test(`${JSON.stringify(actual)} vs ${JSON.stringify(expected)}`, () => assert.equal(jsonEqual(actual, expected), same));
  }
});

describe('resolveExpected and compareToExpected', () => {
  const memory = new Map([['before', 10], ['label', 'ten']]);

  test('remembered with plus -2 gives 8 and is numeric', () => {
    const expected = resolveExpected({ kind: 'remembered', name: 'before', plus: -2 }, memory);
    assert.deepEqual(expected, { value: 8, numeric: true });
    assert.equal(compareToExpected({ pointer: '/stock', found: true, actual: 8, expected }).matched, true);
  });

  test('a non-number actual with a non-zero plus does not match and says so', () => {
    const expected = resolveExpected({ kind: 'remembered', name: 'before', plus: -2 }, memory);
    const verdict = compareToExpected({ pointer: '/stock', found: true, actual: 'eight', expected });
    assert.equal(verdict.matched, false);
    assert.match(verdict.reason, /not a finite number/);
  });

  test('a remembered non-number with a non-zero plus fails before any compare', () => {
    assert.throws(() => resolveExpected({ kind: 'remembered', name: 'label', plus: 1 }, memory), FailedError);
  });

  test('a remembered name that was never set fails', () => {
    assert.throws(() => resolveExpected({ kind: 'remembered', name: 'nope', plus: 0 }, memory), FailedError);
  });

  test('a pointer that finds nothing says so', () => {
    const expected = resolveExpected({ kind: 'literal', value: 1 }, memory);
    const verdict = compareToExpected({ pointer: '/x', found: false, actual: undefined, expected });
    assert.equal(verdict.matched, false);
    assert.match(verdict.reason, /found nothing/);
  });
});

describe('messages and outcomes', () => {
  test('truncates text to 200 characters', () => {
    assert.equal(truncate('x'.repeat(250)), `${'x'.repeat(200)}...`);
    assert.equal(truncate('short'), 'short');
  });

  test('describeValue masks secret keys', () => {
    assert.equal(describeValue({ token: 'abc', ok: 1 }), '{"token":"***","ok":1}');
  });

  test('maps outcomes to exit codes', () => {
    assert.equal(exitCodeFor(PASSED), 0);
    assert.equal(exitCodeFor(FAILED), 1);
    assert.equal(exitCodeFor(BLOCKED), 2);
  });
});
