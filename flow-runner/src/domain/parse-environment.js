import { fail, readFields, requireEnum } from './parse-common.js';
import { RISKS } from './risk.js';
import { mapUrl, normalizeHostname } from './url.js';

const HOST_PATTERN = /^(\[[0-9a-f:.]+\]|[a-z0-9-]+(\.[a-z0-9-]+)*)$/;
const HTTP_PROTOCOLS = ['http:', 'https:'];

export function parseEnvironment(value, inContainer) {
  const environment = readFields(value, 'environment', ['ui_url', 'api_url', 'allowed_hosts', 'allowed_risk']);
  return {
    uiBase: parseBaseUrl(environment.ui_url, 'environment.ui_url', inContainer),
    apiBase: parseBaseUrl(environment.api_url, 'environment.api_url', inContainer),
    allowedHosts: parseHosts(environment.allowed_hosts, inContainer),
    allowedRisk: requireEnum(environment.allowed_risk, RISKS, 'environment.allowed_risk'),
    inContainer,
  };
}

function parseBaseUrl(value, where, inContainer) {
  if (value === null) {
    return null;
  }
  const url = parseHttpUrl(value, where);
  if (url.search || url.hash || url.username || url.password) {
    fail(where, 'must not contain a query, fragment or credentials');
  }
  return mapUrl(url, inContainer);
}

function parseHttpUrl(value, where) {
  if (typeof value !== 'string') {
    fail(where, 'must be a string or null');
  }
  let url = null;
  try {
    url = new URL(value);
  } catch {
    fail(where, 'is not an absolute URL');
  }
  if (!HTTP_PROTOCOLS.includes(url.protocol)) {
    fail(where, 'must use http or https');
  }
  return url;
}

function parseHosts(value, inContainer) {
  if (!Array.isArray(value)) {
    fail('environment.allowed_hosts', 'must be a list of host names');
  }
  return new Set(value.map((host) => parseHost(host, inContainer)));
}

function parseHost(host, inContainer) {
  const name = typeof host === 'string' ? host.toLowerCase() : '';
  if (!HOST_PATTERN.test(name)) {
    fail('environment.allowed_hosts', `invalid host name "${String(host)}"`);
  }
  return normalizeHostname(name, inContainer);
}
