import { chromium, request } from 'playwright';
import { openBrowserSession } from './infrastructure/browser-session.js';
import { openApiAdapter } from './infrastructure/api-adapter.js';
import { createEvidenceWriter } from './infrastructure/files.js';
import { createEventWriter } from './infrastructure/events.js';
import { proxyFromEnv } from './infrastructure/proxy.js';

const systemClock = {
  now: () => Date.now(),
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
};

export function createPorts({ stdout, stderr, browserType = chromium, apiRequest = request, env = process.env }) {
  const log = (message) => stderr.write(`${message}\n`);
  const proxy = proxyFromEnv(env);
  return {
    log,
    events: createEventWriter(stdout),
    clock: systemClock,
    createEvidenceWriter,
    openApi: (options) => openApiAdapter(apiRequest, options, proxy),
    openBrowser: (options) => openBrowserSession(browserType, options, proxy),
  };
}
