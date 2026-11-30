import test from 'node:test';
import assert from 'node:assert/strict';
import {
  EMBEDDING_DIM,
  MAX_EMBEDDING_TOKENS,
  RRF_K,
  EMBEDDER_CANDIDATES,
  SemanticNotImplementedError,
  OnnxEmbedder,
  SemanticIndex,
  buildDocumentText,
  buildQueryText,
  cosineSimilarity,
  decodeEmbedding,
  encodeEmbedding,
  reciprocalRankFusion,
  truncateToTokenBudget,
} from '../src/retrieval/semantic.js';

// ---------------------------------------------------------------------------
// RRF fusion — pure function, no model required
// ---------------------------------------------------------------------------

test('RRF: single list preserves ranking order with 1/(k+rank) scores', () => {
  const fused = reciprocalRankFusion([['a', 'b', 'c']]);
  assert.equal(fused.length, 3);
  assert.deepEqual(
    fused.map((f) => f.id),
    ['a', 'b', 'c'],
  );
  // score(rank1) = 1/(60+1)
  const expected = 1 / (RRF_K + 1);
  assert.ok(Math.abs(fused[0].rrfScore - expected) < 1e-12);
});

test('RRF: doc appearing in both lists outranks doc in only one', () => {
  const fused = reciprocalRankFusion([
    ['x', 'shared'],
    ['shared', 'y'],
  ]);
  assert.equal(fused[0].id, 'shared');
  const shared = fused.find((f) => f.id === 'shared')!;
  const expected = 1 / (RRF_K + 2) + 1 / (RRF_K + 1);
  assert.ok(Math.abs(shared.rrfScore - expected) < 1e-12);
});

test('RRF: k controls smoothing — smaller k amplifies top ranks more', () => {
  const lists = [['a', 'b']];
  const small = reciprocalRankFusion(lists, 10);
  const large = reciprocalRankFusion(lists, 100);
  // With smaller k, rank-1 advantage over rank-2 is larger.
  const gapSmall = small[0].rrfScore - small[1].rrfScore;
  const gapLarge = large[0].rrfScore - large[1].rrfScore;
  assert.ok(gapSmall > gapLarge);
});

test('RRF: empty and missing lists contribute nothing', () => {
  const fused = reciprocalRankFusion([[], ['only']]);
  assert.equal(fused.length, 1);
  assert.equal(fused[0].id, 'only');
});

test('RRF: all-empty input returns empty array', () => {
  assert.deepEqual(reciprocalRankFusion([[], []]), []);
});

test('RRF: per-list weights scale contributions', () => {
  const fused = reciprocalRankFusion([['a'], ['b']], RRF_K, [2, 1]);
  assert.equal(fused[0].id, 'a'); // weight 2 beats weight 1 at same rank
  assert.ok(fused[0].rrfScore > fused[1].rrfScore);
});

test('RRF: weights length mismatch throws', () => {
  assert.throws(() => reciprocalRankFusion([['a'], ['b']], RRF_K, [1]));
});

test('RRF: k <= 0 throws', () => {
  assert.throws(() => reciprocalRankFusion([['a']], 0));
});

test('RRF: score ties break deterministically by id', () => {
  const fused = reciprocalRankFusion([['z'], ['a']]);
  // Both score 1/(k+1) — tie → sorted by id ascending.
  assert.deepEqual(
    fused.map((f) => f.id),
    ['a', 'z'],
  );
});

// ---------------------------------------------------------------------------
// Cosine similarity
// ---------------------------------------------------------------------------

test('cosineSimilarity: identical vectors = 1, orthogonal = 0', () => {
  const v = new Float32Array([1, 0, 0]);
  const same = new Float32Array([2, 0, 0]);
  const orth = new Float32Array([0, 1, 0]);
  assert.ok(Math.abs(cosineSimilarity(v, same) - 1) < 1e-6);
  assert.equal(cosineSimilarity(v, orth), 0);
});

test('cosineSimilarity: dimension mismatch throws', () => {
  assert.throws(() => cosineSimilarity(new Float32Array(3), new Float32Array(4)));
});

// ---------------------------------------------------------------------------
// BLOB codec (tools.embedding / skills.embedding)
// ---------------------------------------------------------------------------

test('embedding codec: Float32Array round-trips through Buffer', () => {
  const vec = new Float32Array(EMBEDDING_DIM);
  for (let i = 0; i < EMBEDDING_DIM; i++) vec[i] = i / EMBEDDING_DIM;
  const blob = encodeEmbedding(vec);
  assert.equal(blob.byteLength, EMBEDDING_DIM * 4);
  const back = decodeEmbedding(blob);
  assert.equal(back.length, EMBEDDING_DIM);
  assert.deepEqual([...back], [...vec]);
});

test('embedding codec: rejects wrong dimension and non-multiple-of-4 blobs', () => {
  assert.throws(() => encodeEmbedding(new Float32Array(10)));
  assert.throws(() => decodeEmbedding(Buffer.alloc(EMBEDDING_DIM * 4 + 1)));
  assert.throws(() => decodeEmbedding(Buffer.alloc(8))); // 2 dims ≠ 384
});

// ---------------------------------------------------------------------------
// Embedder candidate config & text builders
// ---------------------------------------------------------------------------

test('embedder candidates: both are 384-dim, 512-token, INT8', () => {
  for (const c of Object.values(EMBEDDER_CANDIDATES)) {
    assert.equal(c.dim, 384);
    assert.equal(c.maxTokens, MAX_EMBEDDING_TOKENS);
    assert.equal(c.requireInt8, true);
  }
});

test('e5 candidate applies query:/passage: prefixes; MiniLM does not', () => {
  const e5 = EMBEDDER_CANDIDATES['intfloat/multilingual-e5-small'];
  const mini = EMBEDDER_CANDIDATES['Xenova/paraphrase-multilingual-MiniLM-L12-v2'];
  assert.equal(buildQueryText('cari cuaca', e5), 'query: cari cuaca');
  assert.equal(buildDocumentText('get_weather', 'Ambil ramalan cuaca.', e5), 'passage: get_weather: Ambil ramalan cuaca.');
  assert.equal(buildQueryText('cari cuaca', mini), 'cari cuaca');
  assert.equal(buildDocumentText('get_weather', 'Ambil ramalan cuaca.', mini), 'get_weather: Ambil ramalan cuaca.');
});

test('truncateToTokenBudget caps character length', () => {
  assert.equal(truncateToTokenBudget('abc', 10), 'abc');
  assert.equal(truncateToTokenBudget('abcdefghij', 5), 'abcde');
});

// ---------------------------------------------------------------------------
// Stubs — model-dependent paths must fail loudly, not silently
// ---------------------------------------------------------------------------

test('OnnxEmbedder: unknown candidate throws SemanticNotImplementedError', () => {
  assert.throws(
    () => new OnnxEmbedder('nonexistent/model' as never),
    SemanticNotImplementedError,
  );
});

test('OnnxEmbedder: embedQuery/embedDocument stub until Sprint 0 decision', async () => {
  const e = new OnnxEmbedder();
  await assert.rejects(() => e.embedQuery('halo'), SemanticNotImplementedError);
  await assert.rejects(() => e.embedDocument('doc'), SemanticNotImplementedError);
});

test('SemanticIndex: rejects wrong-dimension upserts', () => {
  const idx = new SemanticIndex();
  assert.throws(() => idx.upsert('bad', new Float32Array(10)));
  idx.upsert('ok', new Float32Array(EMBEDDING_DIM));
});
