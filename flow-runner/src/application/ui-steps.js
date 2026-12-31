import { assertRequestAllowed } from '../domain/allowlist.js';
import { BlockedError } from '../domain/errors.js';
import { containsPasswordPlaceholder, resolveSecretString } from '../domain/secrets.js';
import { joinUrl } from '../domain/url.js';

export function runUiAction(action, ctx) {
  if (!ctx.ui) {
    throw new BlockedError('no browser is open');
  }
  switch (action.kind) {
    case 'open_page':
      return openPage(action, ctx);
    case 'fill': {
      const masked = containsPasswordPlaceholder(action.value);
      return ctx.ui.fill(action.target, resolveSecretString(action.value, ctx.secrets), { masked });
    }
    case 'click':
      return ctx.ui.click(action.target);
    case 'check':
      return action.check.type === 'text_absent'
        ? ctx.ui.textAbsent(action.check.text)
        : ctx.ui.textVisible(action.check.text);
    default:
      throw new BlockedError(`unsupported page action "${action.kind}"`);
  }
}

async function openPage(action, ctx) {
  const href = joinUrl(ctx.env.uiBase, action.path).href;
  assertRequestAllowed(href, ctx.env.allowedHosts);
  return ctx.ui.openPage(href);
}
