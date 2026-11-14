/**
 * Sprint 2 skeleton — Semantic embedding arm + RRF fusion.
 *
 * See docs/SPRINT2_EMBEDDINGS_RRF.md for the full plan.
 * Pure functions (RRF, cosine, BLOB codec, text builders) are implemented and
 * unit-testable WITHOUT any model. The ONNX embedder is a lazy stub until the
 * Sprint 0 winner embedder is chosen and `@huggingface/transformers` is added.
 */

import type { Database } from 'better-sqlite3';

// ---------------------------------------------------------------------------
// Embedder candidates (spec §2.7 — decided empirically, not by guess)
// ---------------------------------------------------------------------------

export const EMBEDDING_DIM = 384;
export const MAX_EMBEDDING_TOKENS = 512;

export interface EmbedderCandidate {
  modelId: string;
  dim: number;
  maxTokens: number;
  /** E5-family models require asymmetric prefixes; MiniLM uses none. */
  queryPrefix: string;
  passagePrefix: string;
  /** Whether ONNX weights must be quantized to INT8 to hit latency/RAM budget. */
  requireInt8: boolean;
}

export const EMBEDDER_CANDIDATES: Record<string, EmbedderCandidate> = {
  'Xenova/paraphrase-multilingual-MiniLM-L12-v2': {
    modelId: 'Xenova/paraphrase-multilingual-MiniLM-L12-v2',
    dim: EMBEDDING_DIM,
    maxTokens: MAX_EMBEDDING_TOKENS,
    queryPrefix: '',
    passagePrefix: '',
    requireInt8: true,
  },
  'intfloat/multilingual-e5-small': {
    modelId: 'intfloat/multilingual-e5-small',
    dim: EMBEDDING_DIM,
    maxTokens: MAX_EMBEDDING_TOKENS,
    queryPrefix: 'query: ',
    passagePrefix: 'passage: ',
    requireInt8: true,
  },
};

// ---------------------------------------------------------------------------
// RRF fusion — pure, no model required (Cormack et al. 2009)
// score(d) = Σ_lists weight_list / (k + rank_list(d)), rank is 1-based.
// ---------------------------------------------------------------------------

export const RRF_K = 60; // canonical default; spec does not fix k — documented choice.

export interface RankedId {
  id: string;
}

export interface FusedResult {
  id: string;
  rrfScore: number;
}

/**
 * Fuse multiple ranked lists of document ids into a single RRF ranking.
 *
 * @param rankings  One array of ids per arm, ordered best-first (rank 1 first).
 * @param k         RRF smoothing constant (default RRF_K = 60).
 * @param weights   Optional per-list weights (default all 1.0). Length must
 *                  match `rankings` when provided.
 * @returns         Fused results sorted by descending rrfScore; ties broken by
 *                  id for deterministic output.
 */
export function reciprocalRankFusion(
  rankings: readonly (readonly string[])[],
  k: number = RRF_K,
  weights?: readonly number[],
): FusedResult[] {
  if (k <= 0) {
    throw new Error('reciprocalRankFusion: k must be > 0');
  }
  if (weights && weights.length !== rankings.length) {
    throw new Error('reciprocalRankFusion: weights length must match rankings length');
  }

  const scores = new Map<string, number>();

  rankings.forEach((list, listIdx) => {
    const w = weights ? weights[listIdx] : 1.0;
    if (w === 0) return;
    list.forEach((id, idx) => {
      const rank = idx + 1; // 1-based
      const contribution = w / (k + rank);
      scores.set(id, (scores.get(id) ?? 0) + contribution);
    });
  });

  return [...scores.entries()]
    .map(([id, rrfScore]) => ({ id, rrfScore }))
    .sort((a, b) => {
      if (b.rrfScore !== a.rrfScore) return b.rrfScore - a.rrfScore;
      return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
    });
}

// ---------------------------------------------------------------------------
// Cosine similarity over Float32 vectors
// ---------------------------------------------------------------------------

export function cosineSimilarity(a: Float32Array, b: Float32Array): number {
  if (a.length !== b.length) {
    throw new Error(
      `cosineSimilarity: dimension mismatch (${a.length} vs ${b.length})`,
    );
  }
  let dot = 0;
  let normA = 0;
  let normB = 0;
  for (let i = 0; i < a.length; i++) {
    dot += a[i] * b[i];
    normA += a[i] * a[i];
    normB += b[i] * b[i];
  }
  if (normA === 0 || normB === 0) return 0;
  return dot / (Math.sqrt(normA) * Math.sqrt(normB));
}

// ---------------------------------------------------------------------------
// BLOB codec — Float32Array <-> Buffer (little-endian, 4 bytes/dim)
// ---------------------------------------------------------------------------

export function encodeEmbedding(vec: Float32Array): Buffer {
  if (vec.length !== EMBEDDING_DIM) {
    throw new Error(
      `encodeEmbedding: expected ${EMBEDDING_DIM} dims, got ${vec.length}`,
    );
  }
  return Buffer.from(vec.buffer, vec.byteOffset, vec.byteLength);
}

export function decodeEmbedding(
  blob: Buffer | Uint8Array,
  expectedDim: number = EMBEDDING_DIM,
): Float32Array {
  if (blob.byteLength % 4 !== 0) {
    throw new Error('decodeEmbedding: blob size is not a multiple of 4 bytes');
  }
  const buf = Buffer.isBuffer(blob) ? blob : Buffer.from(blob);
  const dim = buf.byteLength / 4;
  if (dim !== expectedDim) {
    throw new Error(
      `decodeEmbedding: expected ${expectedDim} dims (${expectedDim * 4} bytes), got ${dim}`,
    );
  }
  // Copy into a fresh ArrayBuffer so the result is not aliased to the blob.
  const copy = new ArrayBuffer(buf.byteLength);
  new Uint8Array(copy).set(buf);
  return new Float32Array(copy);
}

// ---------------------------------------------------------------------------
// Document/query text builders — single place for per-model prefix logic
// ---------------------------------------------------------------------------

/** Index-side document text: "name: description_compact" (spec §2.6). */
export function buildDocumentText(
  name: string,
  descriptionCompact: string,
  candidate: EmbedderCandidate,
): string {
  const base = `${name}: ${descriptionCompact}`.trim();
  return `${candidate.passagePrefix}${base}`;
}

/** Query-side text; E5 requires the "query: " prefix. */
export function buildQueryText(query: string, candidate: EmbedderCandidate): string {
  return `${candidate.queryPrefix}${query}`.trimStart();
}

/**
 * Coarse character-level guard so obviously over-long inputs are truncated
 * before tokenization. Real enforcement is at subword-token level inside the
 * embedder (512 hard limit, spec §2.6).
 */
export function truncateToTokenBudget(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  return text.slice(0, maxChars);
}

// ---------------------------------------------------------------------------
// Embedder interface + lazy ONNX stub
// ---------------------------------------------------------------------------

export interface Embedder {
  readonly modelId: string;
  readonly dim: number;
  embedQuery(text: string): Promise<Float32Array>;
  embedDocument(text: string): Promise<Float32Array>;
}

export class SemanticNotImplementedError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'SemanticNotImplementedError';
  }
}

/**
 * ONNX embedder via @huggingface/transformers. STUB: the dependency is loaded
 * lazily (dynamic import) so `tsc` and unit tests work without it installed.
 * Wire-up happens after Sprint 0 picks the winning candidate.
 */
export class OnnxEmbedder implements Embedder {
  readonly modelId: string;
  readonly dim: number;
  private readonly candidate: EmbedderCandidate;

  constructor(candidateId: keyof typeof EMBEDDER_CANDIDATES = 'Xenova/paraphrase-multilingual-MiniLM-L12-v2') {
    const candidate = EMBEDDER_CANDIDATES[candidateId];
    if (!candidate) {
      throw new SemanticNotImplementedError(`Unknown embedder candidate: ${String(candidateId)}`);
    }
    this.candidate = candidate;
    this.modelId = candidate.modelId;
    this.dim = candidate.dim;
  }

  private async load(): Promise<never> {
    throw new SemanticNotImplementedError(
      'OnnxEmbedder.load: @huggingface/transformers not wired yet — pending Sprint 0 embedder decision (see docs/SPRINT2_EMBEDDINGS_RRF.md)',
    );
  }

  async embedQuery(_text: string): Promise<Float32Array> {
    await this.load();
    throw new SemanticNotImplementedError('unreachable');
  }

  async embedDocument(_text: string): Promise<Float32Array> {
    await this.load();
    throw new SemanticNotImplementedError('unreachable');
  }
}

// ---------------------------------------------------------------------------
// Semantic index over tools.embedding BLOB — brute-force cosine
// (~300-500 docs × 384 dims is trivially within the 40 ms p95 budget).
// ---------------------------------------------------------------------------

export class SemanticIndex {
  private readonly vectors = new Map<string, Float32Array>();
  private readonly candidate: EmbedderCandidate;

  constructor(candidateId: keyof typeof EMBEDDER_CANDIDATES = 'Xenova/paraphrase-multilingual-MiniLM-L12-v2') {
    const c = EMBEDDER_CANDIDATES[candidateId];
    if (!c) throw new SemanticNotImplementedError(`Unknown embedder candidate: ${String(candidateId)}`);
    this.candidate = c;
  }

  public upsert(id: string, embedding: Float32Array): void {
    if (embedding.length !== this.candidate.dim) {
      throw new Error(
        `SemanticIndex.upsert: expected ${this.candidate.dim} dims, got ${embedding.length} for ${id}`,
      );
    }
    this.vectors.set(id, embedding);
  }

  public loadFromDb(db: Database, table: 'tools' | 'skills' = 'tools'): number {
    const rows = db
      .prepare(`SELECT id, embedding FROM ${table} WHERE embedding IS NOT NULL`)
      .all() as Array<{ id: string; embedding: Buffer }>;
    let loaded = 0;
    for (const row of rows) {
      try {
        this.upsert(row.id, decodeEmbedding(row.embedding, this.candidate.dim));
        loaded++;
      } catch {
        // Skip blobs written by a different embedder model — do not silently mix spaces.
      }
    }
    return loaded;
  }

  /** Returns ids ranked by cosine similarity, best-first. */
  public search(queryVec: Float32Array, limit: number = 20): string[] {
    const scored: Array<{ id: string; sim: number }> = [];
    for (const [id, vec] of this.vectors) {
      scored.push({ id, sim: cosineSimilarity(queryVec, vec) });
    }
    scored.sort((a, b) => {
      if (b.sim !== a.sim) return b.sim - a.sim;
      return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
    });
    return scored.slice(0, limit).map((s) => s.id);
  }
}
