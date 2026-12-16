import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { exchangeEvidence, stepFileBase } from '../../src/domain/evidence.js';
import { maskHeaders, maskJson } from '../../src/domain/mask.js';

describe('masking', () => {
  test('masks sensitive headers case-insensitively and keeps others', () => {
    const masked = maskHeaders({ Authorization: 'Bearer x', 'X-Api-Key': 'k', 'Set-Cookie': 'c', Accept: 'json' });
    assert.deepEqual(masked, { Authorization: '***', 'X-Api-Key': '***', 'Set-Cookie': '***', Accept: 'json' });
  });

  test('masks JSON keys containing password, token, secret or authorization at any depth', () => {
    const masked = maskJson({ Password: 'p', nested: [{ accessToken: 't', client_secret: 's', Authorization: 'a' }], ok: 1 });
    assert.deepEqual(masked, { Password: '***', nested: [{ accessToken: '***', client_secret: '***', Authorization: '***' }], ok: 1 });
  });
});

describe('evidence', () => {
  test('names files with a two digit index and the step id', () => {
    assert.equal(stepFileBase(0, 'stock-before'), '01-stock-before');
    assert.equal(stepFileBase(11, 'x'), '12-x');
  });

  test('records request and response with masked secrets', () => {
    const evidence = exchangeEvidence(
      { method: 'POST', url: 'http://h/x', headers: { Authorization: 'Bearer z' }, body: { password: 'hunter2' } },
      { status: 201, url: 'http://h/x', headers: { cookie: 'a=b' }, text: '{"token":"abc","ok":true}' },
    );
    assert.deepEqual(evidence.request.headers, { Authorization: '***' });
    assert.deepEqual(evidence.request.body, { password: '***' });
    assert.deepEqual(evidence.response.headers, { cookie: '***' });
    assert.deepEqual(evidence.response.body, { token: '***', ok: true });
  });

  test('cuts a large body at 64 KB with a marker', () => {
    const evidence = exchangeEvidence(
      { method: 'GET', url: 'http://h/x', headers: {}, body: null },
      { status: 200, url: 'http://h/x', headers: {}, text: 'x'.repeat(100 * 1024) },
    );
    assert.match(evidence.response.body, /truncated at 64 KB/);
    assert.ok(evidence.response.body.length < 70 * 1024);
  });

  test('records a transport error instead of a response', () => {
    const evidence = exchangeEvidence({ method: 'GET', url: 'http://h/x', headers: {}, body: null }, { error: 'ECONNREFUSED' });
    assert.deepEqual(evidence, { request: { method: 'GET', url: 'http://h/x', headers: {}, body: null }, error: 'ECONNREFUSED' });
  });
});
