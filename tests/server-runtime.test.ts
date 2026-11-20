import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { ServerRuntime } from '../src/core/serverRuntime.js';
import {
  readServersDoc,
  upsertServerEntry,
  removeServerEntry,
  setServerEntryEnabled,
  readServerEntry,
} from '../src/config/serverStore.js';
import type { UpstreamConnector } from '../src/upstream/connector.js';

function tmpYaml(): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-srv-'));
  return path.join(dir, 'servers.yaml');
}

function makeRuntime(yamlPath: string) {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const connectors = new Map<string, UpstreamConnector>();
  // historyDir WAJIB tmp — default ~/.omnigate/server-history akan mengotori
  // history produksi tiap kali test jalan.
  const historyDir = path.join(path.dirname(yamlPath), 'history');
  const runtime = new ServerRuntime({ db, gateway, connectors, yamlPath, historyDir });
  return { db, gateway, connectors, runtime, historyDir };
}

test('serverStore: upsert/read/remove round-trip pada file kosong', () => {
  const p = tmpYaml();
  upsertServerEntry('srv-a', { url: 'http://127.0.0.1:9999/mcp', enabled: true }, p);
  upsertServerEntry('srv-b', { command: 'npx', args: ['-y', 'pkg'] }, p);
  assert.equal(readServerEntry('srv-a', p)?.url, 'http://127.0.0.1:9999/mcp');
  assert.equal(readServerEntry('srv-b', p)?.command, 'npx');
  assert.equal(readServersDoc(p).servers?.['srv-b']?.args?.[0], '-y');
  assert.equal(removeServerEntry('srv-a', p), true);
  assert.equal(readServerEntry('srv-a', p), undefined);
  assert.equal(removeServerEntry('srv-a', p), false);
});

test('serverStore: setServerEntryEnabled toggle + doc non-servers keys preserved', () => {
  const p = tmpYaml();
  fs.writeFileSync(p, 'servers:\n  x:\n    url: http://a/mcp\nother_key: 42\n');
  assert.equal(setServerEntryEnabled('x', false, p), true);
  const doc = readServersDoc(p);
  assert.equal(doc.servers?.x?.enabled, false);
  assert.equal(doc.other_key, 42);
});

test('serverStore: file korup -> throw (tidak menimpa konfigurasi)', () => {
  const p = tmpYaml();
  fs.writeFileSync(p, ': : : bukan yaml\n  - [');
  assert.throws(() => upsertServerEntry('x', { url: 'http://a' }, p));
});

test('ServerRuntime.add: validasi id dan command/url mutually exclusive', async () => {
  const p = tmpYaml();
  const { runtime } = makeRuntime(p);
  await assert.rejects(() => runtime.add({}), /command.*url|url.*command/i);
  await assert.rejects(() => runtime.add({ id: 'bad id!', url: 'http://a' }), /E_INVALID_SERVER_ID/);
  await assert.rejects(
    () => runtime.add({ id: 'x', command: 'c', url: 'http://a' }),
    /mutually exclusive|tepat satu/i
  );
  await assert.rejects(
    () => runtime.add({ id: 'x', url: 'ftp://bad' }),
    /http\(s\) URL/
  );
});

test('ServerRuntime.add disabled: persist yaml + row DISABLED tanpa connect', async () => {
  const p = tmpYaml();
  const { db, connectors, runtime } = makeRuntime(p);
  const res = await runtime.add({ id: 'off-srv', url: 'http://127.0.0.1:1/mcp', enabled: false });
  assert.equal(res.status, 'DISABLED');
  assert.equal(res.managed, true);
  assert.equal(connectors.size, 0);
  const row = db.prepare('SELECT status FROM servers WHERE id=?').get('off-srv') as { status: string };
  assert.equal(row.status, 'DISABLED');
  assert.equal(readServerEntry('off-srv', p)?.enabled, false);
});

test('ServerRuntime.add enabled tapi connect gagal -> DEGRADED + yaml tetap tersimpan', async () => {
  const p = tmpYaml();
  const { db, runtime } = makeRuntime(p);
  // Port 1 pasti refused -> connector gagal connect cepat untuk http.
  const res = await runtime.add({ id: 'dead-srv', url: 'http://127.0.0.1:1/mcp' });
  assert.equal(res.status, 'DEGRADED');
  const row = db.prepare('SELECT status FROM servers WHERE id=?').get('dead-srv') as { status: string };
  assert.equal(row.status, 'DEGRADED');
  assert.ok(readServerEntry('dead-srv', p));
});

test('ServerRuntime.remove: disable tools+server, hapus yaml entry', async () => {
  const p = tmpYaml();
  const { db, runtime } = makeRuntime(p);
  await runtime.add({ id: 'gone-srv', url: 'http://127.0.0.1:1/mcp', enabled: false });
  db.prepare(
    `INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json, approved_hash, tier, is_enabled, status)
     VALUES ('gone-srv::t', 'gone-srv', 't', 'd', 'd', '{}', 'h', 0, 1, 'ACTIVE')`
  ).run();
  const res = await runtime.remove('gone-srv');
  assert.equal(res.removed, true);
  assert.equal(res.managed, true);
  assert.equal(readServerEntry('gone-srv', p), undefined);
  const srv = db.prepare('SELECT status FROM servers WHERE id=?').get('gone-srv') as { status: string };
  assert.equal(srv.status, 'DISABLED');
  const tool = db.prepare('SELECT status, is_enabled FROM tools WHERE id=?').get('gone-srv::t') as { status: string; is_enabled: number };
  assert.equal(tool.status, 'DISABLED');
  assert.equal(tool.is_enabled, 0);
});

test('ServerRuntime.update menolak server yang tidak ada', async () => {
  const { runtime } = makeRuntime(tmpYaml());
  await assert.rejects(() => runtime.update('nope', { url: 'http://a' }), /E_SERVER_NOT_FOUND/);
});

test('ServerRuntime: snapshot history + rollback mengembalikan entry terhapus', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-hist-'));
  const p = path.join(dir, 'servers.yaml');
  const h = path.join(dir, 'history');
  const { db, runtime } = makeRuntime(p);
  // makeRuntime tidak meneruskan historyDir — buat runtime baru dengan dep lengkap.
  void runtime;
  const connectors = new Map<string, UpstreamConnector>();
  const gw = new GatewayCore(db);
  const rt = new ServerRuntime({ db, gateway: gw, connectors, yamlPath: p, historyDir: h });

  await rt.add({ id: 'keep-srv', url: 'http://127.0.0.1:1/mcp', enabled: false });
  await rt.add({ id: 'victim-srv', url: 'http://127.0.0.1:1/mcp', enabled: false });
  await rt.remove('victim-srv');
  assert.equal(readServerEntry('victim-srv', p), undefined);

  const hist = rt.history();
  assert.ok(hist.length >= 2, `expected >=2 snapshots, got ${hist.length}`);
  // Snapshot terbaru = state sebelum remove (victim masih ada).
  const res = await rt.rollback(hist[0].file);
  assert.equal(readServerEntry('victim-srv', p)?.url, 'http://127.0.0.1:1/mcp');
  assert.ok(res.servers.some((s) => s.id === 'victim-srv'));
  const row = db.prepare('SELECT status FROM servers WHERE id=?').get('victim-srv') as { status: string };
  assert.equal(row.status, 'DISABLED'); // entry enabled:false -> DISABLED
});

test('ServerRuntime.list menggabungkan status DB + managed flag', async () => {
  const p = tmpYaml();
  const { db, runtime } = makeRuntime(p);
  await runtime.add({ id: 'l1', url: 'http://127.0.0.1:1/mcp', enabled: false });
  db.prepare(
    `INSERT INTO servers (id, display_name, transport, status) VALUES ('l2', 'two', 'stdio', 'ACTIVE')`
  ).run();
  const list = runtime.list();
  const l1 = list.find((s) => s.id === 'l1');
  const l2 = list.find((s) => s.id === 'l2');
  assert.equal(l1?.managed, true);
  assert.equal(l1?.status, 'DISABLED');
  assert.equal(l2?.managed, false);
});
