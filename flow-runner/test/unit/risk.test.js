import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { effectiveRisk, findRiskViolation } from '../../src/domain/risk.js';
import { apiCall, step } from '../support/builders.js';
import { parseFlow } from '../../src/domain/parse-flow.js';

const click = (risk) => step('c', { kind: 'click', target: { label: { text: 'A' } } }, risk);

describe('effectiveRisk', () => {
  const cases = [
    ['GET keeps read_only', step('s', apiCall('/x', 'GET'), 'read_only'), 'read_only'],
    ['POST raises to writes', step('s', apiCall('/x', 'POST'), 'read_only'), 'writes'],
    ['PATCH raises to writes', step('s', apiCall('/x', 'PATCH'), 'read_only'), 'writes'],
    ['DELETE raises to dangerous', step('s', apiCall('/x', 'DELETE'), 'writes'), 'dangerous'],
    ['declared dangerous is kept on GET', step('s', apiCall('/x', 'GET'), 'dangerous'), 'dangerous'],
    ['click with declared read_only is writes', click('read_only'), 'writes'],
    ['click declared dangerous stays dangerous', click('dangerous'), 'dangerous'],
    ['fill stays read_only', step('f', { kind: 'fill', target: { label: { text: 'A' } }, value: 'x' }), 'read_only'],
  ];
  for (const [name, input, expected] of cases) {
    test(name, () => assert.equal(effectiveRisk(input), expected));
  }
});

describe('findRiskViolation', () => {
  test('a click blocks a read_only allowance even when declared read_only', () => {
    const flow = parseFlow({
      title: 'Shop',
      steps: [
        step('open', { kind: 'open_page', path: '/shop' }),
        click('read_only'),
        step('check', { kind: 'check', check: { type: 'text_visible', text: 'Done' } }),
      ],
    });
    assert.equal(findRiskViolation(flow.steps, 'read_only').id, 'c');
  });

  test('returns null when every step is within the allowance', () => {
    const flow = parseFlow({
      title: 'Read',
      steps: [step('a', apiCall('/x')), { id: 'k', title: 'k', risk: 'read_only', action: { kind: 'check', check: { type: 'status_is', step: 'a', status: 200 } } }],
    });
    assert.equal(findRiskViolation(flow.steps, 'read_only'), null);
  });
});
