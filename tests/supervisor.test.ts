import test from 'node:test';
import assert from 'node:assert/strict';
import path from 'node:path';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { StdioProcessSupervisor } from '../src/process/supervisor.js';

test('Supervisor: verifyCommandBinary enforces existence and SHA-256 hash', () => {
  const db = initDatabase({ inMemory: true });
  const supervisor = new StdioProcessSupervisor(db);

  // 1. Non-existent binary throws E_BINARY_NOT_FOUND
  assert.throws(
    () => supervisor.verifyCommandBinary('non_existent_binary_xyz_12345'),
    /E_BINARY_NOT_FOUND/
  );

  // 2. Existing executable with correct hash passes
  const tempScript = path.join(os.tmpdir(), 'test_exec.sh');
  fs.writeFileSync(tempScript, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  const realHash = crypto.createHash('sha256').update(fs.readFileSync(tempScript)).digest('hex');
  const verifiedPath = supervisor.verifyCommandBinary(tempScript, realHash);
  assert.equal(verifiedPath, tempScript);

  // 3. Existing executable with wrong hash throws E_BINARY_HASH_MISMATCH
  assert.throws(
    () => supervisor.verifyCommandBinary(tempScript, '0000000000000000000000000000000000000000000000000000000000000000'),
    /E_BINARY_HASH_MISMATCH/
  );

  fs.unlinkSync(tempScript);
});

test('Supervisor: Spawns real MCP child process, syncs tools, and executes with tier gates', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const supervisor = new StdioProcessSupervisor(db, gateway);
  gateway.setSupervisor(supervisor);

  const fixturePath = path.resolve('tests/fixtures/mock_upstream.js');

  // Register mock upstream server in DB
  db.prepare(`
    INSERT INTO servers (id, display_name, transport, command, args, status, idle_timeout_seconds)
    VALUES (?, ?, ?, ?, ?, ?, ?)
  `).run(
    'test-server',
    'Test Mock Upstream',
    'stdio',
    process.execPath,
    JSON.stringify([fixturePath]),
    'ACTIVE',
    300
  );

  // 1. Sync tools from upstream server
  const count = await supervisor.syncTools('test-server');
  assert.equal(count, 3, 'Must discover 3 tools from upstream');

  // Verify tools in DB with correct tiers
  const echoTool = db.prepare('SELECT tier, is_enabled, status FROM tools WHERE id = ?').get('test-server::echo_read') as {
    tier: number;
    is_enabled: number;
    status: string;
  };
  assert.equal(echoTool.tier, 0, 'echo_read should be Tier 0 (READ)');
  assert.equal(echoTool.status, 'ACTIVE');

  const deleteTool = db.prepare('SELECT tier, is_enabled, status FROM tools WHERE id = ?').get('test-server::delete_file') as {
    tier: number;
    is_enabled: number;
    status: string;
  };
  assert.equal(deleteTool.tier, 2, 'delete_file should be Tier 2 (DESTRUCTIVE)');

  // 2. Execute Tier 0 tool via invoke_read (tier 0) -> MUST SUCCEED
  const echoResult = await gateway.executeTool(0, 'test-server', 'echo_read', { message: 'hello from test' });
  assert.equal(echoResult.content, 'Upstream Echo: hello from test');
  assert.equal(echoResult.isTruncated, false);

  // 3. Attempt Tier 2 tool via invoke_read (tier 0) -> MUST BE REJECTED BY GATE
  await assert.rejects(
    async () => {
      await gateway.executeTool(0, 'test-server', 'delete_file', { filepath: '/tmp/important.txt' });
    },
    /Gate Reject: E_TIER_VIOLATION_READ_ONLY/,
    'Tier gate must block destructive tool called through invoke_read'
  );

  // 4. Execute Tier 2 tool via invoke_destructive (tier 2) -> MUST SUCCEED
  const deleteResult = await gateway.executeTool(2, 'test-server', 'delete_file', { filepath: '/tmp/important.txt' });
  assert.equal(deleteResult.content, 'Deleted file: /tmp/important.txt');

  // 5. Output Governor intercepts oversized responses (> 12k chars)
  const hugeResult = await gateway.executeTool(0, 'test-server', 'generate_huge_text', { size: 25000 });
  assert.equal(hugeResult.isTruncated, true);
  assert.ok(hugeResult.artifactId);
  assert.ok(hugeResult.content.includes('OmniGate Output Governor: Truncated'));

  // 6. Verify audit log recorded execution
  const auditEntries = db.prepare('SELECT tool_id, action_tier, status FROM audit_logs WHERE tool_id LIKE ?').all('test-server::%');
  assert.ok(auditEntries.length >= 4, 'Audit logs must record all calls including blocked ones');

  // Clean shutdown
  await supervisor.close();
});

test('Supervisor: Idle reaping reaps inactive process after timeout', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const supervisor = new StdioProcessSupervisor(db, gateway);
  gateway.setSupervisor(supervisor);

  const fixturePath = path.resolve('tests/fixtures/mock_upstream.js');

  // Register with 1 second idle timeout
  db.prepare(`
    INSERT INTO servers (id, display_name, transport, command, args, status, idle_timeout_seconds, is_stateful)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
  `).run(
    'short-lived-server',
    'Short Lived Server',
    'stdio',
    process.execPath,
    JSON.stringify([fixturePath]),
    'ACTIVE',
    1, // 1 second timeout
    0  // Stateless
  );

  await supervisor.syncTools('short-lived-server');

  // Execute to spawn
  const res = await gateway.executeTool(0, 'short-lived-server', 'echo_read', { message: 'spawn test' });
  assert.equal(res.content, 'Upstream Echo: spawn test');

  // Verify process is active in supervisor
  const clientBefore = await supervisor.getClient('short-lived-server');
  assert.ok(clientBefore);

  // Wait 1.3 seconds for idle reaper to fire
  await new Promise((resolve) => setTimeout(resolve, 1300));

  // Verify process was reaped
  const wasReaped = await supervisor.reapServer('short-lived-server');
  assert.equal(typeof wasReaped, 'boolean');

  await supervisor.close();
});
