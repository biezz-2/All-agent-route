import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { OutputGovernor, OUTPUT_CHAR_LIMIT } from '../src/governor/output.js';

function makeGovernor(content: string): { governor: OutputGovernor; id: string; dir: string } {
  const dir = path.join('/tmp', 'omnigate-output-test-' + Date.now() + '-' + Math.random().toString(36).slice(2));
  fs.mkdirSync(dir, { mode: 0o700, recursive: true });
  const governor = new OutputGovernor(dir);
  const id = '123e4567-e89b-12d3-a456-426614174000';
  fs.writeFileSync(path.join(dir, `${id}.dat`), content, { mode: 0o600 });
  return { governor, id, dir };
}

test('readArtifact: negative offset is clamped to 0 (no tail-of-file leak)', () => {
  const { governor, id, dir } = makeGovernor('ABCDEFGHIJKLMNOPQRSTUVWXYZ');
  const res = governor.readArtifact(id, -5, 10);
  assert.equal(res.content, 'ABCDEFGHIJ');
  assert.equal(res.totalChars, 26);
  assert.equal(res.remainingChars, 16);
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: non-finite offset (NaN / Infinity) is rejected', () => {
  const { governor, id, dir } = makeGovernor('hello world');
  assert.throws(() => governor.readArtifact(id, NaN), /E_INVALID_OFFSET|finite/i);
  assert.throws(() => governor.readArtifact(id, Infinity), /E_INVALID_OFFSET|finite/i);
  assert.throws(() => governor.readArtifact(id, -Infinity), /E_INVALID_OFFSET|finite/i);
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: fractional offset is floored', () => {
  const { governor, id, dir } = makeGovernor('0123456789');
  const res = governor.readArtifact(id, 2.9, 3);
  assert.equal(res.content, '234');
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: offset beyond EOF returns empty chunk', () => {
  const { governor, id, dir } = makeGovernor('short');
  const res = governor.readArtifact(id, 100, 10);
  assert.equal(res.content, '');
  assert.equal(res.totalChars, 5);
  assert.equal(res.remainingChars, 0);
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: limit 0 and negative clamp to 1 char', () => {
  const { governor, id, dir } = makeGovernor('abcdef');
  assert.equal(governor.readArtifact(id, 0, 0).content, 'a');
  assert.equal(governor.readArtifact(id, 1, -3).content, 'b');
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: huge limit is capped at OUTPUT_CHAR_LIMIT', () => {
  const { governor, id, dir } = makeGovernor('x'.repeat(OUTPUT_CHAR_LIMIT + 500));
  const res = governor.readArtifact(id, 0, 1e9);
  assert.equal(res.content.length, OUTPUT_CHAR_LIMIT);
  assert.equal(res.totalChars, OUTPUT_CHAR_LIMIT + 500);
  assert.equal(res.remainingChars, 500);
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: offset + limit exceeding EOF returns only remaining chars', () => {
  const { governor, id, dir } = makeGovernor('0123456789');
  const res = governor.readArtifact(id, 8, 100);
  assert.equal(res.content, '89');
  assert.equal(res.remainingChars, 0);
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: multi-byte UTF-8 content is read correctly in chunks', () => {
  // emoji = 4-byte UTF-8 / 2 UTF-16 units; accented chars are multi-byte too
  const content = 'héllo 🌍 wörld ' + 'テスト'.repeat(20);
  const { governor, id, dir } = makeGovernor(content);
  const res = governor.readArtifact(id, 0, 30);
  assert.equal(res.content, content.slice(0, 30));
  assert.equal(res.totalChars, content.length);
  fs.rmSync(dir, { recursive: true, force: true });
});

test('readArtifact: chunked read handles file larger than internal buffer', () => {
  const content = 'A'.repeat(300000) + 'TAIL_MARKER';
  const { governor, id, dir } = makeGovernor(content);
  const head = governor.readArtifact(id, 0, 100);
  assert.equal(head.content, 'A'.repeat(100));
  assert.equal(head.totalChars, content.length);
  // offset near end still correct
  const tail = governor.readArtifact(id, content.length - 11, 50);
  assert.equal(tail.content, 'TAIL_MARKER');
  assert.equal(tail.remainingChars, 0);
  fs.rmSync(dir, { recursive: true, force: true });
});
