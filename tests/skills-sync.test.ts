import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { scanSkills } from '../src/skills/registry.js';
import {
  computeContentHash,
  deriveSkillMeta,
  syncSkillsToSupabase,
} from '../src/skills/supabaseSync.js';

test('computeContentHash: vektor sha256 yang diketahui', () => {
  assert.equal(
    computeContentHash('abc'),
    'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
  );
  // string kosong -> e3b0c442... (sha256 of empty)
  assert.equal(
    computeContentHash(''),
    'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855'
  );
});

test('deriveSkillMeta: parse skillId hermes + konten SKILL.md -> slug/source/category/tags', () => {
  // deriveSkillMeta membaca frontmatter dari `content` (bukan field `frontmatter`)
  const content = [
    '---',
    'name: PDF Extractor',
    'description: Extract PDF files',
    'tags:',
    '  - alpha',
    '  - beta',
    '---',
    '# PDF Extractor',
    '',
    'Body.',
  ].join('\n');
  const entry = {
    serverId: 'local-skills',
    toolName: 'pdf-extractor',
    skillId: 'hermes:category/sub/name',
    filePath: '/tmp/skills/category/sub/name/SKILL.md',
    name: 'PDF Extractor',
    description: 'Extract PDFs',
    content,
  } as any;
  const meta = deriveSkillMeta(entry);
  assert.equal(meta.source, 'hermes');
  assert.equal(meta.categorySlug, 'category');
  // slug = slugify(skillId) -> 'hermes-category-sub-name'
  assert.equal(meta.slug, 'hermes-category-sub-name');
  assert.ok(Array.isArray(meta.tags), 'tags harus array');
  assert.ok(meta.tags.includes('alpha') && meta.tags.includes('beta'),
    `tags harus berisi alpha+beta, dapat: ${JSON.stringify(meta.tags)}`);
  assert.equal(meta.frontmatter.name, 'PDF Extractor');
});

/** Store in-memory meniru kontrak upsertSkill SupabaseSkillStore. */
function fakeStore(failMarker?: string) {
  const byKey = new Map<string, { version: number; hash: string }>();
  const calls: any[] = [];
  const store = {
    calls,
    ensureCategory: async () => 'cat-row-id',
    listSkills: async () => [] as any[],
    getSkillContent: async () => null,
    searchSkills: async () => [] as any[],
    upsertSkill: async (input: any) => {
      calls.push(input);
      const blob = JSON.stringify(input);
      if (failMarker && blob.includes(failMarker)) {
        throw new Error(`simulated failure for ${failMarker}`);
      }
      // slug bisa datang dari field mana pun; fallback ke filePath/isi agar unik
      const key = String(input.slug ?? input.filePath ?? input.name ?? blob.slice(0, 80));
      const content = String(
        input.content ?? input.markdown ?? input.body ?? input.text ?? blob
      );
      const hash = computeContentHash(content);
      const prev = byKey.get(key);
      if (prev && prev.hash === hash) {
        return { slug: input.slug ?? key, version: prev.version, changed: false };
      }
      const version = (prev?.version ?? 0) + 1;
      byKey.set(key, { version, hash });
      return { slug: input.slug ?? key, version, changed: true };
    },
  };
  return store;
}

function writeSkill(root: string, rel: string, name: string, body: string) {
  const dir = path.join(root, rel);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'SKILL.md'),
    `---\nname: ${name}\ndescription: ${name} desc\n---\n# ${name}\n\n${body}\n`
  );
  return path.join(dir, 'SKILL.md');
}

function makeSkillsDir(): { skillsDir: string; files: Record<string, string> } {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-sync-'));
  // parent 'hermes' supaya scanSkills memberi source='hermes'
  const skillsDir = path.join(base, 'hermes', 'skills');
  fs.mkdirSync(skillsDir, { recursive: true });
  const files: Record<string, string> = {};
  files.one = writeSkill(skillsDir, 'cat-a/skill-one', 'Skill One', 'body v1');
  files.two = writeSkill(skillsDir, 'cat-b/skill-two', 'Skill Two', 'body v1');
  return { skillsDir, files };
}

test('syncSkillsToSupabase: run pertama created, run kedua unchanged, ubah file -> updated', async () => {
  const { skillsDir, files } = makeSkillsDir();
  const skills = scanSkills([skillsDir]);
  assert.equal(skills.length, 2, 'harus menemukan 2 SKILL.md');

  const store = fakeStore();

  const r1 = await syncSkillsToSupabase(skills, store as any);
  assert.equal(r1.scanned, 2);
  assert.equal(r1.created, 2, `run 1 harus created=2, dapat: ${JSON.stringify(r1)}`);
  assert.equal(r1.failed.length, 0);

  const r2 = await syncSkillsToSupabase(skills, store as any);
  assert.equal(r2.created, 0);
  assert.equal(r2.updated, 0);
  assert.equal(r2.unchanged, 2, `run 2 harus unchanged=2, dapat: ${JSON.stringify(r2)}`);
  assert.equal(r2.failed.length, 0);

  // ubah satu file -> konten berubah -> updated=1, sisanya unchanged
  fs.writeFileSync(files.one, fs.readFileSync(files.one, 'utf8') + '\nextra line v2\n');
  const skills2 = scanSkills([skillsDir]);
  const r3 = await syncSkillsToSupabase(skills2, store as any);
  assert.equal(r3.updated, 1, `run 3 harus updated=1, dapat: ${JSON.stringify(r3)}`);
  assert.equal(r3.unchanged, 1);
  assert.equal(r3.created, 0);
  assert.equal(r3.failed.length, 0);
});

test('syncSkillsToSupabase: kegagalan per-skill masuk failed[], skill lain tetap diproses', async () => {
  const { skillsDir, files } = makeSkillsDir();
  // tandai skill 'one' agar store melempar error untuknya
  fs.writeFileSync(files.one, fs.readFileSync(files.one, 'utf8') + '\nFAILME-MARKER\n');
  const skills = scanSkills([skillsDir]);

  const store = fakeStore('FAILME-MARKER');
  const result = await syncSkillsToSupabase(skills, store as any);

  assert.equal(result.scanned, 2);
  assert.equal(result.failed.length, 1, `harus ada 1 kegagalan, dapat: ${JSON.stringify(result)}`);
  assert.ok(result.failed[0].slug, 'failed[] harus punya slug');
  assert.ok(result.failed[0].error, 'failed[] harus punya error');
  // skill 'two' tetap berhasil dibuat
  assert.equal(result.created, 1, `skill sehat harus tetap created, dapat: ${JSON.stringify(result)}`);
});
