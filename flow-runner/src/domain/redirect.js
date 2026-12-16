import { mapUrl } from './url.js';

const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);

export function nextRedirect(request, response, inContainer) {
  const location = response.headers.location;
  if (!REDIRECT_STATUSES.has(response.status) || !location) {
    return null;
  }
  const url = mapUrl(new URL(location, request.url), inContainer).href;
  if (!becomesGet(request.method, response.status)) {
    return { ...request, url };
  }
  return { method: 'GET', url, headers: withoutContentType(request.headers), body: null };
}

function becomesGet(method, status) {
  return status === 303 || ((status === 301 || status === 302) && method === 'POST');
}

function withoutContentType(headers) {
  return Object.fromEntries(
    Object.entries(headers).filter(([name]) => name.toLowerCase() !== 'content-type'),
  );
}
