import { describe, test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, readdir, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { runFlowFromText } from '../../src/application/run-flow.js';
import { createPorts } from '../../src/compose.js';
import { apiCall, checkStatus, environment, runText, step } from '../support/builders.js';
import { startRecorder, startTestApp } from '../support/test-app.js';
import { startTestProxy } from '../support/test-proxy.js';

const TIMEOUT_MS = 30000;

function capture() {
  const lines = [];
  return {
    write: (chunk) => lines.push(chunk),
    events: () => lines.join('').split('\n').filter(Boolean).map((line) => JSON.parse(line)),
  };
}

async function runWith(text, env = {}) {
  const stdout = capture();
  const stderr = capture();
  const ports = createPorts({ stdout, stderr, env });
  const result = await runFlowFromText(text, { ports, signal: new AbortController().signal, inContainer: false });
  return { result, events: stdout.events() };
}

const stepResult = (events, id) => events.filter((event) => event.event === 'step_finished' && event.id === id).at(-1);

const shopSteps = () => [
  step('stock-before', apiCall('/api/stock')),
  step('remember-before', { kind: 'remember', name: 'before', step: 'stock-before', pointer: '/stock' }),
  step('open-shop', { kind: 'open_page', path: '/shop' }),
  step('fill-quantity', { kind: 'fill', target: { label: { text: 'Quantity' } }, value: '2' }),
  step('place-order', { kind: 'click', target: { role: { role: 'button', name: 'Place order' } } }, 'writes'),
  step('order-visible', { kind: 'check', check: { type: 'text_visible', text: 'Order placed' } }),
  step('stock-after', {
    kind: 'wait_until',
    request: { method: 'GET', path: '/api/stock' },
    pointer: '/stock',
    expected: { remembered: { name: 'before', plus: -2 } },
    timeout_secs: 5,
  }),
];

describe('flow runner against a real app and Chromium', () => {
  let foreign;
  let app;
  let bugApp;
  let outputDir;

  before(async () => {
    foreign = await startRecorder();
    app = await startTestApp({ foreignUrl: foreign.url });
    bugApp = await startTestApp({ foreignUrl: foreign.url, bugStock: true });
    outputDir = await mkdtemp(join(tmpdir(), 'flow-runner-'));
  });

  after(async () => {
    await app.close();
    await bugApp.close();
    await foreign.close();
    await rm(outputDir, { recursive: true, force: true });
  });

  const env = (base, risk = 'writes') => environment({ ui_url: base, api_url: base, allowed_hosts: ['127.0.0.1'], allowed_risk: risk });

  test('a passing order flow passes and records video, trace and evidence', { timeout: TIMEOUT_MS }, async () => {
    const dir = await mkdtemp(join(outputDir, 'pass-'));
    const { result, events } = await runWith(runText({ steps: shopSteps(), environment: env(app.url), outputDir: dir }));
    assert.equal(result.outcome, 'passed');
    assert.equal(result.video, 'video.webm');
    assert.equal(result.trace, 'trace.zip');
    assert.deepEqual(result.notRun, []);
    assert.equal(stepResult(events, 'stock-after').outcome, 'passed');
    const files = await readdir(dir);
    assert.ok(files.includes('03-open-shop.png'));
    assert.ok(files.includes('01-stock-before.json'));
  });

  test('a login flow leaves no trace and no secret in its text evidence', { timeout: TIMEOUT_MS }, async () => {
    const dir = await mkdtemp(join(outputDir, 'login-'));
    const secrets = { username: 'flow-user', password: 'Flow-Pw-7391' };
    const steps = [
      step('open-login', { kind: 'open_page', path: '/login' }),
      step('user', { kind: 'fill', target: { label: { text: 'User' } }, value: '{{secret.username}}' }),
      step('password', { kind: 'fill', target: { label: { text: 'Password' } }, value: '{{secret.password}}' }),
      step('sign-in', { kind: 'click', target: { role: { role: 'button', name: 'Sign in' } } }, 'writes'),
      step('welcome', { kind: 'check', check: { type: 'text_visible', text: 'Welcome' } }),
    ];
    const { result, events } = await runWith(runText({ steps, environment: env(app.url), outputDir: dir, secrets }));
    assert.equal(result.outcome, 'passed');
    assert.equal(result.trace, null);
    assert.equal(result.video, 'video.webm');
    const files = await readdir(dir);
    assert.ok(!files.includes('trace.zip'));
    assert.ok(files.includes('01-open-login.png'));
    const contents = await Promise.all(files.map((name) => readFile(join(dir, name))));
    assert.ok(contents.every((content) => !content.includes(secrets.password)));
    assert.ok(!JSON.stringify(events).includes(secrets.password));
  });

  test('the same flow against a stock bug fails at the wait step', { timeout: TIMEOUT_MS }, async () => {
    const dir = await mkdtemp(join(outputDir, 'bug-'));
    const steps = shopSteps().map((item) => (item.id === 'stock-after' ? { ...item, action: { ...item.action, timeout_secs: 2 } } : item));
    const { result, events } = await runWith(runText({ steps, environment: env(bugApp.url), outputDir: dir }));
    assert.equal(result.outcome, 'failed');
    assert.equal(stepResult(events, 'stock-after').outcome, 'failed');
  });

  test('an API redirect to a host outside allowed_hosts is blocked and never reaches it', { timeout: TIMEOUT_MS }, async () => {
    const before = foreign.hits();
    const steps = [step('redirect', apiCall('/api/redirect-out')), checkStatus('redirect', 302)];
    const { result, events } = await runWith(runText({ steps, environment: env(app.url, 'read_only'), outputDir }));
    assert.equal(result.outcome, 'blocked');
    assert.equal(stepResult(events, 'redirect').outcome, 'blocked');
    assert.equal(foreign.hits(), before);
  });

  test('a page resource from a host outside allowed_hosts is refused but does not stop the flow', { timeout: TIMEOUT_MS }, async () => {
    const before = foreign.hits();
    const steps = [
      step('open-foreign', { kind: 'open_page', path: '/foreign-resource' }),
      step('loaded', { kind: 'check', check: { type: 'text_visible', text: 'Loaded' } }),
    ];
    const { result, events } = await runWith(runText({ steps, environment: env(app.url), outputDir }));
    assert.equal(result.outcome, 'passed');
    assert.equal(stepResult(events, 'loaded').outcome, 'passed');
    assert.equal(foreign.hits(), before);
  });

  test('a failure names the hosts whose resources were refused', { timeout: TIMEOUT_MS }, async () => {
    const steps = [
      step('open-foreign', { kind: 'open_page', path: '/foreign-resource' }),
      step('missing', { kind: 'check', check: { type: 'text_visible', text: 'Never shown' } }),
    ];
    const { result, events } = await runWith(
      runText({ steps, environment: env(app.url), outputDir, stepTimeoutMs: 2000 }),
    );
    assert.equal(result.outcome, 'failed');
    assert.match(stepResult(events, 'missing').message, /refused resources from http:\/\/localhost/);
  });

  test('a page that redirects outside allowed_hosts is blocked and never reaches it', { timeout: TIMEOUT_MS }, async () => {
    const before = foreign.hits();
    const steps = [
      step('leave', { kind: 'open_page', path: '/leave' }),
      step('seen', { kind: 'check', check: { type: 'text_visible', text: 'x' } }),
    ];
    const { result, events } = await runWith(runText({ steps, environment: env(app.url), outputDir }));
    assert.equal(result.outcome, 'blocked');
    assert.equal(stepResult(events, 'leave').outcome, 'blocked');
    assert.equal(foreign.hits(), before);
  });

  test('behind a proxy, page and API reach the app through it and nothing else does', { timeout: TIMEOUT_MS }, async () => {
    const shop = await startTestApp({ foreignUrl: 'http://foreign.test' });
    const proxy = await startTestProxy({ 'shop.test': Number(new URL(shop.url).port) });
    const shopEnv = environment({
      ui_url: 'http://shop.test', api_url: 'http://shop.test', allowed_hosts: ['shop.test'], allowed_risk: 'writes',
    });
    const leaving = [
      step('leave', { kind: 'open_page', path: '/leave' }),
      step('seen', { kind: 'check', check: { type: 'text_visible', text: 'x' } }),
    ];
    const run = (steps) => runWith(runText({ steps, environment: shopEnv, outputDir }), { HTTP_PROXY: proxy.url });
    const ordered = await run(shopSteps());
    const left = await run(leaving);
    await shop.close();
    await proxy.close();

    assert.equal(ordered.result.outcome, 'passed', JSON.stringify(ordered.events));
    assert.equal(left.result.outcome, 'blocked');
    assert.deepEqual([...new Set(proxy.seen)], ['shop.test']);
  });

  test('behind a proxy, an app that is down is blocked for page and API', { timeout: TIMEOUT_MS }, async (t) => {
    const closed = await startTestApp({ foreignUrl: foreign.url });
    const port = Number(new URL(closed.url).port);
    await closed.close();
    const proxy = await startTestProxy({ 'shop.test': port });
    t.after(() => proxy.close());
    const shopEnv = environment({ ui_url: 'http://shop.test', api_url: 'http://shop.test', allowed_hosts: ['shop.test'] });
    const openPage = [
      step('open', { kind: 'open_page', path: '/shop' }),
      step('seen', { kind: 'check', check: { type: 'text_visible', text: 'x' } }),
    ];
    const callApi = [step('call', apiCall('/api/stock')), checkStatus('call', 200)];
    for (const steps of [openPage, callApi]) {
      const { result, events } = await runWith(runText({ steps, environment: shopEnv, outputDir }), { HTTP_PROXY: proxy.url });
      assert.equal(result.outcome, 'blocked');
      assert.match(stepResult(events, steps[0].id).message, /did not answer: cannot connect to shop\.test/);
    }
  });

  test('behind a proxy, an https app that is down is blocked with its host in the reason', { timeout: TIMEOUT_MS }, async (t) => {
    const proxy = await startTestProxy({});
    t.after(() => proxy.close());
    const shopEnv = environment({ ui_url: 'https://shop.test', api_url: 'https://shop.test', allowed_hosts: ['shop.test'] });
    const steps = [
      step('open', { kind: 'open_page', path: '/shop' }),
      step('seen', { kind: 'check', check: { type: 'text_visible', text: 'x' } }),
    ];

    const { result, events } = await runWith(runText({ steps, environment: shopEnv, outputDir }), { HTTP_PROXY: proxy.url });

    assert.equal(result.outcome, 'blocked');
    assert.match(stepResult(events, 'open').message, /did not answer: cannot connect to shop\.test \(ERR_/);
  });

  test('pages are asked for in English, whatever the machine is set to', { timeout: TIMEOUT_MS }, async () => {
    const steps = [
      step('open', { kind: 'open_page', path: '/language' }),
      step('seen', { kind: 'check', check: { type: 'text_visible', text: 'language en-US' } }),
    ];

    const { result } = await runWith(runText({ steps, environment: environment({ ui_url: app.url, api_url: app.url }), outputDir }), { LANG: 'C' });

    assert.equal(result.outcome, 'passed');
  });

  test('pages are asked to keep still, because a browser without a graphics card cannot keep up with 3D', { timeout: TIMEOUT_MS }, async () => {
    const steps = [
      step('open', { kind: 'open_page', path: '/motion' }),
      step('seen', { kind: 'check', check: { type: 'text_visible', text: 'calm' } }),
    ];

    const { result } = await runWith(runText({ steps, environment: environment({ ui_url: app.url, api_url: app.url }), outputDir }));

    assert.equal(result.outcome, 'passed');
  });

  test('a text is absent only when it is not there and does not appear a moment later', { timeout: TIMEOUT_MS }, async () => {
    const outcomeOf = async (path, seen, gone) => {
      const steps = [
        step('open', { kind: 'open_page', path }),
        step('seen', { kind: 'check', check: { type: 'text_visible', text: seen } }),
        step('gone', { kind: 'check', check: { type: 'text_absent', text: gone } }),
      ];
      const env = environment({ ui_url: app.url, api_url: app.url });
      const { result, events } = await runWith(runText({ steps, environment: env, outputDir, stepTimeoutMs: 4000 }));
      return `${result.outcome}: ${stepResult(events, 'gone').message}`;
    };

    assert.equal(await outcomeOf('/late', 'Late', 'Never shown'), 'passed: text "Never shown" is not on the page');
    assert.match(await outcomeOf('/late', 'Late', 'Old banner'), /^failed: text "Old banner" (appeared|is still) on the page$/);
    assert.equal(await outcomeOf('/shop', 'Place order', 'Place order'), 'failed: text "Place order" is still on the page');
  });

  test('an ambiguous target is failed with the match count', { timeout: TIMEOUT_MS }, async () => {
    const steps = [
      step('open-ambiguous', { kind: 'open_page', path: '/ambiguous' }),
      step('press', { kind: 'click', target: { role: { role: 'button', name: 'Place order' } } }, 'writes'),
      step('done', { kind: 'check', check: { type: 'text_visible', text: 'Done' } }),
    ];
    const { result, events } = await runWith(runText({ steps, environment: env(app.url), outputDir }));
    assert.equal(result.outcome, 'failed');
    assert.match(stepResult(events, 'press').message, /matched 2 elements/);
  });

  test('a server that is down is blocked', { timeout: TIMEOUT_MS }, async () => {
    const closed = await startTestApp({ foreignUrl: foreign.url });
    const deadUrl = closed.url;
    await closed.close();
    const steps = [step('open', { kind: 'open_page', path: '/shop' }), step('t', { kind: 'check', check: { type: 'text_visible', text: 'x' } })];
    const { result, events } = await runWith(runText({ steps, environment: env(deadUrl, 'read_only'), outputDir }));
    assert.equal(result.outcome, 'blocked');
    assert.equal(stepResult(events, 'open').outcome, 'blocked');
  });
});
