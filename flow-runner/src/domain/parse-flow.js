import {
  fail,
  readFields,
  requireEnum,
  requireId,
  requireInteger,
  requireObject,
  requirePath,
  requireText,
  requireVariable,
} from './parse-common.js';
import { parseExpected, parseTarget } from './parse-tagged.js';
import { requirePointer } from './pointer.js';
import { checkFlowRules } from './flow-rules.js';
import { RISKS } from './risk.js';

const METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE'];
const HEADER_NAME = /^[A-Za-z0-9!#$%&'*+.^_`|~-]{1,100}$/;
const FORBIDDEN_HEADERS = ['authorization', 'cookie', 'host', 'proxy-authorization'];
const HEADER_VALUE_FORBIDDEN = /[\r\n]/;
const MAX_STEPS = 99;
const MAX_TITLE = 200;
const MAX_TEXT = 5000;
const MAX_HEADER_VALUE = 2000;
const MAX_WAIT_SECS = 120;

const ACTION_FIELDS = {
  api_call: ['kind', 'request'],
  open_page: ['kind', 'path'],
  fill: ['kind', 'target', 'value'],
  click: ['kind', 'target'],
  remember: ['kind', 'name', 'step', 'pointer'],
  check: ['kind', 'check'],
  wait_until: ['kind', 'request', 'pointer', 'expected', 'timeout_secs'],
};

const ACTION_BODY = {
  api_call: (a, w) => ({ request: parseRequest(a.request, `${w}.request`) }),
  open_page: (a, w) => ({ path: requirePath(a.path, `${w}.path`) }),
  fill: (a, w) => ({
    target: parseTarget(a.target, `${w}.target`),
    value: requireText(a.value, `${w}.value`, { min: 0, max: MAX_TEXT }),
  }),
  click: (a, w) => ({ target: parseTarget(a.target, `${w}.target`) }),
  remember: (a, w) => ({
    name: requireVariable(a.name, `${w}.name`),
    step: requireId(a.step, `${w}.step`),
    pointer: requirePointer(a.pointer, `${w}.pointer`),
  }),
  check: (a, w) => ({ check: parseCheck(a.check, `${w}.check`) }),
  wait_until: (a, w) => ({
    request: parsePolledRequest(a.request, `${w}.request`),
    pointer: requirePointer(a.pointer, `${w}.pointer`),
    expected: parseExpected(a.expected, `${w}.expected`),
    timeout_secs: requireInteger(a.timeout_secs, `${w}.timeout_secs`, 1, MAX_WAIT_SECS),
  }),
};

const CHECK_FIELDS = {
  text_visible: ['type', 'text'],
  text_absent: ['type', 'text'],
  status_is: ['type', 'step', 'status'],
  value_is: ['type', 'step', 'pointer', 'expected'],
};

const parsePageText = (c, w) => ({ text: requireText(c.text, `${w}.text`, { max: MAX_TEXT }) });

const CHECK_BODY = {
  text_visible: parsePageText,
  text_absent: parsePageText,
  status_is: (c, w) => ({
    step: requireId(c.step, `${w}.step`),
    status: requireInteger(c.status, `${w}.status`, 100, 599),
  }),
  value_is: (c, w) => ({
    step: requireId(c.step, `${w}.step`),
    pointer: requirePointer(c.pointer, `${w}.pointer`),
    expected: parseExpected(c.expected, `${w}.expected`),
  }),
};

export function parseFlow(value) {
  const flow = readFields(value, 'flow', ['title', 'steps']);
  if (!Array.isArray(flow.steps) || flow.steps.length === 0 || flow.steps.length > MAX_STEPS) {
    fail('flow.steps', `must be a list of 1 to ${MAX_STEPS} steps`);
  }
  const steps = flow.steps.map((step, index) => parseStep(step, `steps[${index}]`));
  checkFlowRules(steps);
  return { title: requireText(flow.title, 'flow.title', { max: MAX_TITLE }), steps };
}

function parseStep(value, where) {
  const step = readFields(value, where, ['id', 'title', 'action'], ['risk']);
  return {
    id: requireId(step.id, `${where}.id`),
    title: requireText(step.title, `${where}.title`, { max: MAX_TITLE }),
    risk: requireEnum(step.risk ?? 'read_only', RISKS, `${where}.risk`),
    action: parseAction(step.action, `${where}.action`),
  };
}

function parseAction(value, where) {
  requireObject(value, where);
  const kind = requireEnum(value.kind, Object.keys(ACTION_FIELDS), `${where}.kind`);
  readFields(value, where, ACTION_FIELDS[kind]);
  return { kind, ...ACTION_BODY[kind](value, where) };
}

function parseCheck(value, where) {
  requireObject(value, where);
  const type = requireEnum(value.type, Object.keys(CHECK_FIELDS), `${where}.type`);
  readFields(value, where, CHECK_FIELDS[type]);
  return { type, ...CHECK_BODY[type](value, where) };
}

function parseRequest(value, where) {
  const request = readFields(value, where, ['method', 'path'], ['headers', 'body']);
  return {
    method: requireEnum(request.method, METHODS, `${where}.method`),
    path: requirePath(request.path, `${where}.path`),
    headers: parseHeaders(request.headers ?? {}, `${where}.headers`),
    body: request.body ?? null,
  };
}

function parsePolledRequest(value, where) {
  const request = parseRequest(value, where);
  if (request.method !== 'GET') {
    fail(`${where}.method`, 'must be GET, because the request is repeated');
  }
  return request;
}

function parseHeaders(value, where) {
  requireObject(value, where);
  for (const [name, headerValue] of Object.entries(value)) {
    if (!HEADER_NAME.test(name)) {
      fail(where, `invalid header name "${name}"`);
    }
    if (FORBIDDEN_HEADERS.includes(name.toLowerCase())) {
      fail(where, `header "${name}" may not be set by a flow`);
    }
    requireText(headerValue, `${where}.${name}`, { min: 0, max: MAX_HEADER_VALUE });
    if (HEADER_VALUE_FORBIDDEN.test(headerValue)) {
      fail(where, `header "${name}" contains a line break`);
    }
  }
  return { ...value };
}
