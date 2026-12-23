import { FailedError } from './errors.js';
import { truncate } from './messages.js';
import { mapUrl } from './url.js';

const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const CROSS_ORIGIN_DROP_HEADERS = new Set([
  'authorization',
  'cookie',
  'proxy-authorization',
  'x-api-key',
]);

export function nextRedirect(request, response, inContainer, options = {}) {
  const location = response.headers.location;
  if (!REDIRECT_STATUSES.has(response.status) || !location) {
    return null;
  }
  const prevOrigin = new URL(request.url).origin;
  if (!URL.canParse(location, request.url)) {
    throw new FailedError(`the server redirected to an invalid address "${truncate(location, 80)}"`);
  }
  const nextUrl = mapUrl(new URL(location, request.url), inContainer);
  const crossOrigin = nextUrl.origin !== prevOrigin;
  const headers = crossOrigin
    ? withoutSensitiveHeaders(request.headers, options.secretHeaders)
    : { ...request.headers };
  const dropBodyForSecret = crossOrigin && bodyContainsSecret(request.body, options.secretValues);
  if (!becomesGet(request.method, response.status) && !dropBodyForSecret) {
    return { ...request, url: nextUrl.href, headers };
  }
  return { method: 'GET', url: nextUrl.href, headers: withoutContentType(headers), body: null };
}

function becomesGet(method, status) {
  return status === 303 || ((status === 301 || status === 302) && method === 'POST');
}

function withoutSensitiveHeaders(headers, secretHeaders) {
  const drop = new Set(CROSS_ORIGIN_DROP_HEADERS);
  for (const name of secretHeaders || []) {
    drop.add(String(name).toLowerCase());
  }
  return Object.fromEntries(
    Object.entries(headers || {}).filter(([name]) => !drop.has(name.toLowerCase())),
  );
}

function bodyContainsSecret(body, values) {
  if (body === null || body === undefined || !values?.length) {
    return false;
  }
  const text = typeof body === 'string' ? body : JSON.stringify(body);
  return values.some((secret) => secret && text.includes(secret));
}

function withoutContentType(headers) {
  return Object.fromEntries(
    Object.entries(headers || {}).filter(([name]) => name.toLowerCase() !== 'content-type'),
  );
}
