import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { BlockedError } from '../../src/domain/errors.js';
import { isBrowserUrlAllowed, assertRequestAllowed } from '../../src/domain/allowlist.js';
import { buildRequest } from '../../src/domain/http-request.js';
import { nextRedirect } from '../../src/domain/redirect.js';
import { joinUrl, mapUrl, normalizeHostname } from '../../src/domain/url.js';

const hosts = new Set(['127.0.0.1']);

describe('joinUrl keeps the base path', () => {
  const cases = [
    ['https://host/shop', '/cart', 'https://host/shop/cart'],
    ['https://host/shop/', '/cart?x=1', 'https://host/shop/cart?x=1'],
    ['https://host', '/a', 'https://host/a'],
  ];
  for (const [base, path, expected] of cases) {
    test(`${base} + ${path}`, () => assert.equal(joinUrl(new URL(base), path).href, expected));
  }
});

describe('host mapping', () => {
  test('maps localhost, 127.0.0.1 and [::1] only inside a container', () => {
    assert.equal(normalizeHostname('localhost', true), 'host.docker.internal');
    assert.equal(normalizeHostname('[::1]', true), 'host.docker.internal');
    assert.equal(normalizeHostname('127.0.0.1', false), '127.0.0.1');
    assert.equal(mapUrl(new URL('http://127.0.0.1:9/x'), true).href, 'http://host.docker.internal:9/x');
  });
});

describe('allowlist', () => {
  test('API requests to a non-allowed host are blocked', () => {
    assert.throws(() => assertRequestAllowed('http://localhost:1/', hosts), BlockedError);
    assert.throws(() => assertRequestAllowed('ftp://127.0.0.1/', hosts), BlockedError);
    assert.doesNotThrow(() => assertRequestAllowed('http://127.0.0.1:1/', hosts));
  });

  const browserCases = [
    ['data:text/plain,hi', true],
    ['blob:http://127.0.0.1/uuid', true],
    ['about:blank', true],
    ['http://127.0.0.1:9/a.js', true],
    ['ws://127.0.0.1:9/socket', true],
    ['http://localhost:9/a.js', false],
    ['wss://other.test/socket', false],
    ['file:///etc/passwd', false],
  ];
  for (const [href, allowed] of browserCases) {
    test(`browser ${href} allowed=${allowed}`, () => assert.equal(isBrowserUrlAllowed(href, hosts), allowed));
  }
});

describe('redirects', () => {
  const request = { method: 'POST', url: 'http://127.0.0.1:1/orders', headers: { 'content-type': 'application/json' }, body: { q: 1 } };
  const redirect = (status, location, base = request) => nextRedirect(base, { status, headers: { location } }, false);

  test('303 becomes GET without body or content-type', () => {
    const next = redirect(303, '/done');
    assert.equal(next.method, 'GET');
    assert.equal(next.url, 'http://127.0.0.1:1/done');
    assert.equal(next.body, null);
    assert.deepEqual(next.headers, {});
  });

  test('302 after POST becomes GET', () => assert.equal(redirect(302, '/done').method, 'GET'));

  test('307 keeps method and body', () => {
    const next = redirect(307, '/again');
    assert.equal(next.method, 'POST');
    assert.deepEqual(next.body, { q: 1 });
  });

  test('an invalid Location fails the step with a clear message', () => {
    assert.throws(() => redirect(302, 'http://[bad'), { name: 'FailedError', message: /invalid address/ });
  });

  test('a response without Location is not a redirect', () => {
    assert.equal(nextRedirect(request, { status: 302, headers: {} }, false), null);
    assert.equal(nextRedirect(request, { status: 200, headers: { location: '/x' } }, false), null);
  });
});

describe('buildRequest', () => {
  test('adds a JSON content-type when there is a body', () => {
    const built = buildRequest({ method: 'POST', path: '/x', headers: {}, body: { a: 1 } }, 'http://h/x');
    assert.equal(built.headers['content-type'], 'application/json');
  });

  test('keeps a caller content-type and sends no header without a body', () => {
    const withType = buildRequest({ method: 'PUT', path: '/x', headers: { 'Content-Type': 'text/plain' }, body: 'hi' }, 'http://h/x');
    assert.deepEqual(withType.headers, { 'Content-Type': 'text/plain' });
    assert.deepEqual(buildRequest({ method: 'GET', path: '/x', headers: {}, body: null }, 'http://h/x').headers, {});
  });
});
