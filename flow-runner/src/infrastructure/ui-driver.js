import { join } from 'node:path';
import { FailedError } from '../domain/errors.js';
import { truncate } from '../domain/messages.js';

export function createUiDriver(page, guard, { outputDir, timeoutMs, withoutTracing }) {
  const runWithoutTracing = withoutTracing || ((work) => work());
  return {
    async openPage(href) {
      try {
        await page.goto(href, { waitUntil: 'load', timeout: timeoutMs });
      } finally {
        guard.assertContained();
      }
      return `opened ${new URL(href).pathname}`;
    },
    async fill(target, value, options = {}) {
      await elementAction(describeTarget(target), guard, async () => {
        const locator = await uniqueLocator(page, target, timeoutMs);
        const doFill = () => locator.fill(value, { timeout: timeoutMs });
        if (options.sensitive) {
          await runWithoutTracing(doFill);
        } else {
          await doFill();
        }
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
    async screenshot(fileName) {
      await page.screenshot({ path: join(outputDir, fileName), timeout: timeoutMs });
      return fileName;
    },
  };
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
