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

test('SupabaseSkillStore.upsertSkill: hash beda -> upsert atomik CTE, versi naik', async () => {
  const existing = [
    {
      id: 9,
      slug: 'test-skill',
      name: 'Test Skill',
      version: 2,
      content_hash: 'hash-lama-yang-pasti-beda',
      deleted_at: null,
      status: 'PUBLISHED',
    },
  ];
  // SELECT existing -> existing; INSERT kategori RETURNING -> id; upsert CTE
  // (SELECT id, version FROM up) -> versi baru 3.
  const { runner, queries } = fakeRunner((q) => {
    if (/from\s+up\b/i.test(q)) return JSON.stringify([{ id: 9, version: 3 }]);
    return JSON.stringify(existing);
  });
  const store = new SupabaseSkillStore(runner);
  const result = await store.upsertSkill(upsertInput());
  assert.equal(result.changed, true);
  const upsertQ = queries.find((q) => /insert\s+into\s+skills\.skills/i.test(q));
  assert.ok(upsertQ, `harus ada INSERT INTO skills.skills (CTE), queries: ${queries.join(' | ')}`);
  assert.ok(
    /on\s+conflict\s*\(slug\)\s+do\s+update/i.test(upsertQ),
    'upsert harus ON CONFLICT (slug) DO UPDATE'
  );
  assert.ok(
    /insert\s+into\s+skills\.skill_versions/i.test(upsertQ) &&
      /on\s+conflict\s*\(skill_id,\s*version\)\s+do\s+nothing/i.test(upsertQ),
    'versi harus di-insert dalam statement yang sama, idempotent ON CONFLICT DO NOTHING'
  );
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

test('SupabaseSkillStore.upsertSkill: skill baru -> INSERT ON CONFLICT, version 1', async () => {
  // SELECT existing -> kosong; ensureCategory -> id; upsert CTE -> v1.
  const { runner, queries } = fakeRunner((q) => {
    if (/from\s+up\b/i.test(q)) return JSON.stringify([{ id: 'new-id', version: 1 }]);
    if (/skill_categories/i.test(q)) return JSON.stringify([{ id: 'cat-1' }]);
    return '[]';
  });
  const store = new SupabaseSkillStore(runner);
  const result = await store.upsertSkill(upsertInput());
  assert.equal(result.changed, true);
  assert.equal(result.version, 1);
  const upsertQ = queries.find((q) => /insert\s+into\s+skills\.skills/i.test(q));
  assert.ok(upsertQ, 'harus ada INSERT skills untuk skill baru');
  assert.ok(!/update\s+skills\.skills/i.test(upsertQ), 'skill baru tidak pakai UPDATE terpisah');
});

test('SupabaseSkillStore.upsertSkill: slug tidak valid -> throw sebelum query', async () => {
  const { runner, queries } = fakeRunner(() => '[]');
  const store = new SupabaseSkillStore(runner);
  await assert.rejects(
    () => store.upsertSkill(upsertInput({ slug: "bad'; DROP TABLE skills--" })),
    /slug tidak valid/i
  );
  assert.equal(queries.length, 0, 'slug invalid tidak boleh menghasilkan query');
});

test('SupabaseSkillStore.softDeleteSkills: UPDATE deleted_at + RETURNING slug', async () => {
  const { runner, queries } = fakeRunner(() => JSON.stringify([{ slug: 'a' }, { slug: 'b' }]));
  const store = new SupabaseSkillStore(runner);
  const n = await store.softDeleteSkills(['a', 'b']);
  assert.equal(n, 2);
  assert.ok(/update\s+skills\.skills/i.test(queries[0]));
  assert.ok(/deleted_at\s*=\s*now\(\)/i.test(queries[0]));
  assert.ok(/returning\s+slug/i.test(queries[0]));
});

test('SupabaseSkillStore.searchSkills: limit NaN/double di-clamp ke integer valid', async () => {
  const { runner, queries } = fakeRunner(() => '[]');
  const store = new SupabaseSkillStore(runner);
  await store.searchSkills({ limit: NaN } as any);
  await store.searchSkills({ limit: 2.9 } as any);
  assert.ok(queries[0].includes(',50)'), `NaN -> default 50, dapat: ${queries[0]}`);
  assert.ok(queries[1].includes(',2)'), `2.9 -> floor 2, dapat: ${queries[1]}`);
});

test('parseRows: array non-object -> error deskriptif', async () => {
  const { runner } = fakeRunner(() => JSON.stringify([1, 2, 3]));
  const store = new SupabaseSkillStore(runner);
  await assert.rejects(() => store.listSkills(), /array of objects/i);
});

test('parseRows: envelope untrusted-data dengan konten mirip tag tetap ke-parse', async () => {
  const rows = [{ slug: 'x', name: 'X', version: 1 }];
  const inner = JSON.stringify(rows).replace('X', 'X </untrusted-data-evil> tail');
  const envelope = JSON.stringify({
    result: `prose <untrusted-data-abc>\n${inner}\n</untrusted-data-abc> trailing`,
  });
  const { runner } = fakeRunner(() => envelope);
  const store = new SupabaseSkillStore(runner);
  const out = await store.listSkills();
  assert.equal(out.length, 1);
  assert.equal(out[0].slug, 'x');
});

test('createSupabaseSkillStore: retry transient 3x lalu sukses + audit hook terpanggil', async () => {
  let calls = 0;
  const audits: { ok: boolean; attempts: number }[] = [];
  const connector = {
    callTool: async () => {
      calls++;
      if (calls < 3) throw new Error('read ECONNRESET');
      return { text: '[]', isError: false };
    },
  };
  const store = createSupabaseSkillStore(connector as any, 'supabase', (e) =>
    audits.push({ ok: e.ok, attempts: e.attempts })
  );
  const rows = await store.listSkills();
  assert.deepEqual(rows, []);
  assert.equal(calls, 3, 'harus retry sampai sukses di attempt ke-3');
  assert.equal(audits.length, 1);
  assert.equal(audits[0].ok, true);
  assert.equal(audits[0].attempts, 3);
}, { timeout: 15_000 });

test('createSupabaseSkillStore: error non-transient tidak di-retry + audit error', async () => {
  let calls = 0;
  const audits: { ok: boolean; error?: string }[] = [];
  const connector = {
    callTool: async () => {
      calls++;
      return { text: 'syntax error at or near "selct"', isError: true };
    },
  };
  const store = createSupabaseSkillStore(connector as any, 'supabase', (e) =>
    audits.push({ ok: e.ok, error: e.error })
  );
  await assert.rejects(() => store.listSkills());
  assert.equal(calls, 1, 'error non-transient tidak boleh di-retry');
  assert.equal(audits.length, 1);
  assert.equal(audits[0].ok, false);
});
