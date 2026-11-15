import test from 'node:test';
import assert from 'node:assert/strict';
import { SupabaseSkillStore, createSupabaseSkillStore } from '../src/skills/supabaseStore.js';
import { computeContentHash } from '../src/skills/supabaseSync.js';

type Runner = (query: string) => Promise<string>;

/** Runner palsu: merekam semua query SQL dan mengembalikan respons canned. */
function fakeRunner(respond: (query: string) => string): { runner: Runner; queries: string[] } {
  const queries: string[] = [];
  const runner: Runner = async (query: string) => {
    queries.push(query);
    return respond(query);
  };
  return { runner, queries };
}

/** Input upsertSkill — field pastinya longgar (kontrak belum fix), kirim semua kandidat. */
function upsertInput(overrides: Record<string, unknown> = {}): any {
  const content = '# Test Skill\n\nBody.';
  const input: any = {
    slug: 'test-skill',
    name: 'Test Skill',
    description: 'A test skill',
    content,
    markdown: content,
    source: 'hermes',
    categorySlug: 'general',
    tags: ['alpha', 'beta'],
    frontmatter: { name: 'Test Skill' },
    ...overrides,
  };
  // kontrak UpsertSkillInput punya contentHash; hitung dari content final
  input.contentHash =
    overrides.contentHash ?? computeContentHash(String(input.content ?? content));
  return input;
}

test('SupabaseSkillStore.listSkills: parse array JSON dari runner menjadi rows', async () => {
  const rows = [
    { id: 1, slug: 'alpha', name: 'Alpha', version: 2 },
    { id: 2, slug: 'beta', name: 'Beta', version: 1 },
  ];
  const { runner, queries } = fakeRunner(() => JSON.stringify(rows));
  const store = new SupabaseSkillStore(runner);
  const result = await store.listSkills();
  assert.equal(queries.length, 1);
  assert.ok(queries[0].length > 0, 'runner harus menerima query SQL');
  assert.equal(result.length, 2);
  assert.equal(result[0].slug, 'alpha');
  assert.equal(result[1].name, 'Beta');
});

test('SupabaseSkillStore.getSkillContent: array kosong -> null', async () => {
  const { runner } = fakeRunner(() => '[]');
  const store = new SupabaseSkillStore(runner);
  const content = await store.getSkillContent('tidak-ada');
  assert.equal(content, null);
});

test('SupabaseSkillStore.searchSkills: nilai parameter masuk ke query SQL', async () => {
  const { runner, queries } = fakeRunner(() => '[]');
  const store = new SupabaseSkillStore(runner);
  await store.searchSkills({ query: 'omnigate-q-xyz-123', categorySlug: 'cat-abc', limit: 5 } as any);
  assert.ok(queries.length >= 1, 'searchSkills harus menjalankan query');
  assert.ok(
    queries.some((q) => q.includes('omnigate-q-xyz-123')),
    `nilai query harus ter-interpolasi ke SQL, dapat: ${queries[0]}`
  );
});

test('SupabaseSkillStore.upsertSkill: content_hash sama -> changed:false, tanpa INSERT', async () => {
  const input = upsertInput();
  const hash = input.contentHash;
  const existing = [
    {
      id: 9,
      slug: 'test-skill',
      name: 'Test Skill',
      version: 3,
      content_hash: hash,
      status: 'PUBLISHED',
    },
  ];
  const { runner, queries } = fakeRunner(() => JSON.stringify(existing));
  const store = new SupabaseSkillStore(runner);
  const result = await store.upsertSkill(input);
  assert.equal(result.changed, false);
  assert.equal(result.slug, 'test-skill');
  assert.ok(
    !queries.some((q) => /insert\s+into/i.test(q)),
    `tidak boleh ada INSERT saat hash sama, queries: ${queries.join(' | ')}`
  );
});

test('SupabaseSkillStore.upsertSkill: hash beda -> INSERT INTO skills.skill_versions, versi naik', async () => {
  const existing = [
    {
      id: 9,
      slug: 'test-skill',
      name: 'Test Skill',
      version: 2,
      content_hash: 'hash-lama-yang-pasti-beda',
      status: 'PUBLISHED',
    },
  ];
  const { runner, queries } = fakeRunner(() => JSON.stringify(existing));
  const store = new SupabaseSkillStore(runner);
  const result = await store.upsertSkill(upsertInput());
  assert.equal(result.changed, true);
  const insertQ = queries.find((q) => /insert\s+into\s+skills\.skill_versions/i.test(q));
  assert.ok(insertQ, `harus ada INSERT INTO skills.skill_versions, queries: ${queries.join(' | ')}`);
  assert.equal(result.version, 3, 'versi harus increment dari 2 -> 3');
});

test('SupabaseSkillStore.upsertSkill: nama dengan kutip -> escape SQL benar', async () => {
  const existing = [
    {
      id: 9,
      slug: 'obrien',
      name: "O'Brien Skill",
      version: 1,
      content_hash: 'beda',
      status: 'PUBLISHED',
    },
  ];
  const { runner, queries } = fakeRunner(() => JSON.stringify(existing));
  const store = new SupabaseSkillStore(runner);
  await store.upsertSkill(upsertInput({ slug: 'obrien', name: "O'Brien Skill" }));
  const all = queries.join('\n');
  assert.ok(
    all.includes("O''Brien"),
    `kutip tunggal harus di-escape jadi '' (SQL standard), dapat: ${all}`
  );
});

test('SupabaseSkillStore.upsertSkill: hash sama tapi versi hilang -> heal INSERT skill_versions', async () => {
  const input = upsertInput();
  const existing = [
    { id: 'uuid-9', slug: 'test-skill', name: 'Test Skill', version: 3, content_hash: input.contentHash },
  ];
  // SELECT skills -> existing; SELECT skill_versions (heal check) -> kosong;
  // INSERT/UPDATE lain -> '[]'.
  const { runner, queries } = fakeRunner((q) =>
    /from\s+skills\.skill_versions/i.test(q) && /select/i.test(q) ? '[]' : JSON.stringify(existing)
  );
  const store = new SupabaseSkillStore(runner);
  const result = await store.upsertSkill(input);
  assert.equal(result.changed, false);
  assert.equal(result.version, 3);
  const healInsert = queries.find((q) => /insert\s+into\s+skills\.skill_versions/i.test(q));
  assert.ok(healInsert, `harus heal INSERT versi yang hilang, queries: ${queries.join(' | ')}`);
});

test('createSupabaseSkillStore(null) -> throw error deskriptif', () => {
  assert.throws(
    () => createSupabaseSkillStore(null as any),
    /connector|supabase|required|missing/i
  );
});

test('createSupabaseSkillStore(connector): callTool {text,isError} -> store berfungsi', async () => {
  const calls: unknown[] = [];
  const connector = {
    callTool: async (...args: unknown[]) => {
      calls.push(args);
      return { text: '[]', isError: false };
    },
  };
  const store = createSupabaseSkillStore(connector as any);
  const rows = await store.listSkills();
  assert.deepEqual(rows, []);
  assert.ok(calls.length > 0, 'connector.callTool harus dipanggil');
});

test('runner mengembalikan isError -> method store reject dengan pesan error', async () => {
  const runner = (async () => ({
    text: 'relation "skills.skills" does not exist',
    isError: true,
  })) as unknown as Runner;
  const store = new SupabaseSkillStore(runner);
  await assert.rejects(
    () => store.listSkills(),
    /does not exist|error|failed/i
  );
});
