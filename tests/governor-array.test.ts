import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { OutputGovernor } from '../src/governor/output.js';

function makeTmpDir(): string {
  return path.join('/tmp', 'omnigate-array-test-' + Date.now() + '-' + Math.random().toString(36).slice(2));
}

test('Governor: large JSON array returns valid parseable TRUNCATED_JSON_ARRAY envelope', () => {
  const tmpDir = makeTmpDir();
  const governor = new OutputGovernor(tmpDir);

  const largeArray: unknown[] = [];
  for (let i = 0; i < 400; i++) {
    largeArray.push({ id: i, payload: 'B'.repeat(80) });
  }
  const rawJson = JSON.stringify(largeArray);
  assert.ok(rawJson.length > 12000, 'fixture must exceed OUTPUT_CHAR_LIMIT');

  const result = governor.govern(rawJson, 'application/json');
  assert.equal(result.isTruncated, true);
  assert.equal(result.mimeType, 'application/json');
  assert.ok(result.artifactId);

  let parsedEnvelope: any;
  assert.doesNotThrow(() => {
    parsedEnvelope = JSON.parse(result.content);
  }, 'Truncated JSON array output must be valid JSON');

  assert.equal(parsedEnvelope._omnigate_status, 'TRUNCATED_JSON_ARRAY');
  assert.equal(parsedEnvelope.array_length, 400);
  assert.ok(parsedEnvelope.artifact_id);
  assert.ok(Array.isArray(parsedEnvelope.item_preview));
  assert.ok(parsedEnvelope.item_preview.length > 0);
  assert.ok(parsedEnvelope.item_preview.length <= 15);

  fs.rmSync(tmpDir, { recursive: true, force: true });
});

test('Governor: large JSON object still returns TRUNCATED_JSON envelope', () => {
  const tmpDir = makeTmpDir();
  const governor = new OutputGovernor(tmpDir);

  const largeObj: Record<string, string> = {};
  for (let i = 0; i < 500; i++) {
    largeObj[`key_${i}`] = 'Value ' + 'A'.repeat(50);
  }
  const rawJson = JSON.stringify(largeObj);

  const result = governor.govern(rawJson, 'application/json');
  assert.equal(result.isTruncated, true);

  const parsedEnvelope = JSON.parse(result.content);
  assert.equal(parsedEnvelope._omnigate_status, 'TRUNCATED_JSON');
  assert.ok(Array.isArray(parsedEnvelope.root_keys));

  fs.rmSync(tmpDir, { recursive: true, force: true });
});

test('Governor: non-JSON array-like text >12K still falls back to head/tail non-parseable truncation', () => {
  const tmpDir = makeTmpDir();
  const governor = new OutputGovernor(tmpDir);

  // Bracket-wrapped but NOT valid JSON -> must not produce an envelope
  const bad = '[' + 'x'.repeat(13000) + ']';
  const result = governor.govern(bad, 'text/plain');
  assert.equal(result.isTruncated, true);
  assert.equal(result.mimeType, 'text/plain');
  assert.throws(() => JSON.parse(result.content));
  assert.ok(result.content.includes('Output Governor: Truncated'));

  fs.rmSync(tmpDir, { recursive: true, force: true });
});
