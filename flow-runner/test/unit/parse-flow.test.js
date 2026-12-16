import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { InvalidInputError } from '../../src/domain/errors.js';
import { parseFlow } from '../../src/domain/parse-flow.js';
import { apiCall, checkStatus, step } from '../support/builders.js';

const shopFlow = () => [
  step('open-shop', { kind: 'open_page', path: '/shop' }),
  step('fill-qty', { kind: 'fill', target: { label: { text: 'Quantity' } }, value: '2' }),
  step('place', { kind: 'click', target: { role: { role: 'button', name: 'Place order' } } }, 'writes'),
  step('stock', { kind: 'wait_until', request: { method: 'GET', path: '/api/stock' }, pointer: '/stock', expected: { literal: { value: 8 } }, timeout_secs: 5 }),
];

const invalidCases = {
  'unknown action kind': [step('a', { kind: 'eval', code: '1' }), checkStatus('a', 200)],
  'unknown key in step': [{ ...step('a', apiCall('/x')), extra: true }, checkStatus('a', 200)],
  'unknown key in request': [step('a', { kind: 'api_call', request: { method: 'GET', path: '/x', url: 'y' } }), checkStatus('a', 200)],
  'protocol-relative path': [step('a', apiCall('//evil.test/x')), checkStatus('a', 200)],
  'backslash in path': [step('a', apiCall('/a\\b')), checkStatus('a', 200)],
  'whitespace in path': [step('a', apiCall('/a b')), checkStatus('a', 200)],
  'dot-dot in path': [step('a', apiCall('/a/../b')), checkStatus('a', 200)],
  'absolute url as path': [step('a', apiCall('http://h/x')), checkStatus('a', 200)],
  'bad step id': [step('Stock', apiCall('/x')), checkStatus('Stock', 200)],
  'remember of later step': [
    step('a', { kind: 'remember', name: 'v', step: 'b', pointer: '/x' }),
    step('b', apiCall('/x')),
    checkStatus('b', 200),
  ],
  'status check of a non api step': [
    step('p', { kind: 'open_page', path: '/x' }),
    step('c', { kind: 'check', check: { type: 'status_is', step: 'p', status: 200 } }),
  ],
  'last step is a click': [step('p', { kind: 'open_page', path: '/x' }), step('c', { kind: 'click', target: { label: { text: 'A' } } }, 'writes')],
  'first page step is not open_page': [
    step('f', { kind: 'fill', target: { label: { text: 'A' } }, value: 'x' }),
    step('c', { kind: 'check', check: { type: 'text_visible', text: 'x' } }),
  ],
  'duplicate step ids': [step('a', apiCall('/x')), step('a', apiCall('/y')), checkStatus('a', 200)],
  'undefined remembered name': [
    step('a', apiCall('/x')),
    step('w', { kind: 'wait_until', request: { method: 'GET', path: '/x' }, pointer: '/v', expected: { remembered: { name: 'nope' } }, timeout_secs: 1 }),
  ],
  'scheme inside a path': [step('a', apiCall('/go?to=http://h')), checkStatus('a', 200)],
  'authorization header': [step('a', apiCall('/x', 'GET', { headers: { Authorization: 'x' } })), checkStatus('a', 200)],
  'cookie header': [step('a', apiCall('/x', 'GET', { headers: { cookie: 'x' } })), checkStatus('a', 200)],
  'wait_until with a writing request': [
    step('w', { kind: 'wait_until', request: { method: 'POST', path: '/x' }, pointer: '/v', expected: { literal: { value: 1 } }, timeout_secs: 1 }),
  ],
  'wait_until longer than 120 seconds': [
    step('w', { kind: 'wait_until', request: { method: 'GET', path: '/x' }, pointer: '/v', expected: { literal: { value: 1 } }, timeout_secs: 121 }),
  ],
  'more than 99 steps': Array.from({ length: 100 }, (_, index) => step(`s${index}`, apiCall('/x'))),
  'zero steps': [],
};

describe('parseFlow accepts a valid flow', () => {
  test('parses page, fill, click and wait steps and defaults risk to read_only', () => {
    const flow = parseFlow({ title: 'Shop', steps: shopFlow() });
    assert.equal(flow.steps.length, 4);
    assert.equal(flow.steps[0].risk, 'read_only');
    assert.equal(flow.steps[2].risk, 'writes');
  });

  test('accepts upper-case letters in a remembered name', () => {
    const steps = [
      step('a', apiCall('/x')),
      step('r', { kind: 'remember', name: 'stockBefore', step: 'a', pointer: '/v' }),
      step('c', { kind: 'check', check: { type: 'value_is', step: 'a', pointer: '/v', expected: { remembered: { name: 'stockBefore' } } } }),
    ];
    assert.equal(parseFlow({ title: 'Names', steps }).steps[1].action.name, 'stockBefore');
  });

  test('keeps pointers as text', () => {
    assert.equal(parseFlow({ title: 'Shop', steps: shopFlow() }).steps[3].action.pointer, '/stock');
  });

  test('defaults request headers to {} and body to null', () => {
    const flow = parseFlow({ title: 'Read', steps: [step('a', apiCall('/x')), checkStatus('a', 200)] });
    assert.deepEqual(flow.steps[0].action.request.headers, {});
    assert.equal(flow.steps[0].action.request.body, null);
  });
});

describe('parseFlow rejects invalid input', () => {
  for (const [name, steps] of Object.entries(invalidCases)) {
    test(name, () => {
      assert.throws(() => parseFlow({ title: 'Bad', steps }), InvalidInputError);
    });
  }
});
