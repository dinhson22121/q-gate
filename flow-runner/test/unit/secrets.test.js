import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { runFlowFromText } from '../../src/application/run-flow.js';
import { BLOCKED, PASSED } from '../../src/domain/outcome.js';
import {
  containsSecretPlaceholder,
  parseSecrets,
  resolveSecretHeaders,
  resolveSecretString,
  scrubString,
  scrubValue,
  secretValues,
  typesSecret,
} from '../../src/domain/secrets.js';
import { createUiDriver } from '../../src/infrastructure/ui-driver.js';

describe('secrets resolution and scrubbing', () => {
  it('resolves username and password placeholders and blocks missing or unknown ones', () => {
    const secrets = parseSecrets({ username: 'alice', password: 's3cret-value' });
    assert.equal(resolveSecretString('{{secret.username}}', secrets), 'alice');
    assert.equal(resolveSecretString('Bearer {{secret.password}}', secrets), 'Bearer s3cret-value');
    assert.deepEqual(
      resolveSecretHeaders({ 'X-User': '{{secret.username}}', 'X-Token': '{{secret.password}}' }, secrets),
      { 'X-User': 'alice', 'X-Token': 's3cret-value' },
    );
    assert.equal(containsSecretPlaceholder('plain'), false);
    assert.equal(containsSecretPlaceholder('{{secret.password}}'), true);
    assert.throws(() => resolveSecretString('{{secret.password}}', { username: 'alice' }), /missing secret: password/);
    assert.throws(() => resolveSecretString('{{secret.token}}', secrets), /unsupported secret placeholder/);
  });

  it('scrubs secret values from strings, nested JSON, events, and evidence files', async () => {
    const values = secretValues({ username: 'alice', password: 'super-secret-password' });
    assert.equal(scrubString('failed for super-secret-password and alice', values), 'failed for *** and ***');
    assert.deepEqual(scrubValue({ msg: 'echo super-secret-password', arr: ['alice'] }, values), {
      msg: 'echo ***',
      arr: ['***'],
    });

    const special = secretValues({ password: 'p@ss/"word\\1' });
    assert.equal(scrubString('raw=p@ss/"word\\1', special), 'raw=***');
    assert.equal(scrubString('escaped=' + JSON.stringify('p@ss/"word\\1').slice(1, -1), special), 'escaped=***');
    assert.equal(scrubString('url=' + encodeURIComponent('p@ss/"word\\1'), special), 'url=***');

    const spaced = secretValues({ password: 'Pa ss!1(x)+' });
    assert.equal(scrubString('q=Pa+ss%211%28x%29%2B&next=1', spaced), 'q=***&next=1');
    assert.equal(scrubString('q=Pa%20ss%211%28x%29%2B', spaced), 'q=***');
    assert.equal(scrubString(`q=${encodeURIComponent('Pa ss!1(x)+')}`, spaced), 'q=***');

    const events = [];
    const written = [];
    const input = JSON.stringify({
      flow: {
        title: 'auth header check',
        steps: [
          {
            id: 'call',
            title: 'call with secret header',
            action: {
              kind: 'api_call',
              request: { method: 'GET', path: '/me', headers: { 'X-Custom-Auth': '{{secret.password}}' } },
            },
          },
          { id: 'ok', title: 'status 200', action: { kind: 'check', check: { type: 'status_is', step: 'call', status: 200 } } },
        ],
      },
      environment: { ui_url: null, api_url: 'https://test.example', allowed_hosts: ['test.example'], allowed_risk: 'read_only' },
      output_dir: '/tmp/out',
      secrets: { username: 'alice', password: 'super-secret-password' },
    });

    const result = await runFlowFromText(input, {
      inContainer: false,
      signal: new AbortController().signal,
      ports: {
        log: () => {},
        events: { emit: (e) => events.push(e) },
        clock: { now: () => 100, sleep: async () => {} },
        createEvidenceWriter: async () => ({ writeJson: async (n, v) => written.push({ n, v }) }),
        openApi: async () => ({
          send: async (req) => {
            assert.equal(req.headers['X-Custom-Auth'], 'super-secret-password');
            return { status: 200, headers: {}, text: JSON.stringify({ echoed: 'super-secret-password' }) };
          },
          close: async () => {},
        }),
        openBrowser: async () => {
          throw new Error('should not open browser');
        },
      },
    });

    assert.equal(result.outcome, PASSED);
    const dumped = JSON.stringify({ events, written });
    assert.equal(dumped.includes('super-secret-password'), false);
    assert.equal(dumped.includes('***'), true);
  });

  it('types a password only into a password field', async () => {
    const filled = [];
    const page = (tagName, type) => ({
      getByLabel: () => ({
        first: () => ({ waitFor: async () => {} }),
        count: async () => 1,
        evaluate: async (check) => check({ tagName, type }),
        fill: async (value) => filled.push(value),
      }),
    });
    const guard = { assertContained: () => {}, refusedNote: () => '' };
    const uiFor = (tagName, type) => createUiDriver(page(tagName, type), guard, { outputDir: '/tmp', timeoutMs: 1000 });
    const target = { kind: 'label', text: 'Password' };

    await uiFor('INPUT', 'text').fill(target, 'note');
    await uiFor('INPUT', 'password').fill(target, 'pw123', { masked: true });
    await assert.rejects(uiFor('INPUT', 'text').fill(target, 'pw123', { masked: true }), /not a password field/);
    await assert.rejects(uiFor('TEXTAREA', 'password').fill(target, 'pw123', { masked: true }), /not a password field/);
    assert.deepEqual(filled, ['note', 'pw123']);
  });

  it('knows which flows type a secret into the page', () => {
    const fill = (value) => ({ action: { kind: 'fill', value } });
    assert.equal(typesSecret([fill('2'), { action: { kind: 'click' } }]), false);
    assert.equal(typesSecret([fill('2'), fill('{{secret.username}}')]), true);
  });

  it('scrubs base64 and base64url forms (padded and unpadded) of secrets and username:password', () => {
    const rawPw = 's?p/w+1>';
    const secrets = { username: 'alice', password: rawPw };
    const values = secretValues(secrets);
    const pwB64 = Buffer.from(rawPw, 'utf8').toString('base64');
    const pwB64NoPad = pwB64.replace(/=+$/, '');
    const pwB64Url = pwB64.replace(/\+/g, '-').replace(/\//g, '_');
    const pwB64UrlNoPad = pwB64NoPad.replace(/\+/g, '-').replace(/\//g, '_');
    const pairB64 = Buffer.from(`alice:${rawPw}`, 'utf8').toString('base64');
    const pairB64UrlNoPad = pairB64.replace(/=+$/, '').replace(/\+/g, '-').replace(/\//g, '_');

    assert.equal(scrubString(`a=${pwB64} b=${pwB64NoPad} c=${pwB64Url} d=${pwB64UrlNoPad}`, values), 'a=*** b=*** c=*** d=***');
    assert.equal(scrubString(`Basic ${pairB64} url=${pairB64UrlNoPad}`, values), 'Basic *** url=***');

  });

  it('masks a short secret itself but not its shortest encoded form', () => {
    const values = secretValues({ username: 'qa', password: 'x1' });
    assert.equal(scrubString('user=qa pass=x1', values), 'user=*** pass=***');
    assert.equal(scrubString('cWE', values), 'cWE');
  });
});
