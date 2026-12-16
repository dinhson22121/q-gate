const MASK = '***';
const SENSITIVE_HEADERS = new Set([
  'authorization',
  'cookie',
  'set-cookie',
  'proxy-authorization',
  'x-api-key',
]);
const SENSITIVE_KEY = /password|token|secret|authorization/i;

export function maskHeaders(headers) {
  return Object.fromEntries(
    Object.entries(headers).map(([name, value]) => [
      name,
      SENSITIVE_HEADERS.has(name.toLowerCase()) ? MASK : value,
    ]),
  );
}

export function maskJson(value) {
  if (Array.isArray(value)) {
    return value.map(maskJson);
  }
  if (value === null || typeof value !== 'object') {
    return value;
  }
  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [
      key,
      SENSITIVE_KEY.test(key) ? MASK : maskJson(item),
    ]),
  );
}
