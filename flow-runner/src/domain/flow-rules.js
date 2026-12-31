import { fail } from './parse-common.js';

const PAGE_KINDS = ['open_page', 'fill', 'click'];
const PAGE_CHECKS = ['text_visible', 'text_absent'];

export function isUiStep(step) {
  const { action } = step;
  if (PAGE_KINDS.includes(action.kind)) {
    return true;
  }
  return action.kind === 'check' && PAGE_CHECKS.includes(action.check.type);
}

export function checkFlowRules(steps) {
  const seen = new Set();
  steps.forEach((step, index) => {
    const where = `steps[${index}]`;
    if (seen.has(step.id)) {
      fail(where, `duplicate id "${step.id}"`);
    }
    seen.add(step.id);
    checkReferences(step.action, where, steps.slice(0, index));
  });
  checkEnds(steps);
}

function checkReferences(action, where, earlier) {
  for (const id of referencedSteps(action)) {
    const target = earlier.find((step) => step.id === id);
    if (!target) {
      fail(where, `refers to "${id}", which is not an earlier step`);
    }
    if (target.action.kind !== 'api_call') {
      fail(where, `"${id}" must be an api_call step`);
    }
  }
  const expected = expectedOf(action);
  if (expected?.kind === 'remembered' && !earlier.some((step) => isRememberOf(step, expected.name))) {
    fail(where, `no earlier remember step named "${expected.name}"`);
  }
}

function isRememberOf(step, name) {
  return step.action.kind === 'remember' && step.action.name === name;
}

function referencedSteps(action) {
  if (action.kind === 'remember') {
    return [action.step];
  }
  if (action.kind === 'check' && !PAGE_CHECKS.includes(action.check.type)) {
    return [action.check.step];
  }
  return [];
}

function expectedOf(action) {
  if (action.kind === 'wait_until') {
    return action.expected;
  }
  if (action.kind === 'check' && action.check.type === 'value_is') {
    return action.check.expected;
  }
  return null;
}

function checkEnds(steps) {
  const last = steps[steps.length - 1].action;
  if (last.kind !== 'wait_until' && last.kind !== 'check') {
    fail('steps', 'the last step must be a check or wait_until');
  }
  const firstUi = steps.findIndex(isUiStep);
  if (firstUi !== -1 && steps[firstUi].action.kind !== 'open_page') {
    fail(`steps[${firstUi}]`, 'the first page step must be open_page');
  }
}
