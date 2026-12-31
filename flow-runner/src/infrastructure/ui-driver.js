import { join } from 'node:path';
import { BlockedError, FailedError } from '../domain/errors.js';
import { truncate } from '../domain/messages.js';
import { assertFromApp } from './proxy.js';

export function createUiDriver(page, guard, { outputDir, timeoutMs }) {
  return {
    async openPage(href) {
      let response = null;
      try {
        response = await page.goto(href, { waitUntil: 'load', timeout: timeoutMs });
      } catch (error) {
        guard.assertContained();
        throw unreachable(error, href) ?? error;
      }
      guard.assertContained();
      if (response) {
        assertFromApp(response.headers(), await response.text().catch(() => ''));
      }
      return `opened ${new URL(href).pathname}`;
    },
    async fill(target, value, options = {}) {
      await elementAction(describeTarget(target), guard, async () => {
        const locator = await uniqueLocator(page, target, timeoutMs);
        if (options.masked && !(await locator.evaluate(isPasswordInput, undefined, { timeout: timeoutMs }))) {
          throw new BlockedError(`${describeTarget(target)} is not a password field, so the secret would show in the video`);
        }
        await locator.fill(value, { timeout: timeoutMs });
      });
      return `filled ${describeTarget(target)}`;
    },
    async click(target) {
      await elementAction(describeTarget(target), guard, async () => {
        const locator = await uniqueLocator(page, target, timeoutMs);
        await locator.click({ timeout: timeoutMs });
      });
      return `clicked ${describeTarget(target)}`;
    },
    async textVisible(text) {
      const description = `text "${truncate(text, 80)}"`;
      await elementAction(description, guard, () =>
        page.getByText(text).filter({ visible: true }).first().waitFor({ state: 'visible', timeout: timeoutMs }),
      );
      return `${description} is visible`;
    },
    async textAbsent(text) {
      const description = `text "${truncate(text, 80)}"`;
      const shown = page.getByText(text).filter({ visible: true }).first();
      try {
        await shown.waitFor({ state: 'hidden', timeout: timeoutMs });
        await page.waitForTimeout(ABSENCE_SETTLE_MS);
        if (await shown.isVisible()) {
          throw new FailedError(`${description} appeared on the page`);
        }
      } catch (error) {
        guard.assertContained();
        throw error?.name === 'TimeoutError' ? new FailedError(`${description} is still on the page`) : error;
      }
      guard.assertContained();
      return `${description} is not on the page`;
    },
    async screenshot(fileName) {
      await page.screenshot({ path: join(outputDir, fileName), timeout: timeoutMs });
      return fileName;
    },
  };
}

const ABSENCE_SETTLE_MS = 1000;
const UNREACHABLE = /net::(ERR_(?:TUNNEL_CONNECTION_FAILED|CONNECTION_\w+|NAME_NOT_RESOLVED|ADDRESS_UNREACHABLE|EMPTY_RESPONSE|TIMED_OUT))/;

function unreachable(error, href) {
  const code = UNREACHABLE.exec(error.message)?.[1];
  return code ? new BlockedError(`the app did not answer: cannot connect to ${new URL(href).host} (${code})`) : null;
}

function isPasswordInput(element) {
  return element.tagName.toLowerCase() === 'input' && element.type === 'password';
}

async function elementAction(description, guard, work) {
  try {
    await work();
  } catch (error) {
    guard.assertContained();
    if (error?.name === 'TimeoutError') {
      throw new FailedError(`${description}: no matching element became ready in time${guard.refusedNote()}`);
    }
    throw error;
  }
  guard.assertContained();
}

async function uniqueLocator(page, target, timeoutMs) {
  const locator = locatorFor(page, target);
  await locator.first().waitFor({ state: 'attached', timeout: timeoutMs });
  const count = await locator.count();
  if (count !== 1) {
    throw new FailedError(`${describeTarget(target)} matched ${count} elements, expected exactly 1`);
  }
  return locator;
}

function locatorFor(page, target) {
  if (target.kind === 'label') {
    return page.getByLabel(target.text, { exact: true });
  }
  return page.getByRole(target.role, { name: target.name, exact: true });
}

function describeTarget(target) {
  return target.kind === 'label' ? `field "${target.text}"` : `${target.role} "${target.name}"`;
}
