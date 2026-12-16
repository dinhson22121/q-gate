import { maskJson } from './mask.js';

const MESSAGE_LIMIT = 200;

export function truncate(text, limit = MESSAGE_LIMIT) {
  return text.length > limit ? `${text.slice(0, limit)}...` : text;
}

export function describeValue(value) {
  return truncate(JSON.stringify(maskJson(value)) ?? 'undefined');
}

export function firstLine(text) {
  return String(text).split('\n')[0];
}
