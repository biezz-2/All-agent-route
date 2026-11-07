import MiniSearch from 'minisearch';
export class HybridRetrievalEngine {
    miniSearch;
    itemsMap = new Map();
    constructor() {
        this.miniSearch = new MiniSearch({
            fields: ['name', 'server_id', 'compact', 'description'],
            storeFields: ['id', 'name', 'server_id', 'compact', 'tier'],
            searchOptions: {
                boost: { name: 3, compact: 2, server_id: 1.5, description: 1 },
                prefix: true,
                fuzzy: 0.2,
            },
        });
    }
    indexTools(tools) {
        this.miniSearch.removeAll();
        this.itemsMap.clear();
        for (const tool of tools) {
            this.itemsMap.set(tool.id, tool);
        }
        this.miniSearch.addAll(tools);
    }
    addTool(tool) {
        this.itemsMap.set(tool.id, tool);
        this.miniSearch.add(tool);
    }
    /**
     * Fast lexical BM25 search (< 5ms)
     */
    search(query, limit = 5) {
        if (!query.trim())
            return [];
        const results = this.miniSearch.search(query);
        return results.slice(0, limit).map((r) => {
            const item = this.itemsMap.get(r.id);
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
