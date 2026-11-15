import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import {
  registerSkills,
  supabaseSkillExecutor,
  SKILLS_SERVER_ID,
  SUPABASE_SKILLS_SERVER_ID,
} from '../src/skills/registry.js';
import type { SupabaseSkillStore } from '../src/skills/supabaseStore.js';
import { assignSkillSlugs } from '../src/skills/supabaseSync.js';

function makeSkillDir(): { dir: string; skillId: string } {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-reg-'));
  const dir = path.join(base, 'hermes', 'skills', 'cat', 'demo');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'SKILL.md'),
    '---\nname: Demo Skill\ndescription: demo\n---\n# Demo\n\nbody\n'
  );
  return { dir: path.join(base, 'hermes', 'skills'), skillId: 'hermes:cat/demo' };
}

function toolRow(db: ReturnType<typeof initDatabase>, toolId: string) {
  return db.prepare('SELECT status, is_enabled FROM tools WHERE id = ?').get(toolId) as
    | { status: string; is_enabled: number }
    | undefined;
}

test('registerSkills: fetch katalog GAGAL -> tool supabase-skills lama TIDAK di-disable', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const { dir } = makeSkillDir();

  db.prepare(
    `INSERT INTO servers (id, display_name, transport, status) VALUES (?, 'x', 'remote', 'ACTIVE')`
  ).run(SUPABASE_SKILLS_SERVER_ID);
  // Seed: tool supabase-skills seolah pernah terdaftar ACTIVE.
  gateway.registerTool(
    SUPABASE_SKILLS_SERVER_ID,
    { name: 'lama', description: 'old', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );
  const store = {
    listSkills: async () => {
      throw new Error('supabase down');
    },
  } as unknown as SupabaseSkillStore;

  const res = await registerSkills(gateway, db, [dir], { supabaseStore: store });
  assert.equal(res.catalogOk, false);
  assert.equal(res.supabaseTools.length, 0);
  const row = toolRow(db, `${SUPABASE_SKILLS_SERVER_ID}::lama`);
  assert.ok(row, 'tool lama harus masih ada');
  assert.equal(row!.is_enabled, 1, 'fetch gagal != skill dihapus — tool tidak boleh disabled');
  assert.equal(row!.status, 'ACTIVE');
});

test('registerSkills: katalog valid -> tool supabase ACTIVE, skill lokal senyawa slug tersuppress', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const { dir, skillId } = makeSkillDir();
  const slug = assignSkillSlugs([{ skillId }]).get(skillId)!;

  db.prepare(
    `INSERT INTO servers (id, display_name, transport, status) VALUES (?, 'x', 'remote', 'ACTIVE')`
  ).run(SUPABASE_SKILLS_SERVER_ID);
  // Tool supabase-skills stale dari run sebelumnya -> harus disabled.
  gateway.registerTool(
    SUPABASE_SKILLS_SERVER_ID,
    { name: 'stale-tool', description: 'old', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );

  const store = {
    listSkills: async () => [
      {
        slug,
        name: 'Demo Skill',
        description: 'demo',
        source: 'hermes',
        version: 1,
        category_slug: 'cat',
        tags: [],
        content_hash: 'x',
        updated_at: 'now',
      },
    ],
    getSkillContent: async () => null,
    searchSkills: async () => [],
    upsertSkill: async () => ({ slug, version: 1, changed: true }),
    softDeleteSkills: async () => 0,
  } as unknown as SupabaseSkillStore;

  const res = await registerSkills(gateway, db, [dir], { supabaseStore: store });
  assert.equal(res.catalogOk, true);
  assert.equal(res.supabaseTools.length, 1);
  // Skill lokal dengan slug yang sama di katalog -> tidak daftar ulang lokal.
  const localRows = db
    .prepare(`SELECT COUNT(*) c FROM tools WHERE server_id = ? AND is_enabled = 1`)
    .get(SKILLS_SERVER_ID) as { c: number };
  assert.equal(localRows.c, 0, 'skill yang dilayani Supabase tidak boleh dobel daftar lokal');
  // Stale tool non-katalog -> disabled.
  const stale = toolRow(db, `${SUPABASE_SKILLS_SERVER_ID}::stale-tool`);
  assert.equal(stale!.is_enabled, 0);
  assert.equal(stale!.status, 'DISABLED');
  // Tool katalog -> ACTIVE.
  const canon = toolRow(db, `${SUPABASE_SKILLS_SERVER_ID}::${res.supabaseTools[0].toolName}`);
  assert.equal(canon!.status, 'ACTIVE');
  assert.equal(canon!.is_enabled, 1);
});

test('registerTool reviveDisabled: DISABLED + hash sama -> hidup kembali', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  db.prepare(
    `INSERT INTO servers (id, display_name, transport, status) VALUES ('srv', 'x', 'stdio', 'ACTIVE')`
  ).run();
  const def = { name: 'revive-me', description: 'd', inputSchema: {} };
  gateway.registerTool('srv', def, { tier: 0, autoApprove: true });
  db.prepare(`UPDATE tools SET is_enabled = 0, status = 'DISABLED' WHERE id = 'srv::revive-me'`).run();

  // Tanpa flag -> tetap DISABLED (perilaku lama, keputusan admin dihormati).
  gateway.registerTool('srv', def, { tier: 0, autoApprove: true });
  assert.equal(toolRow(db, 'srv::revive-me')!.status, 'DISABLED');

  // Dengan flag -> ACTIVE kembali.
  gateway.registerTool('srv', def, { tier: 0, autoApprove: true, reviveDisabled: true });
  const row = toolRow(db, 'srv::revive-me')!;
  assert.equal(row.status, 'ACTIVE');
  assert.equal(row.is_enabled, 1);
});

test('supabaseSkillExecutor: cache TTL — refetch setelah expired', async () => {
  let fetches = 0;
  const store = {
    getSkillContent: async () => {
      fetches++;
      return { version: 1, content_hash: 'h', content: `content-${fetches}`, frontmatter: {} };
    },
  } as unknown as SupabaseSkillStore;
  const tools = [{ serverId: SUPABASE_SKILLS_SERVER_ID, toolName: 'demo', slug: 'demo', name: 'D', description: '' }];
  const exec = supabaseSkillExecutor(store, tools, 30);

  assert.equal(await exec(SUPABASE_SKILLS_SERVER_ID, 'demo'), 'content-1');
  assert.equal(await exec(SUPABASE_SKILLS_SERVER_ID, 'demo'), 'content-1');
  assert.equal(fetches, 1, 'cache hit tidak boleh fetch ulang');
  await new Promise((r) => setTimeout(r, 50));
  assert.equal(await exec(SUPABASE_SKILLS_SERVER_ID, 'demo'), 'content-2');
  assert.equal(fetches, 2, 'setelah TTL harus fetch ulang');
});
