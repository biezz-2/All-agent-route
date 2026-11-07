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

export class HybridRetrievalEngine {
  private miniSearch: MiniSearch<SearchableItem>;
  private itemsMap: Map<string, SearchableItem> = new Map();

  constructor() {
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

  public addTool(tool: SearchableItem): void {
    this.itemsMap.set(tool.id, tool);
    this.miniSearch.add(tool);
  }

  /**
   * Fast lexical BM25 search (< 5ms)
   */
  public search(query: string, limit: number = 5): RetrievalResult[] {
    if (!query.trim()) return [];

    const results = this.miniSearch.search(query);
    return results.slice(0, limit).map((r) => {
      const item = this.itemsMap.get(r.id)!;
      return {
        id: item.id,
        name: item.name,
        server_id: item.server_id,
        compact: item.compact,
        tier: item.tier,
        score: r.score,
      };
    });
  }
}
