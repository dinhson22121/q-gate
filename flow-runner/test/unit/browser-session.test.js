import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { stopAndClose } from '../../src/infrastructure/browser-session.js';

describe('browser-session stopAndClose time limits', () => {
  it('completes promptly when tracing, context, video, and browser close hang', async () => {
    const never = () => new Promise(() => {});
    const logs = [];
    const session = {
      browser: { close: never },
      context: { tracing: { stop: never }, close: never },
      page: { video: () => ({ saveAs: never }) },
      outputDir: '/tmp/nonexistent-out',
      rawVideoDir: '/tmp/nonexistent-raw',
      recordTrace: true,
      log: (msg) => logs.push(msg),
    };

    const start = Date.now();
    const result = await stopAndClose(session, { stepTimeoutMs: 25 });
    const elapsed = Date.now() - start;

    assert.deepEqual(result, { video: null, trace: null });
    assert.ok(elapsed < 1000, `stopAndClose took ${elapsed}ms, expected bounded teardown`);
    assert.ok(logs.some((line) => line.includes('stopTrace timed out')));
    assert.ok(logs.some((line) => line.includes('context.close timed out')));
    assert.ok(logs.some((line) => line.includes('saveVideo timed out')));
    assert.ok(logs.some((line) => line.includes('browser.close timed out')));
  });
});
