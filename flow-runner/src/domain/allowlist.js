import { BlockedError } from './errors.js';

const HTTP_SCHEMES = new Set(['http:', 'https:']);
const SOCKET_SCHEMES = new Set(['ws:', 'wss:']);
const LOCAL_SCHEMES = new Set(['data:', 'blob:', 'about:']);

function parseOrNull(href) {
  try {
    return new URL(href);
  } catch {
    return null;
  }
}

export function describeOrigin(href) {
  const url = parseOrNull(href);
  return url ? `${url.protocol}//${url.host}` : 'an unparseable URL';
}

export function assertRequestAllowed(href, allowedHosts) {
  const url = parseOrNull(href);
  if (!url || !HTTP_SCHEMES.has(url.protocol) || !allowedHosts.has(url.hostname)) {
    throw new BlockedError(`${describeOrigin(href)} is not an allowed host`);
  }
}

export function isBrowserUrlAllowed(href, allowedHosts) {
  const url = parseOrNull(href);
  if (!url) {
    return false;
  }
  if (LOCAL_SCHEMES.has(url.protocol)) {
    return true;
  }
  if (HTTP_SCHEMES.has(url.protocol) || SOCKET_SCHEMES.has(url.protocol)) {
    return allowedHosts.has(url.hostname);
  }
  return false;
}
