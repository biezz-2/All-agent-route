import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { computeCanonicalToolHash, extractCompactDescription, maskSensitiveArgs } from '../src/core/security.js';
import { OutputGovernor } from '../src/governor/output.js';

test('Security 1: readArtifact rejects path traversal, non-UUID, and symlinks', () => {
  const tmpDir = path.join('/tmp', 'omnigate-sec-test-' + Date.now());
  fs.mkdirSync(tmpDir, { mode: 0o700, recursive: true });
  const governor = new OutputGovernor(tmpDir);

  // 1. Non-UUID rejection
  assert.throws(
    () => governor.readArtifact('../../.ssh/id_rsa'),
    /E_INVALID_ARTIFACT_ID/,
    'Must reject path traversal with non-UUID'
  );

  // 2. Traversal attempt with slash or dots
  assert.throws(
    () => governor.readArtifact('../123e4567-e89b-12d3-a456-426614174000'),
    /E_INVALID_ARTIFACT_ID/,
    'Must reject non-conforming UUIDs'
  );

  // 3. Symlink rejection
  const validUuid = '123e4567-e89b-12d3-a456-426614174000';
  const targetSecret = path.join(tmpDir, 'real_secret.txt');
  fs.writeFileSync(targetSecret, 'TOP_SECRET');
  const symlinkFile = path.join(tmpDir, `${validUuid}.dat`);
  fs.symlinkSync(targetSecret, symlinkFile);

  assert.throws(
    () => governor.readArtifact(validUuid),
    /E_SECURITY_INVALID_FILE/,
    'Must reject symlinks in artifact directory'
  );

  fs.rmSync(tmpDir, { recursive: true, force: true });
});

test('Security 2: Tier gate enforces strict DB tier and rejects malformed IDs / undefined tier', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv1', 'Server 1', 'stdio');

  // Insert tool with invalid / null tier directly into DB to test fail-closed
  db.prepare(`
    INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json, approved_hash, tier, is_enabled, status)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `).run('srv1::bad_tool', 'srv1', 'bad_tool', 'desc', 'desc', '{}', 'hash1', null, 1, 'ACTIVE');

  // Must reject undefined / null tier with fail-closed error
  await assert.rejects(
    async () => gateway.executeTool(0, 'srv1', 'bad_tool', {}, async () => 'ok'),
    /E_SECURITY_UNDEFINED_TIER/,
    'Must reject execution if tool tier is undefined/null in DB'
  );

  // Must reject attempted injection in server_id or toolName
  await assert.rejects(
    async () => gateway.executeTool(0, 'srv1::injected', 'bad_tool', {}, async () => 'ok'),
    /E_INVALID_IDENTIFIER/,
    'Must reject separator injection in serverId'
  );
});

test('Security 3: Sensitive argument redaction by key name and value pattern', () => {
  const args = {
    username: 'admin',
    api_key: 'REMOVED_API_KEY',
    access_token: 'REMOVED_GITHUB_TOKEN',
    nested: {
      user_password: 'supersecretpassword',
      normal_field: 'safe_value',
      supabase_key: 'sbp_12345678901234567890123456789012',
    },
    list: [
      { secret_val: 'hidden' },
      'normal_string'
    ]
  };

  const masked = maskSensitiveArgs(args) as any;
  assert.equal(masked.username, 'admin');
  assert.equal(masked.api_key, '***REDACTED***');
  assert.equal(masked.access_token, '***REDACTED***');
  assert.equal(masked.nested.user_password, '***REDACTED***');
  assert.equal(masked.nested.normal_field, 'safe_value');
  assert.equal(masked.nested.supabase_key, '***REDACTED***');
  assert.equal(masked.list[0].secret_val, '***REDACTED***');
  assert.equal(masked.list[1], 'normal_string');
});

test('Security 4: Truncated JSON returns valid parseable JSON metadata', () => {
  const tmpDir = path.join('/tmp', 'omnigate-json-test-' + Date.now());
  const governor = new OutputGovernor(tmpDir);

  const largeObj: Record<string, string> = {};
  for (let i = 0; i < 500; i++) {
    largeObj[`key_${i}`] = 'Value ' + 'A'.repeat(50);
  }
  const rawJson = JSON.stringify(largeObj);

  const result = governor.govern(rawJson, 'application/json');
  assert.equal(result.isTruncated, true);
  
  // Must be valid parseable JSON!
  let parsedEnvelope: any;
  assert.doesNotThrow(() => {
    parsedEnvelope = JSON.parse(result.content);
  }, 'Truncated JSON output must be valid JSON');

  assert.equal(parsedEnvelope._omnigate_status, 'TRUNCATED_JSON');
  assert.ok(Array.isArray(parsedEnvelope.root_keys));
  assert.ok(parsedEnvelope.artifact_id);

  fs.rmSync(tmpDir, { recursive: true, force: true });
});
