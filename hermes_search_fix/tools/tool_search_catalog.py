"""Deferred-tool catalog for tool search: BM25 retrieval over deferrable tool
defs plus the budgeted, byte-stable catalog listing embedded in the bridge."""

from __future__ import annotations

import functools
import math
import re
import threading
from collections import Counter
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional, Tuple

import snowballstemmer

# Reserved bridge names: a user/plugin/MCP tool may not take them (registry override
# protection rejects such registrations).
TOOL_SEARCH_NAME = "tool_search"
TOOL_DESCRIBE_NAME = "tool_describe"
TOOL_CALL_NAME = "tool_call"
BRIDGE_TOOL_NAMES = frozenset({TOOL_SEARCH_NAME, TOOL_DESCRIBE_NAME, TOOL_CALL_NAME})
# Chars-per-token rule of thumb; 4.0 slightly underestimates (fewer false activations).
CHARS_PER_TOKEN = 4.0


@dataclass
class CatalogEntry:
    """One deferrable tool, in a form the bridge tools can search and serve."""

    name: str
    description: str
    schema: dict[str, Any]  # the full {"type":"function", "function": {...}} entry
    source: str  # "mcp" | "plugin" | "other"
    source_name: str  # toolset name, e.g. "mcp-github" or "kanban"
    _tokens: list[str] = field(default_factory=list)  # pre-tokenized for BM25
    _name_tokens: list[str] = field(default_factory=list)  # pre-tokenized tool name tokens
    _server_tokens: set[str] = field(default_factory=set)  # pre-tokenized MCP server prefix tokens


_TOKEN_RE = re.compile(r"[A-Za-z0-9]+")
_CAMEL_RE = re.compile(r"([a-z0-9])([A-Z])")
_thread_local = threading.local()


@functools.lru_cache(maxsize=16384)
def _stem(token: str) -> str:
    """Stem one token, memoized across stateless catalog rebuilds. Snowball stemmers carry
    mutable parsing state and bridge dispatch runs on parallel tool-call threads, so the
    stemmer is one-per-thread, created lazily."""
    if getattr(_thread_local, "stemmer", None) is None:
        _thread_local.stemmer = snowballstemmer.stemmer("english")
    return _thread_local.stemmer.stemWord(token)


def _tokenize(text: str, *, split_camel: bool = True) -> list[str]:
    """Lowercase alphanumeric tokens, splitting camelCase/snake_case boundaries before
    Snowball stemming (English); shared by the index and query paths so ``chatId`` and
    ``chats`` both stem to ``chat``. ``split_camel=False`` reproduces the pre-mechanism-4(c)
    tokenizer (no camelCase expansion) for ablation."""
    if not text:
        return []
    expanded = _CAMEL_RE.sub(r"\1 \2", text) if split_camel else text
    return [_stem(token.lower()) for token in _TOKEN_RE.findall(expanded)]


def _fn(td: dict[str, Any]) -> dict[str, Any]:
    """The ``function`` block of a tool-def (``{}`` when absent/None)."""
    return td.get("function") or {}


def _registry_entry(name: str) -> Any:
    """Registry entry for ``name``; None when unregistered OR the registry raises (lookup
    failures must never fail a bridge call). Lazy import: tests patch the registry."""
    try:
        from tools.registry import registry
        return registry.get_entry(name)
    except Exception:
        return None


def _registry_toolset(name: str) -> Optional[str]:
    """Toolset of a registered tool; None when unregistered or malformed (no str toolset)."""
    toolset = getattr(_registry_entry(name), "toolset", None)
    return toolset if isinstance(toolset, str) else None


def _entry_search_text(td: dict[str, Any], source_label: str = "") -> str:
    """Search-text blob: split name words + source label + description + top-level parameter
    names (schema bodies are noise with no recall gain). The ``mcp__`` prefix is dropped — it
    is in every MCP document, so its IDF is ~0. The source label lets a service-name query
    ("linear") reach a tool whose own name omits the vendor."""
    fn = _fn(td)
    name = fn.get("name", "")
    name = name.removeprefix("mcp__")
    name_words = re.sub(r"[_.:-]", " ", name)
    extra = source_label if source_label and source_label not in name_words.split() else ""
    param_names = " ".join(((fn.get("parameters") or {}).get("properties") or {}).keys())
    return f"{name_words} {extra} {fn.get('description', '') or ''} {param_names}"


def _classify_source(name: str) -> tuple[str, str]:
    """Return (source_kind, source_name) for a registered tool name."""
    toolset = _registry_toolset(name)
    if toolset is None:
        return ("other", "")
    return ("mcp" if toolset.startswith("mcp-") else "plugin", toolset)


def _entry_name_tokens(entry: CatalogEntry) -> list[str]:
    """Return tokenized tool name words (excluding mcp__ prefix)."""
    if entry._name_tokens:
        return entry._name_tokens
    clean_name = re.sub(r"[_.:-]+", " ", entry.name.removeprefix("mcp__"))
    return _tokenize(clean_name)


def _entry_server_tokens(entry: CatalogEntry, *, split_camel: bool = True) -> set[str]:
    """Return tokenized MCP server prefix tokens (e.g. mcp__github_biezz_2__... -> {'github', 'biezz', '2'}).
    Entries built by :func:`build_catalog` carry precomputed ``_server_tokens``; the lazy path
    (connector entries built outside ``build_catalog``) tokenizes on demand."""
    if entry._server_tokens:
        return entry._server_tokens
    if entry.name.startswith("mcp__"):
        parts = entry.name.split("__")
        if len(parts) >= 3:
            return set(_tokenize(re.sub(r"[_.:-]+", " ", parts[1]), split_camel=split_camel))
    if entry.source_name:
        return set(_tokenize(re.sub(r"[_.:-]+", " ", entry.source_name.removeprefix("mcp-")), split_camel=split_camel))
    return set()


_DISCOVERY_ACTION_WEIGHTS = {
    "search": 3.0,
    "schema": 2.2,
    "get": 1.8,
    "list": 1.8,
    "execut": 1.5,
    "manag": 1.2,
}


def _discovery_action_bonus(entry: CatalogEntry) -> float:
    """Small structural tie-breaker favoring discovery/read/execute tools within a server
    when the query names a server plus an external sub-topic not in local tool descriptions."""
    name_toks = set(_entry_name_tokens(entry))
    return sum(w for tok, w in _DISCOVERY_ACTION_WEIGHTS.items() if tok in name_toks)


def _propagate_server_domain_tokens(catalog: list[CatalogEntry]) -> None:
    """Propagate server-characteristic domain tokens (present in >=25% and >=2 tools of an
    MCP server group) across all tools of that server so sibling tools whose short descriptions
    omit the service noun (e.g. ``mcp__waha__chats_list`` omitting ``WhatsApp``) remain
    discoverable under the service noun."""
    by_server: dict[str, list[CatalogEntry]] = {}
    for entry in catalog:
        if entry.name.startswith("mcp__"):
            parts = entry.name.split("__")
            if len(parts) >= 3:
                by_server.setdefault(parts[1].lower(), []).append(entry)
    for srv, entries in by_server.items():
        if len(entries) < 3:
            continue
        srv_tok_counts = Counter(tok for e in entries for tok in set(e._tokens))
        min_freq = max(2, math.ceil(len(entries) * 0.25))
        domain_toks = [tok for tok, cnt in srv_tok_counts.items() if cnt >= min_freq and len(tok) >= 4]
        for entry in entries:
            existing = set(entry._tokens)
            for dt in domain_toks:
                if dt not in existing:
                    entry._tokens.append(dt)


def build_catalog(tool_defs: list[dict[str, Any]], *, camel_split: bool = True) -> list[CatalogEntry]:
    """Build the deferred-tool catalog from the deferrable subset of tool-defs.

    ``camel_split`` gates the index-time half of mechanism 4(c) — camelCase boundary splitting in
    ``_tokenize`` AND ``_propagate_server_domain_tokens`` — so ablations can separate it from the
    query-time ``consistent_stemming`` fallback pass in :func:`search_catalog`. ``search_catalog``
    must be called with the same ``camel_split`` value the catalog was built with."""
    catalog: list[CatalogEntry] = []
    for td in tool_defs:
        fn = _fn(td)
        name = fn.get("name", "")
        if not name:
            continue
        source, source_name = _classify_source(name)
        # Index the human-facing label ("linear", not "mcp-linear").
        source_label = _listing_group_label(source_name) if source_name else ""
        name_words = re.sub(r"[_.:-]+", " ", name.removeprefix("mcp__"))
        entry = CatalogEntry(
            name=name, description=fn.get("description", "") or "", schema=td, source=source,
            source_name=source_name,
            _tokens=_tokenize(_entry_search_text(td, source_label), split_camel=camel_split),
            _name_tokens=_tokenize(name_words, split_camel=camel_split))
        entry._server_tokens = _entry_server_tokens(entry, split_camel=camel_split)
        catalog.append(entry)
    if camel_split:
        _propagate_server_domain_tokens(catalog)
    return catalog


def _bm25_score(query_tokens: list[str], doc_tokens: list[str], doc_lengths: list[int],
                avg_dl: float, doc_freq: dict[str, int], n_docs: int, k1: float = 1.5,
                b: float = 0.75) -> float:
    """Standard BM25 for one query against one document (inlined; the catalog is bounded —
    typically < 500 tools — so a dependency is not worth it)."""
    score = 0.0
    dl = len(doc_tokens)
    doc_tf = Counter(doc_tokens)
    for q in query_tokens:
        df, tf = doc_freq.get(q, 0), doc_tf.get(q, 0)
        if df and tf:
            idf = math.log(1 + (n_docs - df + 0.5) / (df + 0.5))
            score += idf * tf * (k1 + 1) / (tf + k1 * (1 - b + b * dl / max(avg_dl, 1.0)))
    return score


_CorpusStats = tuple[list[int], float, dict[str, int], int]  # doc_lengths, avg_dl, df, n_docs


def _corpus_stats(catalog: list[CatalogEntry]) -> _CorpusStats:
    """Compute the BM25 statistics shared by every query over a catalog."""
    doc_lengths = [len(entry._tokens) for entry in catalog]
    avg_dl = sum(doc_lengths) / max(len(doc_lengths), 1)
    doc_freq = Counter(tok for entry in catalog for tok in set(entry._tokens))
    return doc_lengths, avg_dl, dict(doc_freq), len(catalog)


def _gate_token(query_tokens: list[str], doc_freq: dict[str, int], n_docs: int, *,
                ignore_df0: bool = True) -> Optional[str]:
    """The query token with the highest IDF: the word that names the intent. ``send``,
    ``read``, ``create`` sit in dozens of tool documents and separate nothing; ``gmail``,
    ``github``, ``incident`` sit in a few and separate everything. A document without this
    token answered a different question, however many common tokens it shares.

    When ``ignore_df0=True`` (default), tokens absent from the catalog (df=0, e.g. project
    names, foreign words, or typos) are ignored when selecting the gate token so a single
    out-of-vocabulary word does not zero out the entire result set."""
    candidates = [t for t in query_tokens if doc_freq.get(t, 0) > 0] if ignore_df0 else query_tokens
    if not candidates:
        return None

    def _idf(token: str) -> float:
        df = doc_freq.get(token, 0)
        return math.log(1 + (n_docs - df + 0.5) / (df + 0.5))
    return max(candidates, key=_idf)


# Relevance floor. The rarest-token gate stops queries whose intent word no tool carries; it
# does not stop a long hunt whose every word exists SOMEWHERE in the catalog while no single
# tool carries more than one of them (observed: "run shell command execute code python" -> a
# workflow-rerun tool sharing only "run"; the model read "results exist" as "it is in here"
# and re-searched 216 times). A document must also match MIN_QUERY_TERM_COVERAGE of the
# query's ANSWERABLE terms (present in at least one document) before it is offered. Coverage
# only engages from MIN_ANSWERABLE_TERMS_FOR_COVERAGE terms up: short queries ("list issues")
# legitimately differ from a tool by a word, and are where a coverage rule costs real recall.
MIN_QUERY_TERM_COVERAGE = 0.5
MIN_ANSWERABLE_TERMS_FOR_COVERAGE = 4


def _required_term_coverage(answerable_term_count: int) -> int:
    """How many of a query's ANSWERABLE unique terms a document must match to be offered:
    one below the engagement floor, else at least half, rounded up."""
    if answerable_term_count < MIN_ANSWERABLE_TERMS_FOR_COVERAGE:
        return 1
    return math.ceil(answerable_term_count * MIN_QUERY_TERM_COVERAGE)


NAME_FIELD_BOOST = 4.0


def _is_exact_name_match(entry: CatalogEntry, query_raw: str, q_token_set: set[str], *,
                         name_weight: bool = True, split_camel: bool = True) -> bool:
    """Check whether query matches the tool's full name, action name, or exact name token set."""
    if entry.name.lower() == query_raw:
        return True
    if not name_weight:
        return False
    q_ident = re.sub(r"[\s_.:-]+", "_", query_raw).removeprefix("mcp__")
    e_full = entry.name.lower().removeprefix("mcp__")
    e_action = e_full.split("__", 1)[-1]
    if q_ident and q_ident in (e_full, e_action):
        return True
    if q_token_set and len(q_token_set) >= 2:
        name_tok_set = set(_entry_name_tokens(entry))
        action_tok_set = set(_tokenize(e_action.replace("_", " "), split_camel=split_camel))
        if q_token_set == name_tok_set or q_token_set == action_tok_set:
            return True
    return False


def _score_entry_with_name_weight(entry: CatalogEntry, query_tokens: list[str],
                                  corpus_stats: _CorpusStats, *,
                                  name_weight: bool = True) -> float:
    """BM25 score plus optional tool-name field boost to prevent long descriptions from
    burying exact/strong tool name matches."""
    base = _bm25_score(query_tokens, entry._tokens, *corpus_stats)
    if not name_weight or not query_tokens:
        return base
    q_set = set(query_tokens)
    name_set = set(_entry_name_tokens(entry))
    name_hits = len(q_set & name_set)
    if name_hits == 0:
        return base
    name_cov = name_hits / max(len(name_set), 1)
    query_cov = name_hits / max(len(q_set), 1)
    return base + NAME_FIELD_BOOST * name_hits * (1.0 + name_cov + query_cov)


def catalog_server_groups(catalog: list[CatalogEntry]) -> list[str]:
    """Return sorted summary strings '<server> (<count> tools)' for all server groups in catalog."""
    counts: Counter[str] = Counter()
    for entry in catalog:
        if entry.name.startswith("mcp__"):
            parts = entry.name.split("__")
            srv = parts[1] if len(parts) >= 3 else "mcp"
        elif entry.source_name:
            srv = _listing_group_label(entry.source_name)
        else:
            srv = "core"
        counts[srv] += 1
    return [f"{srv} ({cnt} tools)" for srv, cnt in sorted(counts.items())]


def _empty_fallback_entries(catalog: list[CatalogEntry], limit: int) -> list[CatalogEntry]:
    """When lexical search returns no matches for an unknown/external service query,
    return general meta-discovery tools (e.g. composio_search_tools, composio_get_tool_schemas)."""
    preferred_suffixes = (
        "composio_search_tools",
        "composio_get_tool_schemas",
        "composio_multi_execute_tool",
        "composio_manage_connections",
        "search_tools",
        "list_tools",
    )
    out: list[CatalogEntry] = []
    seen: set[str] = set()
    for suffix in preferred_suffixes:
        for entry in catalog:
            nl = entry.name.lower()
            if nl not in seen and nl.endswith(suffix):
                out.append(entry)
                seen.add(nl)
                if len(out) >= limit:
                    return out
    return out


def search_catalog(catalog: list[CatalogEntry], query: str, limit: int = 5, *,
                   corpus_stats: Optional[_CorpusStats] = None,
                   relaxed_gate: bool = True,
                   name_weight: bool = True,
                   server_routing: bool = True,
                   consistent_stemming: bool = True,
                   empty_fallback: bool = True,
                   camel_split: bool = True) -> list[CatalogEntry]:
    """Top-``limit`` catalog entries for ``query`` by BM25 (exact name match ranks first).

    Admission is by the query's rarest answerable token (:func:`_gate_token`), not by ``score > 0``:
    BM25 is additive over the tokens a document shares with the query, so on a large catalog
    ``score > 0`` admits one-token matches and fills every slot with them. When ``relaxed_gate``
    is enabled (default), ``df=0`` tokens are ignored by ``_gate_token`` and if strict gate
    admission is empty or underfills ``limit``, a multi-term coverage fallback admits documents
    matching ``max(2, required_terms)`` answerable query tokens.

    ``camel_split`` must match the flag the catalog was built with (:func:`build_catalog`): it
    controls camelCase splitting of the QUERY tokens so query and index tokenization stay
    consistent. It is deliberately independent of ``consistent_stemming``, which gates only the
    gate-bearing fallback pass below — the two halves of "mechanism 4(c)" ablate separately."""
    query_tokens = _tokenize(query, split_camel=camel_split) if catalog and limit > 0 else []
    if not query_tokens:
        return []
    corpus_stats = corpus_stats or _corpus_stats(catalog)
    doc_freq = corpus_stats[2]
    gate = _gate_token(query_tokens, doc_freq, corpus_stats[3], ignore_df0=relaxed_gate)
    answerable = {t for t in query_tokens if doc_freq.get(t, 0) > 0}
    required_terms = _required_term_coverage(len(answerable))
    exact_name = query.strip().lower()
    q_token_set = set(query_tokens)

    def _admitted(entry: CatalogEntry) -> bool:
        """Carries the intent word AND enough of the answerable terms (exact name is exempt)."""
        if _is_exact_name_match(entry, exact_name, q_token_set, name_weight=name_weight, split_camel=camel_split):
            return True
        if relaxed_gate and name_weight and len(q_token_set & set(_entry_name_tokens(entry))) >= max(2, required_terms):
            return True
        if gate is None:
            return False
        tokens = set(entry._tokens)
        return gate in tokens and sum(1 for t in answerable if t in tokens) >= required_terms

    scored = [
        (float("inf") if _is_exact_name_match(entry, exact_name, q_token_set, name_weight=name_weight, split_camel=camel_split)
         else _score_entry_with_name_weight(entry, query_tokens, corpus_stats, name_weight=name_weight), entry)
        for entry in catalog if _admitted(entry)]
    scored.sort(key=lambda x: x[0], reverse=True)

    if relaxed_gate and server_routing and query_tokens:
        prefix_tok = query_tokens[0]
        server_entries = [e for e in catalog if prefix_tok in _entry_server_tokens(e)]
        if server_entries:
            rest_answerable = {t for t in query_tokens[1:] if t != prefix_tok and doc_freq.get(t, 0) > 0}
            matching_srv = [e for e in server_entries if set(e._tokens) & rest_answerable]
            if matching_srv:
                routed = [
                    (
                        float("inf") if _is_exact_name_match(e, exact_name, q_token_set, name_weight=name_weight, split_camel=camel_split)
                        else (
                            100.0
                            + 10.0 * len(set(e._tokens) & rest_answerable)
                            + _score_entry_with_name_weight(e, query_tokens, corpus_stats, name_weight=name_weight)
                            + _discovery_action_bonus(e)
                        ),
                        e,
                    )
                    for e in matching_srv
                ]
            else:
                routed = [
                    (
                        100.0
                        + _score_entry_with_name_weight(e, query_tokens, corpus_stats, name_weight=name_weight)
                        + 5.0 * _discovery_action_bonus(e),
                        e,
                    )
                    for e in server_entries
                ]
            routed.sort(key=lambda x: x[0], reverse=True)
            routed_names = {e.name for _, e in routed}
            scored = routed + [(s, e) for s, e in scored if e.name not in routed_names]

    if relaxed_gate and answerable and len(scored) < limit:
        admitted_names = {entry.name for _, entry in scored}
        # Pass 1 (consistent_stemming): if strict required_terms > 2 blocked tools that DO carry
        # the rarest intent token (gate) plus at least one other query token (>=2 tokens total),
        # admit those gate-bearing multi-token matches before any non-gate fallback.
        if consistent_stemming and gate is not None and len(answerable) >= 2 and required_terms > 2:
            gate_fallback = [
                (_score_entry_with_name_weight(entry, query_tokens, corpus_stats, name_weight=name_weight), entry)
                for entry in catalog
                if entry.name not in admitted_names
                and gate in set(entry._tokens)
                and sum(1 for t in answerable if t in set(entry._tokens)) >= 2
            ]
            gate_fallback.sort(key=lambda x: x[0], reverse=True)
            for item in gate_fallback:
                if len(scored) >= limit:
                    break
                scored.append(item)
                admitted_names.add(item[1].name)

        # Pass 2: non-gate multi-term coverage fallback (requires max(2, required_terms))
        if len(scored) < limit:
            min_loose = max(2, required_terms) if len(answerable) >= 2 else 1
            fallback = [
                (_score_entry_with_name_weight(entry, query_tokens, corpus_stats, name_weight=name_weight), entry)
                for entry in catalog
                if entry.name not in admitted_names
                and sum(1 for t in answerable if t in set(entry._tokens)) >= min_loose
            ]
            fallback.sort(key=lambda x: x[0], reverse=True)
            scored.extend(fallback[:limit - len(scored)])

    if not scored and relaxed_gate and empty_fallback:
        has_unknown_term = (not answerable) or any(doc_freq.get(t, 0) == 0 for t in query_tokens)
        if has_unknown_term:
            return _empty_fallback_entries(catalog, limit)

    return [e for _, e in scored[:limit]]


# Sentence end: ., !, ? followed by whitespace/EOS, not inside e.g./i.e./etc.
_SENTENCE_END_RE = re.compile(r"(?<!\be\.g)(?<!\bi\.e)(?<!\betc)[.!?](?=\s|$)")


# A catalog line is its tool's first sentence: built-in tools keep that sentence within this cap
# and lead with the key capability (tests/tools/test_tool_search.py pins it), so no line clips.
CATALOG_SUMMARY_MAX_CHARS = 80


def _short_desc(description: str, max_chars: int = CATALOG_SUMMARY_MAX_CHARS) -> str:
    """First sentence of a tool description, clipped to ``max_chars`` on a word boundary.
    ``e.g.``/``i.e.``/``etc.`` do not end a sentence; whitespace normalization and the regex
    search stay linear-time on hostile input."""
    text = " ".join((description or "").split())
    m = _SENTENCE_END_RE.search(text)
    text = text[:m.end()] if m else text
    if len(text) <= max_chars:
        return text
    clipped = text[:max_chars]
    clipped = clipped.rsplit(" ", 1)[0] if " " in clipped else clipped
    return clipped.rstrip(",;: ") + "…"


def _listing_group_label(source_name: str) -> str:
    """Human-facing group heading for a toolset, e.g. ``mcp-github`` -> ``github``."""
    label = source_name or "other"
    return label.removeprefix("mcp-")


def hidden_declared_sources() -> list[dict[str, Any]]:
    """Return deterministic summaries for declared MCP servers hidden by their check."""
    from hermes_platform import declaration
    from tools.mcp_liveness import unavailable_details
    from tools.registry import registry

    grouped: dict[str, list[Any]] = {}
    for entry in registry.get_all_entries():
        if entry.toolset.startswith("mcp-"):
            grouped.setdefault(entry.toolset[4:], []).append(entry)
    rows: list[dict[str, Any]] = []
    for server_name in sorted(grouped):
        if declaration.lookup(server_name) is None:
            continue
        entries = grouped[server_name]
        if any(entry.check_fn is None or bool(entry.check_fn()) for entry in entries):
            continue
        details = unavailable_details(server_name)
        if details is None:
            continue
        _decl, _current, sentence = details
        rows.append({"name": server_name, "tool_count": len(entries), "unavailable": sentence})
    return rows


def build_catalog_listing_with_form(
    deferrable: list[dict[str, Any]], *, max_tokens: int = 4000) -> tuple[Optional[str], str]:
    """Render the deferred-catalog manifest: ``- name: short desc`` lines grouped per source.
    Returns ``(text, form)``; form is ``"full"``, ``"names"``, ``"mixed"`` (oversized servers
    collapsed to a name + count line), ``"groups"`` (every server summarized) or ``"none"``
    (over budget even summarized -> text is None). Ordering is deterministic (sorted groups
    and tools) so the block is byte-stable — the request prefix stays cacheable. Degradation
    is PER SERVER, largest first: one huge server must not cost a small one its listing."""
    groups: dict[str, list[tuple[str, str]]] = {}
    for td in deferrable:
        fn = _fn(td)
        name = fn.get("name", "")
        if name:
            # _classify_source gives ("other", "") when unregistered; the label of "" is "other".
            label = _listing_group_label(_classify_source(name)[1])
            groups.setdefault(label, []).append((name, _short_desc(fn.get("description", ""))))
    unavailable = hidden_declared_sources()
    if not groups and not unavailable:
        return None, "none"

    def render_group(label: str, mode: str) -> str:
        """Render one server's block. mode: 'full' | 'names' | 'summary'."""
        tools = sorted(groups[label])
        if mode == "summary":
            return (f"{label} ({len(tools)} tools — names not listed; "
                    f"discover via `{TOOL_SEARCH_NAME}`)")
        if mode == "full":
            lines = [f"- {name}: {desc}" if desc else f"- {name}" for name, desc in tools]
        else:
            lines = [", ".join(name for name, _ in tools)] if len(tools) > 1 else [f"- {tools[0][0]}"]
        # A one-tool group's "<label> tools (1):" heading says nothing its single line does not.
        return "\n".join(lines if len(tools) == 1 else [f"{label} tools ({len(tools)}):", *lines])

    header = ("Deferred tool catalog (call schemas via "
              f"`{TOOL_DESCRIBE_NAME}`, invoke via `{TOOL_CALL_NAME}`):")

    def assemble_if_fits(modes: dict[str, str]) -> Optional[str]:
        # Headless one-tool lines go first, straight under the catalog header: placed between
        # groups they would read as members of the group above them.
        singles = [render_group(label, modes[label]) for label in sorted(groups)
                   if len(groups[label]) == 1 and modes[label] != "summary"]
        available_blocks = {label: render_group(label, modes[label]) for label in groups
                            if len(groups[label]) > 1 or modes[label] == "summary"}
        unavailable_blocks = {
            row["name"]: (
                f"{row['name']} ({row['tool_count']} tools unavailable: {row['unavailable']})"
                if row.get("tool_count") is not None
                else f"{row['name']} (tools unavailable: {row['unavailable']})"
            )
            for row in unavailable
        }
        blocks = [
            available_blocks[label] if label in available_blocks else unavailable_blocks[label]
            for label in sorted(available_blocks | unavailable_blocks)
        ]
        text = "\n".join([header] + singles + blocks)
        return text if math.ceil(len(text) / CHARS_PER_TOKEN) <= max_tokens else None

    for mode in ("full", "names"):  # 1. everything full; 2. everything names-only
        text = assemble_if_fits({lbl: mode for lbl in groups})
        if text is not None:
            return text, mode
    # 3. Collapse the LARGEST rendered groups first (deterministic: size then label); the servers
    # left uncollapsed get their full lines back when those fit, else names-only.
    summarized: set[str] = set()
    for lbl in sorted(groups, key=lambda lbl: (-len(render_group(lbl, "names")), lbl)):
        summarized.add(lbl)
        for rest in ("full", "names"):
            text = assemble_if_fits({g: "summary" if g in summarized else rest for g in groups})
            if text is not None:
                return text, "groups" if len(summarized) == len(groups) else "mixed"
    return None, "none"
