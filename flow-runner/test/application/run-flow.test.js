import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { runFlowFromText } from '../../src/application/run-flow.js';
import { apiCall, checkStatus, environment, runText, step } from '../support/builders.js';
import { fakePorts, fakeUi, jsonResponse, stepEvents } from '../support/fakes.js';

const run = (ports, text, signal = new AbortController().signal) =>
  runFlowFromText(text, { ports, signal, inContainer: false });

const finished = (events) => events.find((event) => event.event === 'flow_finished');

describe('runFlowFromText static checks', () => {
  test('blocks a flow with a click before step 1 when allowed_risk is read_only', async () => {
    const { ports, events } = fakePorts({ respond: () => jsonResponse(200, {}) });
    const text = runText({
      steps: [
        step('open', { kind: 'open_page', path: '/shop' }),
        step('place', { kind: 'click', target: { role: { role: 'button', name: 'Place order' } } }, 'read_only'),
        step('done', { kind: 'check', check: { type: 'text_visible', text: 'Done' } }),
      ],
      environment: environment({ ui_url: 'http://127.0.0.1:1', allowed_risk: 'read_only' }),
    });
    const result = await run(ports, text);
    assert.equal(result.outcome, 'blocked');
    assert.equal(stepEvents(events, 'open').length, 0);
    assert.deepEqual(finished(events).not_run, ['open', 'place', 'done']);
  });

  test('blocks when a page step has no ui_url', async () => {
    const { ports, events } = fakePorts({ respond: () => jsonResponse(200, {}) });
    const text = runText({ steps: [step('open', { kind: 'open_page', path: '/x' }), step('t', { kind: 'check', check: { type: 'text_visible', text: 'x' } })] });
    assert.equal((await run(ports, text)).outcome, 'blocked');
    assert.equal(events.length, 1);
  });

  test('blocks invalid input with no not_run list', async () => {
    const { ports, events } = fakePorts({ respond: () => jsonResponse(200, {}) });
    const result = await run(ports, '{"flow": 1}');
    assert.equal(result.outcome, 'blocked');
    assert.deepEqual(finished(events).not_run, []);
  });

  test('blocks everything when the run was already aborted', async () => {
    const { ports, events } = fakePorts({ respond: () => jsonResponse(200, { stock: 1 }) });
    const controller = new AbortController();
    controller.abort();
    const text = runText({ steps: [step('a', apiCall('/x')), checkStatus('a', 200)] });
    const result = await run(ports, text, controller.signal);
    assert.equal(result.outcome, 'blocked');
    assert.deepEqual(result.notRun, ['a', 'status-check']);
    assert.equal(stepEvents(events, 'a').length, 0);
  });
});

describe('step order and outcomes', () => {
  test('stops at the first failed step and lists the rest as not run', async () => {
    const { ports, events, writes } = fakePorts({
      respond: () => jsonResponse(200, { stock: 10 }),
    });
    const text = runText({
      steps: [
        step('stock', apiCall('/stock')),
        step('before', { kind: 'remember', name: 'before', step: 'stock', pointer: '/stock' }),
        step('is-99', { kind: 'check', check: { type: 'value_is', step: 'stock', pointer: '/stock', expected: { literal: { value: 99 } } } }),
        checkStatus('stock', 200),
      ],
    });
    const result = await run(ports, text);
    assert.equal(result.outcome, 'failed');
    assert.deepEqual(result.notRun, ['status-check']);
    assert.equal(stepEvents(events, 'is-99').at(-1).outcome, 'failed');
    assert.match(stepEvents(events, 'is-99').at(-1).message, /expected 99, actual 10/);
    assert.deepEqual(writes['01-stock.json'].response.body, { stock: 10 });
  });

  test('passes a wait_until that matches the remembered value', async () => {
    const { ports, events } = fakePorts({ respond: () => jsonResponse(200, { stock: 10 }) });
    const text = runText({
      steps: [
        step('stock', apiCall('/stock')),
        step('before', { kind: 'remember', name: 'before', step: 'stock', pointer: '/stock' }),
        step('after', { kind: 'wait_until', request: { method: 'GET', path: '/stock' }, pointer: '/stock', expected: { remembered: { name: 'before', plus: 0 } }, timeout_secs: 3 }),
      ],
    });
    const result = await run(ports, text);
    assert.equal(result.outcome, 'passed');
    assert.deepEqual(finished(events).not_run, []);
    assert.equal(stepEvents(events, 'after').at(-1).outcome, 'passed');
  });

  test('redirects to a host outside allowed_hosts are blocked and never sent', async () => {
    const { ports, events, requests } = fakePorts({
      respond: (request) =>
        request.url.includes('/redirect')
          ? { status: 302, headers: { location: 'http://localhost:9/hit' }, text: '' }
          : jsonResponse(200, {}),
    });
    const text = runText({ steps: [step('go', apiCall('/redirect')), checkStatus('go', 302)] });
    const result = await run(ports, text);
    assert.equal(result.outcome, 'blocked');
    assert.equal(requests.length, 1);
    assert.match(stepEvents(events, 'go').at(-1).message, /is not an allowed host/);
  });

  test('more than five redirects are blocked', async () => {
    const { ports, events } = fakePorts({
      respond: () => ({ status: 302, headers: { location: '/again' }, text: '' }),
    });
    const text = runText({ steps: [step('loop', apiCall('/start')), checkStatus('loop', 302)] });
    assert.equal((await run(ports, text)).outcome, 'blocked');
    assert.match(stepEvents(events, 'loop').at(-1).message, /more than 5 redirects/);
  });
});

describe('wait_until', () => {
  const waitFlow = (expected) =>
    runText({
      steps: [
        step('stock', apiCall('/stock')),
        step('before', { kind: 'remember', name: 'before', step: 'stock', pointer: '/stock' }),
        step('after', { kind: 'wait_until', request: { method: 'GET', path: '/stock' }, pointer: '/stock', expected, timeout_secs: 5 }),
      ],
    });

  test('polls once a second with the fake clock until the value matches', async () => {
    const values = [10, 10, 10, 8];
    const { ports, events, clock } = fakePorts({
      respond: (request, count) => jsonResponse(200, { stock: values[Math.min(count - 1, values.length - 1)] }),
    });
    const result = await run(ports, waitFlow({ remembered: { name: 'before', plus: -2 } }));
    assert.equal(result.outcome, 'passed');
    assert.match(stepEvents(events, 'after').at(-1).message, /after 3 attempt/);
    assert.equal(clock.now(), 2000);
  });

  test('a value that never matches within the timeout is failed', async () => {
    const { ports, events } = fakePorts({ respond: () => jsonResponse(200, { stock: 10 }) });
    const result = await run(ports, waitFlow({ remembered: { name: 'before', plus: -2 } }));
    assert.equal(result.outcome, 'failed');
    assert.equal(stepEvents(events, 'after').at(-1).outcome, 'failed');
    assert.match(stepEvents(events, 'after').at(-1).message, /expected 8, actual 10/);
  });

  test('requests that never get a response are blocked', async () => {
    const { ports, events } = fakePorts({
      respond: () => {
        throw new Error('connect ECONNREFUSED 127.0.0.1:1');
      },
    });
    const text = runText({
      steps: [
        step('after', { kind: 'wait_until', request: { method: 'GET', path: '/stock' }, pointer: '/stock', expected: { literal: { value: 8 } }, timeout_secs: 5 }),
      ],
    });
    const result = await run(ports, text);
    assert.equal(result.outcome, 'blocked');
    assert.equal(stepEvents(events, 'after').at(-1).outcome, 'blocked');
    assert.match(stepEvents(events, 'after').at(-1).message, /no response/);
  });

  test('a remembered plus on a non-number is failed before polling', async () => {
    const { ports, events, requests } = fakePorts({ respond: () => jsonResponse(200, { stock: 'ten' }) });
    const result = await run(ports, waitFlow({ remembered: { name: 'before', plus: -2 } }));
    assert.equal(result.outcome, 'failed');
    assert.equal(requests.length, 1);
    assert.match(stepEvents(events, 'after').at(-1).message, /not a finite number/);
  });
});

describe('page steps with a fake browser', () => {
  test('a failing fill keeps the screenshot and stops the flow', async () => {
    const ui = fakeUi({ fill: 'label "Quantity" matched 2 elements, expected exactly 1' });
    const { ports, events, logs } = fakePorts({ respond: () => jsonResponse(200, {}), ui });
    const text = runText({
      steps: [
        step('open', { kind: 'open_page', path: '/shop' }),
        step('qty', { kind: 'fill', target: { label: { text: 'Quantity' } }, value: '2' }),
        step('done', { kind: 'check', check: { type: 'text_visible', text: 'Done' } }),
      ],
      environment: environment({ ui_url: 'http://127.0.0.1:1' }),
    });
    const result = await run(ports, text);
    assert.equal(result.outcome, 'failed');
    assert.deepEqual(result.notRun, ['done']);
    assert.deepEqual(stepEvents(events, 'qty').at(-1).evidence, ['02-qty.png']);
    assert.deepEqual(result.video, 'video.webm');
    assert.equal(logs.length, 0);
  });
});
