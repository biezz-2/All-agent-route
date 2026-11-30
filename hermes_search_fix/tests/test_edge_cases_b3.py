"""
Subagent B3 - Edge-case tests for hermes_search_fix.tools.tool_search_catalog.

Covers inputs the Sprint-0 suite does not:
  * empty / whitespace / None / non-string-ish queries
  * Unicode + Indonesian-language queries (df=0 heavy)
  * ambiguous multi-server prefix routing (shared server token across >=2 servers)
  * empty catalog and degenerate limits
  * flag combinations, incl. the KNOWN silent-inactive case
    (``server_routing=True`` with ``relaxed_gate=False`` never routes, because the
    routing block is guarded by ``relaxed_gate and server_routing``)
  * odd limits / odd token shapes

TDD note: every assertion below was written against observed behavior of the
current implementation; see reports/B3.md for the pass/fail ledger.
"""

from __future__ import annotations

import os
import sys
from typing import Any

import pytest

# Same sys.path bootstrap as test_gate_token_df0.py (upstream is read-only).
_PROJECT_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
_FORK_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
_UPSTREAM_ROOT = "/home/biezz/.hermes/hermes-agent"
for _p in (_UPSTREAM_ROOT, _FORK_ROOT, _PROJECT_ROOT):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from hermes_search_fix.tools.tool_search_catalog import (
    CatalogEntry,
    _entry_search_text,
    _tokenize,
    build_catalog,
    catalog_server_groups,
    search_catalog,
)


def _td(name: str, description: str = "", properties: dict[str, Any] | None = None) -> dict[str, Any]:
    return {
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": {"type": "object", "properties": properties or {}},
        },
    }


def _manual_catalog(defs: list[dict[str, Any]]) -> list[CatalogEntry]:
    """CatalogEntry list without touching the upstream registry (unlike build_catalog,
    which lazily probes tools.registry via _classify_source)."""
    catalog = []
    for d in defs:
        fn = d["function"]
        entry = CatalogEntry(
            name=fn["name"],
            description=fn.get("description", ""),
            schema=d,
            source="mcp",
            source_name="mcp-test",
        )
        entry._tokens = _tokenize(_entry_search_text(d))
        catalog.append(entry)
    return catalog


def _mixed_catalog() -> list[CatalogEntry]:
    return _manual_catalog([
        _td("mcp__github_biezz_2__create_issue", "Open a new issue in a GitHub repository",
            {"title": {"type": "string"}}),
        _td("mcp__github_biezz_2__search_code", "Search code across GitHub repositories",
            {"query": {"type": "string"}}),
        _td("mcp__searxng__web_url_read", "Read and extract text content from a web URL",
            {"url": {"type": "string"}}),
        _td("mcp__composio__COMPOSIO_SEARCH_TOOLS",
            "Search and discover tools across connected apps like Slack, GitHub, Notion",
            {"use_case": {"type": "string"}}),
        _td("mcp__canva__generate_image", "Generate image for social media posts.",
            {"prompt": {"type": "string"}}),
        _td("gist_save_snippet", "Save a shell command snippet as a gist",
            {"content": {"type": "string"}}),
    ])


# ---------------------------------------------------------------- empty query

def test_empty_query_returns_empty_list():
    catalog = _mixed_catalog()
    assert search_catalog(catalog, "") == []
    assert search_catalog(catalog, "   \t\n  ") == []


def test_none_query_returns_empty_list_no_crash():
    """search_catalog(catalog, None) must not raise; _tokenize(None) -> [] -> early []."""
    catalog = _mixed_catalog()
    assert search_catalog(catalog, None) == []  # type: ignore[arg-type]


def test_query_that_tokenizes_to_nothing_returns_empty():
    """Punctuation-only / emoji-only query has zero [A-Za-z0-9] tokens -> []."""
    catalog = _mixed_catalog()
    assert search_catalog(catalog, "!!! ??? ---") == []
    assert search_catalog(catalog, "🔥🚀🎉") == []


# ---------------------------------------------------------------- unicode / Indonesian

def test_indonesian_query_with_all_df0_terms_falls_back_to_meta_discovery():
    """'buatkan laporan bulanan' : every token is df=0 (English stemmer on Indonesian
    words). relaxed_gate empty-fallback must still return a non-empty, deterministic list
    (composio_search_tools meta-discovery first) instead of []."""
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "buatkan laporan bulanan", limit=3)
    assert len(hits) > 0
    assert hits[0].name == "mcp__composio__COMPOSIO_SEARCH_TOOLS"
    # Deterministic: same query twice -> same names in same order.
    again = search_catalog(catalog, "buatkan laporan bulanan", limit=3)
    assert [h.name for h in hits] == [h.name for h in again]


def test_unicode_query_mixed_with_english_term_still_matches():
    """Query 'café github issue' : 'café' stems oddly but 'github'+'issue' are answerable;
    result must be non-empty and lead with the github issue tool."""
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "café github issue", limit=3)
    assert len(hits) > 0
    assert hits[0].name == "mcp__github_biezz_2__create_issue"


def test_non_latin_query_with_no_answerable_terms_does_not_crash():
    """CJK query: _TOKEN_RE drops all non-ASCII alnum -> tokenize -> [] -> [].
    Documents current behavior (no unicode-aware matching)."""
    catalog = _mixed_catalog()
    assert search_catalog(catalog, "ツール") == []


# ---------------------------------------------------------------- empty catalog

def test_empty_catalog_returns_empty_for_any_query():
    assert search_catalog([], "github issue", limit=5) == []
    assert search_catalog([], "", limit=5) == []
    assert search_catalog([], None, limit=5) == []  # type: ignore[arg-type]


def test_limit_zero_or_negative_returns_empty():
    catalog = _mixed_catalog()
    assert search_catalog(catalog, "github issue", limit=0) == []
    assert search_catalog(catalog, "github issue", limit=-3) == []


def test_limit_larger_than_catalog_returns_all_admitted():
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "github issue", limit=100)
    assert len(hits) <= len(catalog)
    assert all(h.name.startswith("mcp__github_biezz_2__") or
               h.name == "mcp__composio__COMPOSIO_SEARCH_TOOLS" for h in hits)


# ---------------------------------------------------------------- server prefix ambiguity

def test_ambiguous_server_prefix_token_matches_multiple_servers_without_crash():
    """'github' is a server token of BOTH mcp__github__* and mcp__github_biezz_2__*.
    Routing must still return a deterministic, well-formed list drawn only from the
    matched server families (plus non-server entries lower down)."""
    defs = [
        _td("mcp__github__list_repos", "List repositories in GitHub.", {"org": {"type": "string"}}),
        _td("mcp__github__create_pull_request", "Open a pull request on GitHub.", {"title": {"type": "string"}}),
        _td("mcp__github_biezz_2__create_issue", "Open a new issue in a GitHub repository", {"title": {"type": "string"}}),
        _td("mcp__github_biezz_2__search_code", "Search code across GitHub repositories", {"query": {"type": "string"}}),
        _td("mcp__canva__generate_image", "Generate image for social media posts.", {"prompt": {"type": "string"}}),
    ]
    catalog = build_catalog(defs)
    hits = search_catalog(catalog, "github issue", limit=5)
    names = [h.name for h in hits]
    assert len(names) > 0
    # Top hit must be a github-server tool (routing engaged), never canva.
    assert names[0].startswith("mcp__github")
    assert not any(n.startswith("mcp__canva__") for n in names[:2])
    # Deterministic ordering.
    again = search_catalog(catalog, "github issue", limit=5)
    assert [h.name for h in again] == names


def test_server_prefix_matching_no_rest_tokens_returns_server_entries():
    """Query 'composio' alone: prefix token matches the composio server, but there are no
    rest tokens -> routed branch uses the no-rest-answerable scoring path (line ~399)."""
    defs = [
        _td("mcp__composio__COMPOSIO_SEARCH_TOOLS", "Search and discover tools across connected apps.", {"use_case": {"type": "string"}}),
        _td("mcp__composio__COMPOSIO_MANAGE_CONNECTIONS", "Manage OAuth connections in Composio.", {"app": {"type": "string"}}),
        _td("mcp__canva__generate_image", "Generate image for social media posts.", {"prompt": {"type": "string"}}),
    ]
    catalog = build_catalog(defs)
    hits = search_catalog(catalog, "composio", limit=3)
    assert len(hits) > 0
    assert all(h.name.startswith("mcp__composio__") for h in hits[:2])


# ---------------------------------------------------------------- flag combinations

def test_server_routing_silently_inactive_when_relaxed_gate_false():
    """KNOWN BEHAVIOR: the routing block is guarded by ``relaxed_gate and server_routing``
    (tool_search_catalog.py ~line 378), so ``server_routing=True, relaxed_gate=False``
    never routes. Documented by asserting identical output with routing on/off."""
    defs = [
        _td("mcp__canva__generate_image", "Generate image for social media posts and banners.", {"prompt": {"type": "string"}}),
        _td("mcp__canva__create_design", "Create social media design templates.", {"template": {"type": "string"}}),
        _td("mcp__composio__composio_search_tools", "Search and discover tools across connected external apps.", {"use_case": {"type": "string"}}),
        _td("mcp__composio__composio_manage_connections", "Manage OAuth connections in Composio.", {"app": {"type": "string"}}),
    ]
    catalog = build_catalog(defs)
    query = "composio social media"
    routed_but_legacy = search_catalog(catalog, query, limit=5,
                                       relaxed_gate=False, server_routing=True)
    unrouted_legacy = search_catalog(catalog, query, limit=5,
                                     relaxed_gate=False, server_routing=False)
    # Server routing flag has ZERO effect when relaxed_gate=False -> silently inactive.
    assert [h.name for h in routed_but_legacy] == [h.name for h in unrouted_legacy]


def test_name_weight_false_disables_exact_name_boost_but_not_crash():
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "github issue", limit=3, name_weight=False)
    assert isinstance(hits, list)
    # With name weight off the result may differ but must stay well-formed.
    assert all(isinstance(h, CatalogEntry) for h in hits)


def test_consistent_stemming_false_still_returns_results():
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "github search code aegis_jkn", limit=3,
                          consistent_stemming=False)
    assert len(hits) > 0


def test_empty_fallback_false_returns_empty_for_all_df0_query():
    """empty_fallback=False disables the meta-discovery safety net: a fully-unknown
    query should then return [] (or only admitted matches) rather than composio tools."""
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "xyzzy plugh", limit=5, empty_fallback=False)
    assert hits == []
    # And with fallback on, same query is rescued.
    rescued = search_catalog(catalog, "xyzzy plugh", limit=5, empty_fallback=True)
    assert len(rescued) > 0
    assert rescued[0].name == "mcp__composio__COMPOSIO_SEARCH_TOOLS"


def test_all_flags_off_is_pure_legacy_bm25_no_crash():
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "github issue", limit=5,
                          relaxed_gate=False, name_weight=False,
                          server_routing=False, consistent_stemming=False,
                          empty_fallback=False)
    assert isinstance(hits, list)
    # Legacy mode: df=0-heavy query on Indonesian text -> nothing admitted.
    hits_id = search_catalog(catalog, "buatkan laporan", limit=5,
                             relaxed_gate=False, empty_fallback=False)
    assert hits_id == []


# ---------------------------------------------------------------- odd inputs

@pytest.mark.xfail(
    strict=True,
    reason=("BUG: search_catalog(limit=2.9) raises TypeError at "
            "tool_search_catalog.py:442 'fallback[:limit - len(scored)]' -- slice indices "
            "must be integers. limit is never coerced to int. Triggered only when the "
            "Pass-2 loose fallback actually runs (len(scored) < limit)."),
)
def test_limit_as_float_and_string_limit_coercion():
    """Odd but non-crashing inputs: float limit should behave like int(limit);
    str limit raises TypeError at 'limit > 0' -- document whichever occurs."""
    catalog = _mixed_catalog()
    hits_float = search_catalog(catalog, "github issue", limit=2.9)  # type: ignore[arg-type]
    assert 0 < len(hits_float) <= 3  # behaves like limit=int(2.9)=2 -> at most 3
    try:
        search_catalog(catalog, "github issue", limit="3")  # type: ignore[arg-type]
        str_limit_raises = False
    except TypeError:
        str_limit_raises = True
    assert str_limit_raises  # current impl compares limit > 0 -> TypeError


def test_query_with_only_digits_and_single_char_tokens():
    """Query '2fa 9router x' : numeric/single-char tokens tokenize fine and must not
    crash; df=0 for most -> empty-fallback path."""
    catalog = _mixed_catalog()
    hits = search_catalog(catalog, "2fa 9router x", limit=3)
    assert isinstance(hits, list)


def test_server_groups_on_empty_catalog():
    assert catalog_server_groups([]) == []


def test_tokenize_edge_inputs():
    assert _tokenize("") == []
    assert _tokenize(None) == []  # type: ignore[arg-type]
    assert _tokenize("___") == []
    assert "chat" in _tokenize("chatId")
