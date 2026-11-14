import test from 'node:test';
import assert from 'node:assert/strict';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';

function setupGateway() {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('git-server', 'Git Server', 'stdio');
  gateway.registerTool(
    'git-server',
    {
      name: 'push_code',
      description: 'Push changes to remote repository.',
      inputSchema: { branch: 'main' },
    },
    { tier: 0, autoApprove: true }
  );
  return gateway;
}

test('Gateway: rejects identifiers with edge whitespace instead of silent trim', async () => {
  const gateway = setupGateway();
  let executorCalled = false;
  const spyExecutor = async () => {
    executorCalled = true;
    return 'ok';
  };

  for (const [serverId, toolName] of [
    ['git-server ', 'push_code'],
    [' git-server', 'push_code'],
    ['git-server', 'push_code '],
    ['git-server', '\tpush_code'],
    ['git-server', 'push_code\n'],
    ['git-server ', 'push_code '],
  ]) {
    await assert.rejects(
      async () => gateway.executeTool(0, serverId, toolName, {}, spyExecutor),
      /E_INVALID_IDENTIFIER/,
      `Must reject identifier with edge whitespace: '${serverId}' / '${toolName}'`
    );
  }
  assert.equal(executorCalled, false, 'Executor must never be invoked for invalid identifiers');
});

test('Gateway: dispatches canonical validated identifiers to executor', async () => {
  const gateway = setupGateway();
  const seen: Array<[string, string]> = [];
  const executor = async (serverId: string, toolName: string) => {
    seen.push([serverId, toolName]);
    return 'ok';
  };

  await gateway.executeTool(0, 'git-server', 'push_code', {}, executor);
  assert.deepEqual(seen, [['git-server', 'push_code']], 'Executor must receive canonical identifiers');
});

test('Gateway: strict identifier charset, length, and separator validation', async () => {
  const gateway = setupGateway();
  const spyExecutor = async () => 'ok';

  // Invalid charset in execute
  for (const [serverId, toolName] of [
    ['git server', 'push_code'],
    ['git-server', 'push code'],
    ['git;server', 'push_code'],
    ['git-server', 'push/code'],
    ['git-server', ''],
    ['', 'push_code'],
  ]) {
    await assert.rejects(
      async () => gateway.executeTool(0, serverId, toolName, {}, spyExecutor),
      /E_INVALID_IDENTIFIER/,
      `Must reject invalid identifier '${serverId}' / '${toolName}'`
    );
  }

  // '::' separator injection still rejected
  await assert.rejects(
    async () => gateway.executeTool(0, 'srv::injected', 'push_code', {}, spyExecutor),
    /E_INVALID_IDENTIFIER/
  );
  await assert.rejects(
    async () => gateway.executeTool(0, 'git-server', 'a::b', {}, spyExecutor),
    /E_INVALID_IDENTIFIER/
  );

  // registerTool validates identifiers
  assert.throws(
    () => gateway.registerTool('bad server', { name: 'x', inputSchema: {} }, { autoApprove: true }),
    /E_INVALID_IDENTIFIER/
  );
  assert.throws(
    () => gateway.registerTool('git-server', { name: 'bad name', inputSchema: {} }, { autoApprove: true }),
    /E_INVALID_IDENTIFIER/
  );
  assert.throws(
    () => gateway.registerTool('git-server', { name: 'a::b', inputSchema: {} }, { autoApprove: true }),
    /E_INVALID_IDENTIFIER/
  );
  // Overlong identifier
  assert.throws(
    () => gateway.registerTool('s'.repeat(129), { name: 'x', inputSchema: {} }, { autoApprove: true }),
    /E_INVALID_IDENTIFIER/
  );

  // describeTool / approveTool validate composite toolId
  await assert.rejects(async () => gateway.describeTool('git-server::push_code::extra'), /E_INVALID_IDENTIFIER/);
  await assert.rejects(async () => gateway.describeTool('git server::push_code'), /E_INVALID_IDENTIFIER/);
  assert.throws(() => gateway.approveTool('git-server::push_code::extra'), /E_INVALID_IDENTIFIER/);
  assert.throws(() => gateway.approveTool('bad id'), /E_INVALID_IDENTIFIER/);
});
