const LOCAL_NAMES = new Set(['localhost', '127.0.0.1', '[::1]']);
const CONTAINER_HOST = 'host.docker.internal';

export function normalizeHostname(hostname, inContainer) {
  const lower = hostname.toLowerCase();
  return inContainer && LOCAL_NAMES.has(lower) ? CONTAINER_HOST : lower;
}

export function mapUrl(url, inContainer) {
  const mapped = new URL(url.href);
  mapped.hostname = normalizeHostname(url.hostname, inContainer);
  return mapped;
}

export function joinUrl(base, path) {
  const queryStart = path.indexOf('?');
  const pathname = queryStart === -1 ? path : path.slice(0, queryStart);
  const url = new URL(base.href);
  url.pathname = `${base.pathname.replace(/\/+$/, '')}${pathname}`;
  url.search = queryStart === -1 ? '' : path.slice(queryStart);
  return url;
}
