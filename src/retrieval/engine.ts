import MiniSearch from 'minisearch';

export interface SearchableItem {
  id: string; // 'server_id::tool_name'
  name: string;
  server_id: string;
  description: string;
  compact: string;
  tier: number;
}

export interface RetrievalResult {
  id: string;
  name: string;
  server_id: string;
  compact: string;
  tier: number;
  score: number;
}

export interface RetrievalEngineConfig {
  /**
   * Absolute relevance floor: results scoring below this value are dropped.
   * MiniSearch scores are BM25-like and corpus-dependent, so prefer
   * `minScoreRatio` unless you have calibrated scores for your corpus.
   * Default: 0 (disabled).
   */
  minScore?: number;
  /**
   * Relative relevance floor: results scoring below this fraction of the
   * top result's score are dropped (e.g. 0.2 keeps only results >= 20% of
   * the best score). Helps keep weak tail matches out of the top-N for
   * partially-garbage queries. Default: 0.1 (conservative — only drops
   * results scoring below 10% of the best match). Set to 0 to disable.
   */
  minScoreRatio?: number;
}

/**
 * Lexical retrieval engine.
 *
 * NOTE (honesty): despite the historical name `HybridRetrievalEngine`, this
 * class is currently a PURE BM25/lexical search powered by MiniSearch. The
 * planned hybrid components — semantic/embedding similarity and Reciprocal
 * Rank Fusion (RRF) of lexical + semantic rankings — are NOT implemented
 * yet. Do not assume semantic recall exists here.
 */
export class HybridRetrievalEngine {
  private miniSearch: MiniSearch<SearchableItem>;
  private itemsMap: Map<string, SearchableItem> = new Map();
  private readonly minScore: number;
  private readonly minScoreRatio: number;

  constructor(config: RetrievalEngineConfig = {}) {
    this.minScore = config.minScore ?? 0;
    this.minScoreRatio = config.minScoreRatio ?? 0.1;
    this.miniSearch = new MiniSearch<SearchableItem>({
      fields: ['name', 'server_id', 'compact', 'description'],
      storeFields: ['id', 'name', 'server_id', 'compact', 'tier'],
      searchOptions: {
        boost: { name: 3, compact: 2, server_id: 1.5, description: 1 },
        prefix: true,
        fuzzy: 0.2,
      },
    });
  }

  public indexTools(tools: SearchableItem[]): void {
    this.miniSearch.removeAll();
    this.itemsMap.clear();

    for (const tool of tools) {
      this.itemsMap.set(tool.id, tool);
    }
    this.miniSearch.addAll(tools);
  }

  /**
   * Upsert a single tool. MiniSearch has no upsert: `add()` with an
   * already-indexed id would create a duplicate, so we `discard()` the old
   * document first (a no-op when the id is absent) and then `add()`.
   */
  public addTool(tool: SearchableItem): void {
    this.itemsMap.set(tool.id, tool);
    this.miniSearch.discard(tool.id);
    this.miniSearch.add(tool);
  }

  /**
   * Fast lexical BM25 search (< 5ms)
   */
  public search(query: string, limit: number = 5): RetrievalResult[] {
    if (!query.trim()) return [];

    // Clamp limit: NaN/negatif/huge tidak boleh membanjiri response.
    const effectiveLimit = Number.isFinite(limit)
      ? Math.max(1, Math.min(Math.floor(limit), 50))
      : 5;

    const results = this.miniSearch.search(query);
    if (results.length === 0) return [];

    const topScore = results[0].score;
    const ratioFloor = topScore * this.minScoreRatio;
    const floor = Math.max(this.minScore, ratioFloor);

    const out: RetrievalResult[] = [];
    for (const r of results) {
      if (r.score < floor) continue;
      const item = this.itemsMap.get(r.id);
      if (!item) continue; // index/map drift guard — never crash on a stale id
      out.push({
        id: item.id,
        name: item.name,
        server_id: item.server_id,
        compact: item.compact,
        tier: item.tier,
        score: r.score,
      });
      if (out.length >= effectiveLimit) break;
    }
    return out;
  }
}
