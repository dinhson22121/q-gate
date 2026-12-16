import { parseJsonText } from './json.js';
import { maskHeaders, maskJson } from './mask.js';

const MAX_BODY_BYTES = 64 * 1024;

export function stepFileBase(index, id) {
  return `${String(index + 1).padStart(2, '0')}-${id}`;
}

export function exchangeEvidence(request, exchange) {
  const base = { request: requestEvidence(request) };
  if (exchange.error !== undefined) {
    return { ...base, error: exchange.error };
  }
  return {
    ...base,
    response: {
      status: exchange.status,
      url: exchange.url,
      headers: maskHeaders(exchange.headers),
      body: responseBody(exchange.text),
    },
  };
}

function requestEvidence(request) {
  return {
    method: request.method,
    url: request.url,
    headers: maskHeaders(request.headers),
    body: request.body === null ? null : evidenceJson(request.body),
  };
}

function responseBody(text) {
  const parsed = parseJsonText(text);
  return parsed.ok ? evidenceJson(parsed.value) : truncateText(text);
}

function evidenceJson(value) {
  const masked = maskJson(value);
  const text = JSON.stringify(masked);
  return Buffer.byteLength(text, 'utf8') <= MAX_BODY_BYTES ? masked : truncateText(text);
}

function truncateText(text) {
  const bytes = Buffer.from(text, 'utf8');
  if (bytes.length <= MAX_BODY_BYTES) {
    return text;
  }
  return `${bytes.subarray(0, MAX_BODY_BYTES).toString('utf8')}\n[truncated at 64 KB]`;
}
