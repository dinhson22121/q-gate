import { FailedError } from '../../src/domain/errors.js';

export function fakeClock() {
  let now = 0;
  return {
    now: () => now,
    sleep: async (ms) => {
      now += ms;
    },
  };
}

export function fakeUi(failures = {}) {
  const calls = [];
  const act = (name, result) => {
    calls.push(name);
    if (failures[name]) {
      throw new FailedError(failures[name]);
    }
    return Promise.resolve(result);
  };
  return {
    calls,
    openPage: (href) => act('openPage', `opened ${href}`),
    fill: (target, value) => act('fill', `filled ${value}`),
    click: (target) => act('click', 'clicked'),
    textAbsent: (text) => act('textAbsent', `text ${text} absent`),
    textVisible: (text) => act('textVisible', `text ${text} visible`),
    screenshot: async (name) => {
      calls.push(`screenshot:${name}`);
      return name;
    },
  };
}

export function fakePorts({ respond, ui = fakeUi() } = {}) {
  const events = [];
  const logs = [];
  const writes = {};
  const requests = [];
  const clock = fakeClock();
  const ports = {
    log: (message) => logs.push(message),
    events: { emit: (event) => events.push(event) },
    clock,
    createEvidenceWriter: async () => ({
      writeJson: async (name, value) => {
        writes[name] = value;
      },
    }),
    openApi: async () => ({
      send: async (request) => {
        requests.push(request);
        return respond(request, requests.length);
      },
      close: async () => {},
    }),
    openBrowser: async () => ({
      ui,
      close: async () => ({ video: 'video.webm', trace: 'trace.zip' }),
    }),
  };
  return { ports, events, logs, writes, requests, clock, ui };
}

export function jsonResponse(status, body, headers = {}) {
  return { status, headers, text: JSON.stringify(body) };
}

export function stepEvents(events, id) {
  return events.filter((event) => event.id === id);
}
