import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { InvalidInputError } from '../../src/domain/errors.js';
import { parseRunText } from '../../src/domain/parse-run.js';
import { apiCall, checkStatus, environment, runText, step } from '../support/builders.js';

const validSteps = () => [step('a', apiCall('/x')), checkStatus('a', 200)];

describe('parseRunText', () => {
  test('applies the default step timeout and keeps the absolute output dir', () => {
    const run = parseRunText(runText({ steps: validSteps(), outputDir: '/abs/out' }), false);
    assert.equal(run.stepTimeoutMs, 15000);
    assert.equal(run.outputDir, '/abs/out');
  });

  test('rejects a relative output dir', () => {
    const text = runText({ steps: validSteps(), outputDir: 'out' });
    assert.throws(() => parseRunText(text, false), InvalidInputError);
  });

  test('rejects text that is not JSON', () => {
    assert.throws(() => parseRunText('{nope', false), InvalidInputError);
  });

  test('rejects unknown top-level keys', () => {
    const document = JSON.parse(runText({ steps: validSteps() }));
    document.extra = 1;
    assert.throws(() => parseRunText(JSON.stringify(document), false), InvalidInputError);
  });
});

describe('parseEnvironment', () => {
  const parse = (env, inContainer = false) => parseRunText(runText({ steps: validSteps(), environment: env }), inContainer).environment;

  test('maps local hosts to host.docker.internal only inside a container', () => {
    const local = environment({ api_url: 'http://localhost:8080/shop', allowed_hosts: ['localhost'] });
    assert.equal(parse(local, false).apiBase.hostname, 'localhost');
    const inside = parse(local, true);
    assert.equal(inside.apiBase.hostname, 'host.docker.internal');
    assert.equal(inside.apiBase.pathname, '/shop');
    assert.ok(inside.allowedHosts.has('host.docker.internal'));
  });

  test('rejects non-http base urls and credentials', () => {
    assert.throws(() => parse(environment({ ui_url: 'file:///etc' })), InvalidInputError);
    assert.throws(() => parse(environment({ ui_url: 'https://u:p@h.test/' })), InvalidInputError);
  });

  test('rejects an invalid host name and an unknown risk', () => {
    assert.throws(() => parse(environment({ allowed_hosts: ['https://h.test'] })), InvalidInputError);
    assert.throws(() => parse(environment({ allowed_risk: 'admin' })), InvalidInputError);
  });
});
