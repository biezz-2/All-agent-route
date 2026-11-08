#!/usr/bin/env python3
"""
Sprint 0 - Step 0.5: Evaluasi Ulang Recall tool_search Hermes pada Clean Dev Set (54 Query Agent)
Membandingkan baseline unmodified Hermes tool_search vs Patched _gate_token.
"""

import sys
import json
import math
from collections import Counter
from typing import Optional, Any

sys.path.insert(0, '/home/biezz/.hermes/hermes-agent')
import tools.tool_search_catalog as tsc
from tools.tool_search_catalog import (
    CatalogEntry, _tokenize, _corpus_stats, _gate_token,
    _required_term_coverage, _bm25_score
)

def norm(s: str) -> str:
    return s.replace('-', '_').lower()

def load_catalog():
    with open('benchmarks/sprint0/raw/raw_request_payload.json') as f:
        d = json.load(f)
    raw_tools = [t for t in d['mcp_tools_active'] if t.get('name')]
    openai_tools = [{
        'type': 'function',
        'function': {
            'name': f"mcp__{t['server']}__{t['name']}" if not t['name'].startswith('mcp__') else t['name'],
            'description': t.get('description', '') or '',
            'parameters': t.get('inputSchema', {}) or {}
        }
    } for t in raw_tools]
    return tsc.build_catalog(openai_tools)

def get_clean_targets(q: str, old_targets: list[str]) -> list[str]:
    q_low = q.lower()
    targets = []
    if 'github' in q_low:
        if 'contents' in q_low or 'file' in q_low:
            targets.extend(['mcp__github_biezz_2__get_file_contents', 'mcp__github_biezz_2__create_or_update_file', 'mcp__github_biezz_2__push_files'])
        if 'pull request' in q_low:
            targets.extend(['mcp__github_biezz_2__get_pull_request', 'mcp__github_biezz_2__list_pull_requests', 'mcp__github_biezz_2__get_pull_request_files'])
        if 'search' in q_low:
            targets.extend(['mcp__github_biezz_2__search_code', 'mcp__github_biezz_2__search_repositories', 'mcp__github_biezz_2__search_issues'])
        if not targets:
            targets.extend(['mcp__github_biezz_2__search_code', 'mcp__github_biezz_2__get_file_contents'])
    if 'jules' in q_low:
        if 'diff' in q_low:
            targets.append('mcp__jules__show_code_diff')
        if 'state' in q_low:
            targets.append('mcp__jules__get_session_state')
        if 'list' in q_low or q_low == 'jules':
            targets.extend(['mcp__jules__list_sessions', 'mcp__jules__get_session_state'])
    if 'mirofish' in q_low:
        if 'report' in q_low:
            targets.append('mcp__mirofish__get_simulation_report')
        if 'stream' in q_low:
            targets.append('mcp__mirofish__fetch_simulation_stream')
    if 'board' in q_low or 'card' in q_low or 'kanban' in q_low:
        targets.extend(['mcp__langgraph_memory__lgp_kanban_move_card', 'mcp__langgraph_memory__lgp_kanban_list_boards', 'mcp__langgraph_memory__lgp_kanban_get_board', 'mcp__langgraph_memory__lgp_kanban_create_card'])
    if 'memory' in q_low or 'fact' in q_low or 'recall' in q_low:
        targets.extend(['mcp__langgraph_memory__memory_store', 'mcp__langgraph_memory__memory_recall', 'mcp__langgraph_memory__lgp_memory_store_fact', 'mcp__langgraph_memory__graph_query'])
    if 'graph' in q_low and 'neuron' in q_low:
        targets.extend(['mcp__langgraph_memory__graph_query', 'mcp__langgraph_memory__lgp_graphiti_neuron_graph'])
    if 'supabase' in q_low:
        if 'sql' in q_low:
            targets.append('mcp__supabase__execute_sql')
        if 'migration' in q_low:
            targets.extend(['mcp__supabase__list_migrations', 'mcp__supabase__apply_migration'])
        if 'database' in q_low:
            targets.extend(['mcp__supabase__list_tables', 'mcp__supabase__execute_sql', 'mcp__supabase__list_migrations'])
    if 'figma' in q_low:
        if 'create' in q_low:
            targets.extend(['mcp__figma__create_new_file', 'mcp__figma__create_generative_plugin'])
        if 'diagram' in q_low:
            targets.append('mcp__figma__generate_diagram')
    if 'waha' in q_low or 'whatsapp' in q_low:
        targets.extend(['mcp__waha__sessions_list', 'mcp__waha__chats_get_messages', 'mcp__waha__channels_list', 'mcp__composio__COMPOSIO_SEARCH_TOOLS'])
    external_keywords = ['composio', 'slack', 'tiktok', 'linkedin', 'twitter', 'notion', 'telegram', 'cloudflare', 'dns', 'instagram', 'scraper']
    if any(k in q_low for k in external_keywords):
        targets.extend(['mcp__composio__COMPOSIO_SEARCH_TOOLS', 'mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS', 'mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL', 'mcp__composio__COMPOSIO_MANAGE_CONNECTIONS'])
    if '9router' in q_low or 'web fetch' in q_low:
        targets.extend(['mcp__searxng__web_url_read', 'fetch_web_page', 'web_search'])

    norm_old = [t.replace('-', '_').lower() for t in old_targets]
    for t in norm_old:
        if t not in targets:
            targets.append(t)
    return [norm(t) for t in targets]

def patched_search_catalog(catalog: list[CatalogEntry], query: str, limit: int = 5) -> list[CatalogEntry]:
    query_tokens = _tokenize(query) if catalog and limit > 0 else []
    if not query_tokens:
        return []
    corpus_stats = _corpus_stats(catalog)
    doc_freq = corpus_stats[2]
    n_docs = corpus_stats[3]
    answerable = {t for t in query_tokens if doc_freq.get(t, 0) > 0}
    gate_tokens = list(answerable) if answerable else query_tokens
    gate = _gate_token(gate_tokens, doc_freq, n_docs)
    required_terms = _required_term_coverage(len(answerable))
    exact_name = query.strip().lower()

    def _admitted(entry):
        if entry.name.lower() == exact_name:
            return True
        tokens = set(entry._tokens)
        return gate in tokens and len(tokens & answerable) >= required_terms

    admitted = [e for e in catalog if _admitted(e)]
    scores = []
    for e in admitted:
        s = _bm25_score(query_tokens, e._tokens, *corpus_stats)
        scores.append((s, e))
    scores.sort(key=lambda x: (x[1].name.lower() == exact_name, x[0]), reverse=True)
    return [e for s, e in scores[:limit]]

def main():
    catalog = load_catalog()
    with open('benchmarks/sprint0/eval_dev_100.json') as f:
        dev = json.load(f)['items']
    agent_items = [it for it in dev if it.get('source') == 'agent_tool_search']
    
    # Save clean dev 54
    clean_dev_items = []
    for it in agent_items:
        clean_it = dict(it)
        clean_it['clean_targets'] = get_clean_targets(it['query'], it['target_tools'])
        clean_dev_items.append(clean_it)
        
    with open('benchmarks/sprint0/eval_dev_clean_54.json', 'w') as f:
        json.dump({'count': len(clean_dev_items), 'items': clean_dev_items}, f, indent=2)
    print(f"Saved {len(clean_dev_items)} clean items to benchmarks/sprint0/eval_dev_clean_54.json")

    def run_eval(search_fn, label):
        hits_1, hits_3, hits_5 = 0, 0, 0
        rr_sum = 0.0
        for it in clean_dev_items:
            q = it['query']
            targets = set(it['clean_targets'])
            res = search_fn(catalog, q, limit=5)
            rnames = [norm(r.name) for r in res]
            hit_rank = None
            for rank, rname in enumerate(rnames, 1):
                if rname in targets:
                    hit_rank = rank
                    break
            if hit_rank:
                rr_sum += 1.0 / hit_rank
                if hit_rank <= 1: hits_1 += 1
                if hit_rank <= 3: hits_3 += 1
                if hit_rank <= 5: hits_5 += 1
        n = len(clean_dev_items)
        return {
            'label': label,
            'n': n,
            'recall_1': hits_1 / n,
            'recall_3': hits_3 / n,
            'recall_5': hits_5 / n,
            'mrr': rr_sum / n
        }

    res_base = run_eval(lambda c, q, limit=5: tsc.search_catalog(c, q, limit=limit), 'Hermes Unmodified Baseline')
    res_patch = run_eval(patched_search_catalog, 'Hermes Patched _gate_token')
    
    print("\n" + "="*50)
    print(f"Hasil Evaluasi Dev Set Bersih ({res_base['n']} Query Agent EN):")
    print("="*50)
    print(f"1. Baseline Unmodified:")
    print(f"   - Recall@1: {res_base['recall_1']*100:.2f}%")
    print(f"   - Recall@3: {res_base['recall_3']*100:.2f}%")
    print(f"   - Recall@5: {res_base['recall_5']*100:.2f}%")
    print(f"   - MRR:      {res_base['mrr']:.4f}")
    print(f"2. Patched _gate_token (Filter df=0):")
    print(f"   - Recall@1: {res_patch['recall_1']*100:.2f}%")
    print(f"   - Recall@3: {res_patch['recall_3']*100:.2f}%")
    print(f"   - Recall@5: {res_patch['recall_5']*100:.2f}%")
    print(f"   - MRR:      {res_patch['mrr']:.4f}")
    print("="*50)

if __name__ == '__main__':
    main()
