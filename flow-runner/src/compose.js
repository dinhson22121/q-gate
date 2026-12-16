import { chromium, request } from 'playwright';
import { openBrowserSession } from './infrastructure/browser-session.js';
import { openApiAdapter } from './infrastructure/api-adapter.js';
import { createEvidenceWriter } from './infrastructure/files.js';
import { createEventWriter } from './infrastructure/events.js';

const systemClock = {
  now: () => Date.now(),
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
};

export function createPorts({ stdout, stderr, browserType = chromium, apiRequest = request }) {
  const log = (message) => stderr.write(`${message}\n`);
  return {
    log,
    events: createEventWriter(stdout),
    clock: systemClock,
    createEvidenceWriter,
    openApi: (options) => openApiAdapter(apiRequest, options),
    openBrowser: (options) => openBrowserSession(browserType, options),
  };
}
