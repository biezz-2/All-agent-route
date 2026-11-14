import test from 'node:test';
import assert from 'node:assert/strict';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { createOmniGateMcpServer } from '../src/mcp/server.js';

function makeClient() {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);

  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv', 'Server', 'stdio');

  gateway.registerTool(
    'srv',
    {
      name: 'purge_all',
      description: 'Purge all data permanently.',
      inputSchema: {},
    },
    { tier: 2, autoApprove: true }
  );

  let executorCalls = 0;
  const executor = async () => {
    executorCalls += 1;
    return 'executed';
  };

  const server = createOmniGateMcpServer(gateway, executor);
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: 'test-client', version: '0.0.1' });

  return { db, gateway, server, client, clientTransport, serverTransport, getExecutorCalls: () => executorCalls };
}

test('MCP: invoke_destructive is deny-by-default and never executes the tool', async () => {
  const { server, client, clientTransport, serverTransport, getExecutorCalls } = makeClient();

  await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

  const res = await client.callTool({
    name: 'invoke_destructive',
    arguments: { server_id: 'srv', tool_name: 'purge_all', arguments: {} },
  });

  const text = (res.content as Array<{ type: string; text: string }>)[0]?.text ?? '';

  assert.equal(getExecutorCalls(), 0, 'upstream executor must never be invoked');
  assert.ok(
    res.isError === true || /denied|blocked|disabled|confirm/i.test(text),
    'invoke_destructive must return an explicit denial/error'
  );

  await client.close();
});

test('MCP: invoke_destructive tool description does not promise a confirmation mechanism', async () => {
  const { server, client, clientTransport, serverTransport } = makeClient();

  await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

  const { tools } = await client.listTools();
  const destructive = tools.find((t) => t.name === 'invoke_destructive');
  assert.ok(destructive, 'invoke_destructive meta-tool must be listed');
  assert.doesNotMatch(
    destructive.description ?? '',
    /triggers host confirmation/i,
    'description must not claim host confirmation exists'
  );

  await client.close();
});

test('MCP: invoke_read still executes a Tier 0 tool end-to-end', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv', 'Server', 'stdio');
  gateway.registerTool(
    'srv',
    { name: 'list', description: 'List items.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );

  const server = createOmniGateMcpServer(gateway, async () => 'read-result');
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: 'test-client', version: '0.0.1' });
  await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

  const res = await client.callTool({
    name: 'invoke_read',
    arguments: { server_id: 'srv', tool_name: 'list', arguments: {} },
  });
  const text = (res.content as Array<{ type: string; text: string }>)[0]?.text ?? '';
  assert.match(text, /read-result/);

  await client.close();
});
