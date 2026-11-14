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

test('Gateway: executeTool rejects invalid allowedTier fail-closed (NaN / out-of-range / string)', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv', 'Srv', 'stdio');
  gateway.registerTool(
    'srv',
    { name: 'do_work', description: 'A write tool.', inputSchema: {} },
    { tier: 1, autoApprove: true }
  );

  const mockExecutor = async () => 'should never run';

  // Tier 1 tool called with out-of-range allowedTier=3 must NOT bypass the gate
  await assert.rejects(
    async () => {
      await gateway.executeTool(3 as never, 'srv', 'do_work', {}, mockExecutor);
    },
    /E_SECURITY_UNDEFINED_TIER/,
    'allowedTier=3 must fail closed'
  );

  // NaN must fail closed
  await assert.rejects(
    async () => {
      await gateway.executeTool(NaN as never, 'srv', 'do_work', {}, mockExecutor);
    },
    /E_SECURITY_UNDEFINED_TIER/
  );

  // String tier must fail closed
  await assert.rejects(
    async () => {
      await gateway.executeTool('2' as never, 'srv', 'do_work', {}, mockExecutor);
    },
    /E_SECURITY_UNDEFINED_TIER/
  );

  // Negative tier must fail closed
  await assert.rejects(
    async () => {
      await gateway.executeTool(-1 as never, 'srv', 'do_work', {}, mockExecutor);
    },
    /E_SECURITY_UNDEFINED_TIER/
  );

  // Executor must never have been invoked
  let called = false;
  await assert.rejects(async () => {
    await gateway.executeTool(99 as never, 'srv', 'do_work', {}, async () => {
      called = true;
      return 'x';
    });
  });
  assert.equal(called, false);
});

test('Gateway: registerTool and approveTool reject invalid tier values', () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv', 'Srv', 'stdio');

  // registerTool with invalid tier
  assert.throws(
    () =>
      gateway.registerTool(
        'srv',
        { name: 'bad_tier', description: 'x', inputSchema: {} },
        { tier: 7 as never, autoApprove: true }
      ),
    /E_SECURITY_UNDEFINED_TIER/
  );
  assert.throws(
    () =>
      gateway.registerTool(
        'srv',
        { name: 'bad_tier2', description: 'x', inputSchema: {} },
        { tier: NaN as never, autoApprove: true }
      ),
    /E_SECURITY_UNDEFINED_TIER/
  );

  // Valid registration for approveTool test
  gateway.registerTool(
    'srv',
    { name: 'appr', description: 'x', inputSchema: {} },
    { tier: 1, autoApprove: false }
  );

  // approveTool with invalid tier
  assert.throws(
    () => gateway.approveTool('srv::appr', 5 as never),
    /E_SECURITY_UNDEFINED_TIER/
  );
  assert.throws(
    () => gateway.approveTool('srv::appr', 'high' as never),
    /E_SECURITY_UNDEFINED_TIER/
  );

  // approveTool without tier still works
  gateway.approveTool('srv::appr');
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

test('Gateway: executeTool rejects tool when server is DISABLED', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  db.prepare('INSERT INTO servers (id, display_name, transport, status) VALUES (?, ?, ?, ?)')
    .run('disabled-server', 'Disabled Server', 'stdio', 'DISABLED');
  gateway.registerTool(
    'disabled-server',
    { name: 'ping', description: 'Ping.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );

  const mockExecutor = async () => 'should never run';
  await assert.rejects(
    () => gateway.executeTool(0, 'disabled-server', 'ping', {}, mockExecutor),
    /E_SERVER_UNAVAILABLE:.*DISABLED/,
    'Must reject execution when server status is DISABLED'
  );
});

test('Gateway: executeTool rejects tool when server is DEGRADED', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  db.prepare('INSERT INTO servers (id, display_name, transport, status) VALUES (?, ?, ?, ?)')
    .run('degraded-server', 'Degraded Server', 'stdio', 'DEGRADED');
  gateway.registerTool(
    'degraded-server',
    { name: 'ping', description: 'Ping.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );

  const mockExecutor = async () => 'should never run';
  await assert.rejects(
    () => gateway.executeTool(0, 'degraded-server', 'ping', {}, mockExecutor),
    /E_SERVER_UNAVAILABLE:.*DEGRADED/,
    'Must reject execution when server status is DEGRADED'
  );
});

test('Gateway: executeTool rejects tool whose server row is missing (fail-closed)', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  // Insert tool WITHOUT a matching servers row. FK enforcement is toggled off
  // to simulate a corrupted/legacy DB state; the gate must still fail-closed.
  db.pragma('foreign_keys = OFF');
  db.prepare(`
    INSERT INTO tools (id, server_id, name, description_full, description_compact,
      schema_json, approved_hash, tier, is_enabled, status)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `).run(
    'ghost-server::ping',
    'ghost-server',
    'ping',
    'Ping.',
    'Ping.',
    '{}',
    'dummyhash',
    0,
    1,
    'ACTIVE'
  );
  db.pragma('foreign_keys = ON');

  const mockExecutor = async () => 'should never run';
  await assert.rejects(
    () => gateway.executeTool(0, 'ghost-server', 'ping', {}, mockExecutor),
    /E_SERVER_UNAVAILABLE:.*MISSING/,
    'Must reject execution when no servers row exists (fail-closed)'
  );

  // Sanity: an ACTIVE server still executes fine
  db.prepare('INSERT INTO servers (id, display_name, transport, status) VALUES (?, ?, ?, ?)')
    .run('active-server', 'Active Server', 'stdio', 'ACTIVE');
  gateway.registerTool(
    'active-server',
    { name: 'ping', description: 'Ping.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );
  const result = await gateway.executeTool(0, 'active-server', 'ping', {}, async () => 'ok');
  assert.equal(result.content, 'ok');
});
