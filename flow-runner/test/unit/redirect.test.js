import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { nextRedirect } from '../../src/domain/redirect.js';

describe('redirect secret and header stripping', () => {
  const baseHeaders = {
    Authorization: 'Bearer tok',
    Cookie: 'sid=123',
    'Proxy-Authorization': 'Basic abc',
    'X-Api-Key': 'key-1',
    'X-Custom-Secret': 'my-secret-value',
    Accept: 'application/json',
    'Content-Type': 'application/json',
  };

  it('keeps auth, secret headers, and 307 body on same-origin redirects', () => {
    const req = {
      method: 'POST',
      url: 'https://api.example.com/v1/login',
      headers: baseHeaders,
      body: JSON.stringify({ password: 'my-secret-value' }),
    };
    const next = nextRedirect(
      req,
      { status: 307, headers: { location: '/v2/login' } },
      false,
      { secretHeaders: ['x-custom-secret'], secretValues: ['my-secret-value'] },
    );

    assert.equal(next.url, 'https://api.example.com/v2/login');
    assert.equal(next.method, 'POST');
    assert.equal(next.body, req.body);
    assert.equal(next.headers.Authorization, 'Bearer tok');
    assert.equal(next.headers.Cookie, 'sid=123');
    assert.equal(next.headers['Proxy-Authorization'], 'Basic abc');
    assert.equal(next.headers['X-Api-Key'], 'key-1');
    assert.equal(next.headers['X-Custom-Secret'], 'my-secret-value');
    assert.equal(next.headers.Accept, 'application/json');
  });

  it('drops auth and secret-placeholder headers on cross-origin redirects', () => {
    const req = {
      method: 'GET',
      url: 'https://api.example.com/v1/me',
      headers: baseHeaders,
      body: null,
    };
    const next = nextRedirect(
      req,
      { status: 302, headers: { location: 'https://cdn.other.example/profile' } },
      false,
      { secretHeaders: ['x-custom-secret'], secretValues: ['my-secret-value'] },
    );

    assert.equal(next.url, 'https://cdn.other.example/profile');
    assert.equal(next.headers.Authorization, undefined);
    assert.equal(next.headers.Cookie, undefined);
    assert.equal(next.headers['Proxy-Authorization'], undefined);
    assert.equal(next.headers['X-Api-Key'], undefined);
    assert.equal(next.headers['X-Custom-Secret'], undefined);
    assert.equal(next.headers.Accept, 'application/json');
  });

  it('drops secret-bearing body and switches to GET on cross-origin 307/308', () => {
    const req = {
      method: 'POST',
      url: 'https://api.example.com/v1/submit',
      headers: baseHeaders,
      body: JSON.stringify({ password: 'my-secret-value' }),
    };
    for (const status of [307, 308]) {
      const next = nextRedirect(
        req,
        { status, headers: { location: 'https://other.example.com/target' } },
        false,
        { secretHeaders: ['x-custom-secret'], secretValues: ['my-secret-value'] },
      );
      assert.equal(next.method, 'GET');
      assert.equal(next.body, null);
      assert.equal(next.headers['Content-Type'], undefined);
      assert.equal(next.headers.Authorization, undefined);
    }

    const safeReq = {
      method: 'POST',
      url: 'https://api.example.com/v1/submit',
      headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
      body: JSON.stringify({ hello: 'world' }),
    };
    const kept = nextRedirect(
      safeReq,
      { status: 307, headers: { location: 'https://other.example.com/target' } },
      false,
      { secretValues: ['my-secret-value'] },
    );
    assert.equal(kept.method, 'POST');
    assert.equal(kept.body, safeReq.body);
  });
});
