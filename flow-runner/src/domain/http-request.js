export function hasHeader(headers, lowerCaseName) {
  return Object.keys(headers).some((name) => name.toLowerCase() === lowerCaseName);
}

export function buildRequest(spec, url) {
  const headers = { ...spec.headers };
  if (spec.body !== null && !hasHeader(headers, 'content-type')) {
    headers['content-type'] = 'application/json';
  }
  return { method: spec.method, url, headers, body: spec.body };
}
