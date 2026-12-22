import { assertRequestAllowed } from '../domain/allowlist.js';
import { BlockedError, FailedError } from '../domain/errors.js';
import { exchangeEvidence, stepFileBase } from '../domain/evidence.js';
import { compareToExpected, resolveExpected } from '../domain/expectation.js';
import { buildRequest } from '../domain/http-request.js';
import { parseJsonText } from '../domain/json.js';
import { firstLine } from '../domain/messages.js';
import { resolvePointer } from '../domain/pointer.js';
import { nextRedirect } from '../domain/redirect.js';
import { resolveSecretHeaders, secretHeaderNames, secretValues } from '../domain/secrets.js';
import { joinUrl } from '../domain/url.js';
import { pollUntil } from './poll-until.js';

const MAX_REDIRECTS = 5;
const POLL_INTERVAL_MS = 1000;

export async function runApiCall(action, at, ctx) {
  const request = requestFor(action.request, ctx.env, ctx.secrets);
  const redirectOpts = redirectOptionsFor(action.request, ctx.secrets);
  let response;
  try {
    response = await sendWithRedirects(request, ctx, redirectOpts);
  } catch (error) {
    await recordExchange(ctx, at, request, { error: firstLine(error.message) });
    throw error;
  }
  await recordExchange(ctx, at, request, response);
  ctx.state.results.set(at.id, toResult(response));
  return `${request.method} ${action.request.path} answered ${response.status}`;
}

export async function runWaitUntil(action, at, ctx) {
  const expected = resolveExpected(action.expected, ctx.state.memory);
  const outcome = await pollUntil({
    attempt: () => probe(action, expected, ctx),
    timeoutMs: action.timeout_secs * 1000,
    intervalMs: POLL_INTERVAL_MS,
    clock: ctx.clock,
  });
  const { last } = outcome;
  await recordExchange(ctx, at, last.request, last.exchange);
  if (outcome.matched) {
    return `value matched after ${outcome.attempts} attempt(s)`;
  }
  if (!outcome.anyResponse) {
    throw new BlockedError(`no response from ${last.request.url}: ${last.reason}`);
  }
  throw new FailedError(`value not matched within ${action.timeout_secs}s: ${last.reason}`);
}

async function probe(action, expected, ctx) {
  const request = requestFor(action.request, ctx.env, ctx.secrets);
  const redirectOpts = redirectOptionsFor(action.request, ctx.secrets);
  try {
    const response = await sendWithRedirects(request, ctx, redirectOpts);
    const found = resolvePointer(toResult(response).json, action.pointer);
    const verdict = compareToExpected({
      pointer: action.pointer,
      found: found.found,
      actual: found.value,
      expected,
    });
    return { request, exchange: response, responded: true, matched: verdict.matched, reason: verdict.reason };
  } catch (error) {
    if (error instanceof BlockedError) {
      throw error;
    }
    const reason = firstLine(error.message);
    return { request, exchange: { error: reason }, responded: false, matched: false, reason };
  }
}

function requestFor(spec, env, secrets) {
  const resolved = spec.headers ? { ...spec, headers: resolveSecretHeaders(spec.headers, secrets) } : spec;
  return buildRequest(resolved, joinUrl(env.apiBase ?? env.uiBase, spec.path).href);
}

function redirectOptionsFor(spec, secrets) {
  return {
    secretHeaders: secretHeaderNames(spec.headers),
    secretValues: secretValues(secrets),
  };
}

async function sendWithRedirects(request, ctx, redirectOpts = {}) {
  let current = request;
  for (let hop = 0; ; hop += 1) {
    assertRequestAllowed(current.url, ctx.env.allowedHosts);
    const response = await ctx.api.send(current);
    const next = nextRedirect(current, response, ctx.env.inContainer, redirectOpts);
    if (next === null) {
      return { ...response, url: current.url };
    }
    if (hop === MAX_REDIRECTS) {
      throw new BlockedError(`more than ${MAX_REDIRECTS} redirects`);
    }
    current = next;
  }
}

function toResult(response) {
  const parsed = parseJsonText(response.text);
  return { status: response.status, json: parsed.ok ? parsed.value : undefined };
}

async function recordExchange(ctx, at, request, exchange) {
  const name = `${stepFileBase(at.index, at.id)}.json`;
  await ctx.evidence.writeJson(name, exchangeEvidence(request, exchange));
  at.names.push(name);
}
