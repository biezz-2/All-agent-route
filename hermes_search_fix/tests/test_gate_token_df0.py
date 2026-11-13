"""
Sprint 0 - Hari 5 (Butir D.6 & D.7):
Unit test untuk perbaikan _gate_token dan search_catalog:
1. Query dengan satu kata df=0 (mis. nama repo/proyek, kata bahasa Indonesia, atau typo) tetap harus mengembalikan hasil.
2. Fallback longgar bila strict gate kosong atau kurang dari limit namun ada dokumen yang memenuhi multi-term coverage.
3. Tetap menjaga regresi TestRelevanceFloor (incidental single-term match pada query panjang >=4 kata tetap ditolak).
4. Mendukung flag konfigurasi `relaxed_gate=False` untuk kembali ke perilaku legacy.
"""

from __future__ import annotations

import os
import sys
from typing import Any

# Pastikan fork hermes_search_fix dimuat lebih dulu daripada instalasi Hermes yang berjalan
_PROJECT_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
_FORK_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
_UPSTREAM_ROOT = "/home/biezz/.hermes/hermes-agent"
if _UPSTREAM_ROOT not in sys.path:
    sys.path.insert(0, _UPSTREAM_ROOT)
if _FORK_ROOT not in sys.path:
    sys.path.insert(0, _FORK_ROOT)
if _PROJECT_ROOT not in sys.path:
    sys.path.insert(0, _PROJECT_ROOT)

from hermes_search_fix.tools.tool_search_catalog import (
    CatalogEntry,
    _entry_search_text,
    _tokenize,
    search_catalog,
)


def _td(name: str, description: str = "", properties: dict[str, Any] | None = None) -> dict[str, Any]:
    return {
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": {
                "type": "object",
                "properties": properties or {},
            },
        },
    }


def _build_fake_catalog() -> list[CatalogEntry]:
    defs = [
        _td(
            "mcp__github_biezz_2__create_issue",
            "Open a new issue in a GitHub repository",
            {"title": {"type": "string"}, "body": {"type": "string"}},
        ),
        _td(
            "mcp__github_biezz_2__search_code",
            "Search code across GitHub repositories",
            {"query": {"type": "string"}},
        ),
        _td(
            "mcp__searxng__web_url_read",
            "Read and extract text content from a web URL",
            {"url": {"type": "string"}},
        ),
        _td(
            "mcp__composio__COMPOSIO_SEARCH_TOOLS",
            "Search and discover tools across connected apps like Slack, GitHub, Notion",
            {"use_case": {"type": "string"}},
        ),
        _td(
            "mcp__composio__COMPOSIO_MANAGE_CONNECTIONS",
            "Manage OAuth connections in Composio",
            {"app": {"type": "string"}},
        ),
        _td(
            "mcp__wisprflow__get_meeting_participants_enriched",
            "Get enriched participant profiles including LinkedIn bio for a meeting",
            {"meeting_id": {"type": "string"}},
        ),
        _td(
            "gist_save_snippet",
            "Save a shell command snippet as a gist",
            {"content": {"type": "string"}},
        ),
        _td(
            "codeql_scan",
            "Scan code for vulnerabilities and execute analysis",
            {"repo": {"type": "string"}},
        ),
    ]
    catalog = []
    for d in defs:
        fn = d["function"]
        entry = CatalogEntry(
            name=fn["name"],
            description=fn["description"],
            schema=d,
            source="mcp",
            source_name="mcp-test",
        )
        entry._tokens = _tokenize(_entry_search_text(d))
        catalog.append(entry)
    return catalog


def test_query_with_single_df0_word_still_returns_results():
    """Butir D.6: Query dengan satu kata df=0 (tidak ada di korpus) tetap harus mengembalikan hasil."""
    catalog = _build_fake_catalog()

    # '9router' tidak ada di korpus (df=0), tetapi 'web' dan 'url' ada pada mcp__searxng__web_url_read
    hits_1 = search_catalog(catalog, "9router web url", limit=3)
    assert len(hits_1) > 0, "Expected non-empty results when one query word has df=0"
    assert hits_1[0].name == "mcp__searxng__web_url_read"

    # 'buat' (Bahasa Indonesia, df=0) + 'github issue' (ada di korpus)
    hits_2 = search_catalog(catalog, "buat github issue", limit=3)
    assert len(hits_2) > 0, "Expected non-empty results when query contains an Indonesian df=0 verb"
    assert hits_2[0].name == "mcp__github_biezz_2__create_issue"

    # Nama project spesifik 'aegis_jkn' (df=0) + 'github search code'
    hits_3 = search_catalog(catalog, "github search code aegis_jkn", limit=3)
    assert len(hits_3) > 0, "Expected non-empty results when query includes an unknown repo/project token"
    assert hits_3[0].name == "mcp__github_biezz_2__search_code"


def test_loose_fallback_when_rarest_token_is_incidental_in_another_tool():
    """Butir D.7: Fallback longgar ketika kata paling langka hanya ada di 1 tool tak relevan,
    sementara tool target cocok pada beberapa kata kunci lain."""
    catalog = _build_fake_catalog()
    # 'linkedin' muncul di wisprflow (df=1), tapi 'composio' dan 'search' keduanya cocok pada COMPOSIO_SEARCH_TOOLS
    hits = search_catalog(catalog, "composio linkedin search", limit=5)
    names = [h.name for h in hits]
    assert "mcp__composio__COMPOSIO_SEARCH_TOOLS" in names


def test_relevance_floor_still_blocks_incidental_single_term_matches_on_long_queries():
    """Pastikan perbaikan tidak merusak TestRelevanceFloor: query panjang (>=4 answerable terms)
    yang hanya cocok 1 kata per dokumen tetap harus ditolak."""
    catalog = _build_fake_catalog()
    hits = search_catalog(catalog, "open shell snippet execute analysis", limit=5)
    assert hits == []


def test_relaxed_gate_flag_can_restore_legacy_behavior():
    """Pastikan flag relaxed_gate=False mengembalikan perilaku legacy yang ketat."""
    catalog = _build_fake_catalog()
    hits_legacy = search_catalog(catalog, "9router web url", limit=3, relaxed_gate=False)
    assert hits_legacy == []
    hits_relaxed = search_catalog(catalog, "9router web url", limit=3, relaxed_gate=True)
    assert len(hits_relaxed) > 0 and hits_relaxed[0].name == "mcp__searxng__web_url_read"


def test_mechanism_a_name_weight_ranks_exact_and_name_match_first():
    """Hari 6 - Butir 4(a): Bobot field nama / nama persis.
    Query 'composio search tools' harus menempatkan mcp__composio__composio_search_tools
    di peringkat 1 meskipun deskripsinya jauh lebih panjang daripada tool composio lain."""
    from hermes_search_fix.tools.tool_search_catalog import build_catalog

    long_filler = " ".join(["workflow integration parameter schema details"] * 30)
    defs = [
        _td("mcp__composio__composio_get_tool_schemas", "Retrieve tool schemas for search tools."),
        _td("mcp__composio__composio_manage_connections", "Manage connections for search tools."),
        _td("mcp__composio__composio_search_skills", "Search skills and tools in Composio."),
        _td("mcp__composio__composio_submit_feedback", "Submit feedback on search tools."),
        _td("mcp__composio__composio_multi_execute_tool", "Execute multiple search tools."),
        _td(
            "mcp__composio__composio_search_tools",
            f"Search across 1000+ external apps and tools in Composio. {long_filler}",
        ),
    ]
    catalog = build_catalog(defs)
    results = search_catalog(catalog, "composio search tools", limit=5)
    names = [r.name for r in results]
    assert names[0] == "mcp__composio__composio_search_tools"


def test_mechanism_b_server_prefix_routing_prioritizes_named_server():
    """Hari 6 - Butir 4(b): Routing awalan server.
    Query yang diawali nama server seperti 'composio social media' harus mengutamakan
    tool milik server 'composio', bukan dikalahkan oleh tool 'canva' yang kebetulan
    memuat kata 'social' dan 'media' di deskripsinya."""
    from hermes_search_fix.tools.tool_search_catalog import build_catalog

    defs = [
        _td("mcp__canva__generate_image", "Generate image for social media posts and banners."),
        _td("mcp__canva__create_design", "Create social media design templates."),
        _td("mcp__composio__composio_submit_feedback", "Submit feedback to Composio platform."),
        _td("mcp__composio__composio_wait_for_connections", "Wait for OAuth connection in Composio."),
        _td("mcp__composio__composio_manage_skill", "Manage skill in Composio."),
        _td("mcp__composio__composio_use_skill", "Use skill in Composio."),
        _td("mcp__composio__composio_remote_workbench", "Run remote python workbench in Composio."),
        _td("mcp__composio__composio_search_tools", "Search and discover tools across connected external apps."),
        _td("mcp__composio__composio_get_tool_schemas", "Get input/output JSON schemas for tools in Composio."),
    ]
    catalog = build_catalog(defs)
    results = search_catalog(catalog, "composio social media", limit=5)
    names = [r.name for r in results]
    assert len(names) > 0
    assert names[0].startswith("mcp__composio__")
    assert "mcp__composio__composio_search_tools" in names[:3]


def test_mechanism_c_consistent_name_stemming_and_whatsapp_chats():
    """Hari 6 - Butir 4(c): Stemming konsisten nama tool & parameter (camelCase/snake_case)
    serta propagasi token domain server pada grup MCP.
    Query 'whatsapp chats' harus mengembalikan mcp__waha__chats_* di top-5 (bukan hanya sessions_*)."""
    from hermes_search_fix.tools.tool_search_catalog import build_catalog

    # 1. camelCase parameter/tool name splitting before stemming
    assert "chat" in _tokenize("chatId")

    # 2. 'whatsapp chats' on WAHA tool group where 'WhatsApp' appears in session tools
    #    while chat tools only say 'chats' / 'chatId'
    defs = [
        _td("mcp__waha__sessions_restart", "Restart WhatsApp session."),
        _td("mcp__waha__sessions_list", "List all WhatsApp sessions."),
        _td("mcp__waha__sessions_start", "Start WhatsApp session."),
        _td("mcp__waha__sessions_stop", "Stop WhatsApp session."),
        _td("mcp__waha__channels_delete", "Delete WhatsApp channel."),
        _td("mcp__waha__chats_list", "Get all chats.", {"session": {"type": "string"}}),
        _td("mcp__waha__chats_get_messages", "Get messages in a chat.", {"chatId": {"type": "string"}}),
        _td("mcp__waha__chats_overview", "Get chats overview.", {"session": {"type": "string"}}),
    ]
    catalog = build_catalog(defs)
    results = search_catalog(catalog, "whatsapp chats", limit=5)
    names = [r.name for r in results]
    assert "mcp__waha__chats_list" in names
    assert "mcp__waha__chats_get_messages" in names


def test_mechanism_d_empty_fallback_returns_composio_search_and_server_groups():
    """Hari 6 - Butir 4(d): Fallback saat kosong -> composio_search_tools + daftar grup server.
    Query kapabilitas eksternal yang seluruh tokennya df=0 di katalog lokal (mis. 'dns', 'scraper creator')
    tidak boleh mengembalikan [], melainkan mengembalikan tool meta-discovery composio_search_tools
    beserta ringkasan daftar grup server."""
    from hermes_search_fix.tools.tool_search_catalog import catalog_server_groups

    catalog = _build_fake_catalog()
    hits_dns = search_catalog(catalog, "dns", limit=5)
    assert len(hits_dns) > 0
    assert hits_dns[0].name.lower().endswith("composio_search_tools")

    hits_scraper = search_catalog(catalog, "scraper creator", limit=5)
    assert len(hits_scraper) > 0
    assert hits_scraper[0].name.lower().endswith("composio_search_tools")

    groups = catalog_server_groups(catalog)
    assert any(g.startswith("composio (") for g in groups)
    assert any(g.startswith("github_biezz_2 (") for g in groups)





