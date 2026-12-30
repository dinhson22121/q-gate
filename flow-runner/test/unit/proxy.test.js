import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { browserNetworkArgs, proxyFromEnv } from '../../src/infrastructure/proxy.js';

const PROXY = { server: 'http://qgate-proxy:3128', address: 'qgate-proxy:3128', hostname: 'qgate-proxy' };

describe('proxy of the runner container', () => {
  test('is read from the environment, and absent without one', () => {
    assert.deepEqual(proxyFromEnv({ https_proxy: 'http://qgate-proxy:3128' }), PROXY);
    assert.equal(proxyFromEnv({ HTTP_PROXY: '' }), null);
  });

  test('without a proxy only the allowed hosts resolve', () => {
    assert.deepEqual(browserNetworkArgs(new Set(['shop.test']), null), [
      '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE shop.test',
    ]);
  });

  test('with a proxy only the allowed hosts are sent to it', () => {
    const [rules, pac] = browserNetworkArgs(new Set(['shop.test']), PROXY);
    const script = Buffer.from(pac.split('base64,')[1], 'base64').toString();
    const route = (host) => vm.runInNewContext(`${script}; FindProxyForURL('', ${JSON.stringify(host)})`);

    assert.equal(rules, '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE shop.test, EXCLUDE qgate-proxy');
    assert.equal(route('Shop.test'), 'PROXY qgate-proxy:3128');
    assert.equal(route('evil.test'), 'DIRECT');
  });
});
