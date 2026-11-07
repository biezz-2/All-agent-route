import test from 'node:test';
import assert from 'node:assert/strict';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { computeCanonicalToolHash, extractCompactDescription } from '../src/core/security.js';

test('Security: Canonical JSON SHA-256 is deterministic regardless of key order', () => {
  const toolA = {
    name: 'test_tool',
    description: 'A test tool',
    inputSchema: { b: 2, a: 1 },
    annotations: { readOnlyHint: true },
  };
  const toolB = {
    annotations: { readOnlyHint: true },
    description: 'A test tool',
    inputSchema: { a: 1, b: 2 },
    name: 'test_tool',
  };

  const hashA = computeCanonicalToolHash(toolA);
  const hashB = computeCanonicalToolHash(toolB);
  assert.equal(hashA, hashB, 'Hashes must match regardless of object property ordering');
});

test('Security: Compact description extraction', () => {
  const desc = 'This is the first sentence. This is the second sentence.';
  assert.equal(extractCompactDescription(desc), 'This is the first sentence.');
});

test('Gateway: Fail-closed tier gate prevents execution on tier violation', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  // Register server
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('git-server', 'Git Server', 'stdio');

  // Register Tier 1 (WRITE) tool with autoApprove
  gateway.registerTool(
    'git-server',
    {
      name: 'push_code',
      description: 'Push changes to remote repository.',
      inputSchema: { branch: 'main' },
    },
    { tier: 1, autoApprove: true }
  );

  // Call with mock executor
  const mockExecutor = async () => 'Success';

  // Attempt to call Tier 1 tool via invoke_read (Tier 0) -> MUST FAIL
  await assert.rejects(
    async () => {
      await gateway.executeTool(0, 'git-server', 'push_code', {}, mockExecutor);
    },
    /Gate Reject: E_TIER_VIOLATION_READ_ONLY/,
    'Gate must reject Tier 1 tool called via invoke_read'
  );

  // Calling via invoke_write (Tier 1) -> MUST PASS
  const result = await gateway.executeTool(1, 'git-server', 'push_code', {}, mockExecutor);
  assert.equal(result.content, 'Success');
});

test('Output Governor: Truncates content over 12000 chars and saves artifact', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('log-server', 'Log Server', 'stdio');
  gateway.registerTool(
    'log-server',
    {
      name: 'get_huge_log',
      description: 'Fetch huge log file.',
      inputSchema: {},
    },
    { tier: 0, autoApprove: true }
  );

  const hugeString = 'X'.repeat(25000);
  const result = await gateway.executeTool(0, 'log-server', 'get_huge_log', {}, async () => hugeString);

  assert.equal(result.isTruncated, true);
  assert.ok(result.artifactId);
  assert.ok(result.content.includes('OmniGate Output Governor: Truncated'));

  // Test reading artifact chunk
  const chunk = gateway.readArtifact(result.artifactId, 0, 500);
  assert.equal(chunk.content.length, 500);
  assert.equal(chunk.totalChars, 25000);
});
