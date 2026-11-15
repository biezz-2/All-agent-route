import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { loadUpstreamConfigs, _resetExpansionEnvCache } from '../src/config/upstreamServers.js';

function tmpConfig(yaml: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-cfg-'));
  const p = path.join(dir, 'config.yaml');
  fs.writeFileSync(p, yaml);
  return p;
}

test('loadUpstreamConfigs: server disabled:false dilewati, url+stdio termapping', async () => {
  const p = tmpConfig(`
mcp_servers:
  remote:
    url: https://example.com/mcp
    enabled: true
  off:
    url: https://example.com/off
    enabled: false
  local:
    command: npx
    args: ["-y", "pkg"]
    enabled: true
`);
  const cfgs = await loadUpstreamConfigs({ hermesConfigPath: p, extraConfigPath: null });
  const ids = cfgs.map((c) => c.id).sort();
  assert.deepEqual(ids, ['local', 'remote']);
  const remote = cfgs.find((c) => c.id === 'remote');
  assert.equal(remote?.type, 'streamable-http');
});

test('loadUpstreamConfigs: entry self (omnigate) tidak menjadi upstream', async () => {
  const p = tmpConfig(`
mcp_servers:
  omnigate:
    command: node
    args: ["dist/index.js"]
    enabled: true
  other:
    url: https://example.com/mcp
`);
  const cfgs = await loadUpstreamConfigs({ hermesConfigPath: p, extraConfigPath: null });
  assert.ok(!cfgs.some((c) => c.id === 'omnigate'), 'self-entry harus di-skip');
  assert.equal(cfgs.length, 1);
});

test('loadUpstreamConfigs: ${VAR} di-expand dari process.env', async () => {
  process.env.OMNIGATE_TEST_TOKEN = 'sekret123';
  _resetExpansionEnvCache();
  try {
    const p = tmpConfig(`
mcp_servers:
  authed:
    url: https://example.com/mcp
    headers:
      Authorization: Bearer \${OMNIGATE_TEST_TOKEN}
`);
    const cfgs = await loadUpstreamConfigs({ hermesConfigPath: p, extraConfigPath: null });
    const c = cfgs[0];
    assert.equal(c.type, 'streamable-http');
    if (c.type === 'streamable-http') {
      assert.equal(c.headers?.Authorization, 'Bearer sekret123');
    }
  } finally {
    delete process.env.OMNIGATE_TEST_TOKEN;
    _resetExpansionEnvCache();
  }
});
