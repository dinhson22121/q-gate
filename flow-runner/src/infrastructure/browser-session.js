import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { createRouteGuard } from './route-guard.js';
import { createUiDriver } from './ui-driver.js';

const VIDEO_NAME = 'video.webm';
const TRACE_NAME = 'trace.zip';
const RAW_VIDEO_DIR = '.video-raw';
const CLOSE_STEP_TIMEOUT_MS = 15_000;

export async function openBrowserSession(chromium, { outputDir, allowedHosts, timeoutMs, recordTrace, log }) {
  const args = [resolverRules(allowedHosts), '--disable-dev-shm-usage'];
  if (process.env.FLOW_RUNNER_IN_CONTAINER === '1') {
    args.push('--no-sandbox');
  }
  const browser = await chromium.launch({ headless: true, args });
  try {
    return await startSession(browser, { outputDir, allowedHosts, timeoutMs, recordTrace, log });
  } catch (error) {
    await browser.close().catch(() => {});
    throw error;
  }
}

// Playwright routes do not see redirected requests, so Chromium itself must not resolve any other host.
function resolverRules(allowedHosts) {
  const exclusions = [...allowedHosts].map((host) => `EXCLUDE ${host}`);
  return `--host-resolver-rules=${['MAP * ~NOTFOUND', ...exclusions].join(', ')}`;
}

async function startSession(browser, { outputDir, allowedHosts, timeoutMs, recordTrace, log }) {
  const rawVideoDir = join(outputDir, RAW_VIDEO_DIR);
  const context = await browser.newContext({ serviceWorkers: 'block', recordVideo: { dir: rawVideoDir } });
  const guard = createRouteGuard(allowedHosts);
  await installGuards(context, guard);
  if (recordTrace) {
    await context.tracing.start({ screenshots: true, snapshots: true });
  } else {
    log('trace is not recorded: this flow types a test secret, and a trace keeps every request and field value');
  }
  const page = await context.newPage();
  const ui = createUiDriver(page, guard, { outputDir, timeoutMs });
  const session = { browser, context, page, outputDir, rawVideoDir, recordTrace, log };
  let closing = null;
  return {
    ui,
    close: () => (closing ??= stopAndClose(session)),
  };
}

async function installGuards(context, guard) {
  await context.route('**/*', (route) => {
    const request = route.request();
    const isPage = request.isNavigationRequest() && request.frame().parentFrame() === null;
    return guard.admit(request.url(), { isPage }) ? route.continue() : route.abort('blockedbyclient');
  });
  context.on('request', (request) => {
    if (request.redirectedFrom()) {
      guard.noteRedirect(request.url());
    }
  });
  await context.routeWebSocket(/.*/, (socket) =>
    guard.admit(socket.url()) ? socket.connectToServer() : socket.close(),
  );
}

export async function stopAndClose(session, { stepTimeoutMs = CLOSE_STEP_TIMEOUT_MS } = {}) {
  const { browser, context, page, outputDir, rawVideoDir, log } = session;
  const trace = await withTimeLimit(() => stopTrace(session), stepTimeoutMs, null, log, 'stopTrace');
  const video = page.video();
  await withTimeLimit(() => context.close().catch(() => {}), stepTimeoutMs, undefined, log, 'context.close');
  const videoName = video
    ? await withTimeLimit(() => saveVideo(video, outputDir, log), stepTimeoutMs, null, log, 'saveVideo')
    : null;
  await withTimeLimit(() => rm(rawVideoDir, { recursive: true, force: true }).catch(() => {}), stepTimeoutMs, undefined, log, 'rm');
  await withTimeLimit(() => browser.close().catch(() => {}), stepTimeoutMs, undefined, log, 'browser.close');
  return { video: videoName, trace };
}

async function withTimeLimit(work, limitMs, fallback, log, stepName) {
  let timer;
  const timeout = new Promise((resolve) => {
    timer = setTimeout(() => {
      log(`${stepName} timed out after ${limitMs}ms`);
      resolve(fallback);
    }, limitMs);
  });
  try {
    return await Promise.race([Promise.resolve().then(work), timeout]);
  } finally {
    clearTimeout(timer);
  }
}

async function stopTrace({ context, outputDir, recordTrace, log }) {
  if (!recordTrace) {
    return null;
  }
  try {
    await context.tracing.stop({ path: join(outputDir, TRACE_NAME) });
    return TRACE_NAME;
  } catch (error) {
    log(`trace was not saved: ${error.message.split('\n')[0]}`);
    return null;
  }
}

async function saveVideo(video, outputDir, log) {
  try {
    await video.saveAs(join(outputDir, VIDEO_NAME));
    return VIDEO_NAME;
  } catch (error) {
    log(`video was not saved: ${error.message.split('\n')[0]}`);
    return null;
  }
}
