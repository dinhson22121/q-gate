import { BlockedError } from './errors.js';
import { fail, readFields } from './parse-common.js';

const ALLOWED_KEYS = ['username', 'password'];
const PLACEHOLDER_RE = /\{\{([^}]+)\}\}/g;
const MASK = '***';
const MIN_ENCODED_LENGTH = 4;

export function parseSecrets(raw) {
  if (raw === undefined || raw === null) {
    return {};
  }
  const fields = readFields(raw, 'secrets', [], ALLOWED_KEYS);
  const secrets = {};
  for (const key of ALLOWED_KEYS) {
    if (fields[key] !== undefined && fields[key] !== null) {
      if (typeof fields[key] !== 'string') {
        fail(`secrets.${key}`, 'must be a string');
      }
      secrets[key] = fields[key];
    }
  }
  return secrets;
}

export function secretValues(secrets) {
  const forms = new Set();
  for (const v of Object.values(secrets || {})) {
    if (typeof v !== 'string' || v.length === 0) {
      continue;
    }
    forms.add(v);
    forms.add(JSON.stringify(v).slice(1, -1));
    try {
      forms.add(encodeURIComponent(v));
    } catch {
      // Ignore unpaired surrogates.
    }
    const formEncoded = new URLSearchParams([['', v]]).toString().slice(1);
    forms.add(formEncoded);
    forms.add(formEncoded.replaceAll('+', '%20'));
    addBase64Forms(forms, v);
  }
  if (typeof secrets?.username === 'string' && secrets.username.length > 0
      && typeof secrets?.password === 'string' && secrets.password.length > 0) {
    addBase64Forms(forms, `${secrets.username}:${secrets.password}`);
  }
  return [...forms].sort((a, b) => b.length - a.length);
}

function addBase64Forms(forms, raw) {
  const padded = Buffer.from(raw, 'utf8').toString('base64');
  for (const form of [padded, padded.replace(/=+$/, '')]) {
    if (form.length >= MIN_ENCODED_LENGTH) {
      forms.add(form);
      forms.add(form.replace(/\+/g, '-').replace(/\//g, '_'));
    }
  }
}

export function secretHeaderNames(headers) {
  if (!headers) {
    return [];
  }
  return Object.entries(headers)
    .filter(([, value]) => containsSecretPlaceholder(value))
    .map(([name]) => name.toLowerCase());
}

export function containsSecretPlaceholder(text) {
  return typeof text === 'string' && text.includes('{{');
}

export function containsPasswordPlaceholder(text) {
  return typeof text === 'string' && text.includes('{{secret.password}}');
}

export function typesSecret(steps) {
  return steps.some(({ action }) => action.kind === 'fill' && containsSecretPlaceholder(action.value));
}

export function resolveSecretString(text, secrets) {
  if (!containsSecretPlaceholder(text)) {
    return text;
  }
  if (text.split('{{').length !== text.split('}}').length) {
    throw new BlockedError('unclosed secret placeholder');
  }
  return text.replace(PLACEHOLDER_RE, (_, name) => {
    if (name === 'secret.username') {
      const val = secrets?.username;
      if (!val) {
        throw new BlockedError('missing secret: username');
      }
      return val;
    }
    if (name === 'secret.password') {
      const val = secrets?.password;
      if (!val) {
        throw new BlockedError('missing secret: password');
      }
      return val;
    }
    throw new BlockedError(`unsupported secret placeholder "{{${name}}}"`);
  });
}

export function resolveSecretHeaders(headers, secrets) {
  if (!headers) {
    return headers;
  }
  return Object.fromEntries(
    Object.entries(headers).map(([name, value]) => [name, resolveSecretString(value, secrets)]),
  );
}

export function scrubString(text, values) {
  if (typeof text !== 'string' || !values.length) {
    return text;
  }
  let out = text;
  for (const secret of values) {
    if (secret && out.includes(secret)) {
      out = out.split(secret).join(MASK);
    }
  }
  return out;
}

export function scrubValue(value, values) {
  if (!values.length) {
    return value;
  }
  if (typeof value === 'string') {
    return scrubString(value, values);
  }
  if (Array.isArray(value)) {
    return value.map((item) => scrubValue(item, values));
  }
  if (value !== null && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value).map(([k, v]) => [scrubString(k, values), scrubValue(v, values)]),
    );
  }
  return value;
}
