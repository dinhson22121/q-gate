import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { createRouteGuard } from './route-guard.js';
import { createUiDriver } from './ui-driver.js';

const VIDEO_NAME = 'video.webm';
const TRACE_NAME = 'trace.zip';
const RAW_VIDEO_DIR = '.video-raw';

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

async function stopAndClose(session) {
  const { browser, context, page, outputDir, rawVideoDir, log } = session;
  const trace = await stopTrace(session);
  const video = page.video();
  await context.close().catch(() => {});
  const videoName = video ? await saveVideo(video, outputDir, log) : null;
  await rm(rawVideoDir, { recursive: true, force: true }).catch(() => {});
  await browser.close().catch(() => {});
  return { video: videoName, trace };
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
