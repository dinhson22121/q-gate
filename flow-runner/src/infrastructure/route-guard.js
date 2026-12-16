import { describeOrigin, isBrowserUrlAllowed } from '../domain/allowlist.js';
import { BlockedError } from '../domain/errors.js';

/** Third-party resources are refused and noted; only a page or redirect that leaves the allowlist blocks the step. */
export function createRouteGuard(allowedHosts) {
  const refused = new Set();
  const escapes = [];
  const allows = (href) => isBrowserUrlAllowed(href, allowedHosts);
  return {
    admit(href, { isPage = false } = {}) {
      if (allows(href)) {
        return true;
      }
      if (isPage) {
        escapes.push(describeOrigin(href));
      } else {
        refused.add(describeOrigin(href));
      }
      return false;
    },
    noteRedirect(href) {
      if (!allows(href)) {
        escapes.push(describeOrigin(href));
      }
    },
    assertContained() {
      if (escapes.length > 0) {
        throw new BlockedError(`the page was sent to ${escapes[0]}, which is not an allowed host`);
      }
    },
    refusedNote() {
      return refused.size === 0 ? '' : ` (refused resources from ${[...refused].join(', ')})`;
    },
  };
}
