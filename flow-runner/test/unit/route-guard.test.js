import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { BlockedError } from '../../src/domain/errors.js';
import { createRouteGuard } from '../../src/infrastructure/route-guard.js';

const guard = () => createRouteGuard(new Set(['app.test']));

describe('route guard', () => {
  test('admits an allowed host and notes nothing', () => {
    const subject = guard();
    assert.equal(subject.admit('https://app.test/a.js'), true);
    assert.equal(subject.refusedNote(), '');
    assert.doesNotThrow(() => subject.assertContained());
  });

  test('refuses a third-party resource without blocking the step', () => {
    const subject = guard();
    assert.equal(subject.admit('https://cdn.test/a.js'), false);
    assert.doesNotThrow(() => subject.assertContained());
    assert.match(subject.refusedNote(), /https:\/\/cdn\.test/);
  });

  test('blocks when the page itself leaves the allowlist', () => {
    const subject = guard();
    assert.equal(subject.admit('https://other.test/', { isPage: true }), false);
    assert.throws(() => subject.assertContained(), BlockedError);
  });

  test('blocks when a redirect leaves the allowlist', () => {
    const subject = guard();
    subject.noteRedirect('https://other.test/');
    assert.throws(() => subject.assertContained(), BlockedError);
  });
});
