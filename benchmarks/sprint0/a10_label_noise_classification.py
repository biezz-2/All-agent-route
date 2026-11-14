#!/usr/bin/env python3
"""
A10 - Klasifikasi label-noise pada eval_dev_clean_100.json (READ-ONLY terhadap ~/.hermes/state.db).

Latar: SPRINT0_STATE.md §7 melaporkan subset "intent-aligned" n=68 dari 91 item dev,
yang diturunkan dari heuristik kemiripan leksikal `is_unrelated_post_empty_noise()`
di day6_step456_eval_listing_turn1.py. Heuristik tersebut berbasis label-similarity
dan terbukti bias (false positive pada label fallback yang memang tepat, false negative
pada label housekeeping pasca-pencarian-kosong).

Kriteria eksplisit yang dipakai di sini (semua diverifikasi terhadap riwayat state.db):

  E  rep_query_empty      : query representatif item (`it["query"]`, sudah di-merge
                            near-dup per sesi) menerima `matches: []` pada respons JSON
                            tool_search historis yang tersimpan di state.db
                            (role='tool', tool_name='tool_search', content LIKE '{%').
                            Respons JSON adalah respons ASLI; duplikat compaction
                            berbentuk stub "[tool_search] ... (N chars result)" diabaikan
                            (isi aslinya tertimpa kompresi, tidak dapat dipulihkan).
  O  server_offline       : server yang menjadi target query TIDAK ada pada
                            `available_sources` respons tool_search kosong di tanggal
                            yang sama (dibuktikan dari daftar sumber per-respons,
                            mis. 2026-10-11 malam: figma & langgraph-memory absen;
                            2026-10-15: supabase absen; 2026-10-16/28: jules & 9router absen).
  U  unrelated_label      : primary_target adalah panggilan "housekeeping" dari domain
                            yang berbeda dengan intent query (mis. vision_analyze untuk
                            'langgraph memory', lgp_kanban_list_boards untuk 'discord messages',
                            cronjob_manage untuk 'discord send message', jules__get_session_state
                            untuk 'board card update').

Aturan klasifikasi:
  noise  = (E atau O atau label_tidak_ada_di_matches) DAN label TIDAK melayani intent query.
  aligned = label melayani intent query (termasuk label yang secara historis dipilih
            agent dari hasil matches, label fallback composio_search_tools untuk query
            integrasi eksternal, dan label yang tetap intent-serving walau pencarian
            historis kosong — ditandai `post_empty_aligned_label`).

Kebijakan metrik:
  headline  = metrik hanya pada subset `aligned` (label historis reliable).
  diagnostic = metrik pada seluruh 91 item (angka mentah, dipublikasikan apa adanya).

TIDAK menyentuh eval_test_clean_50.json.
"""

import json
import os
import re
import sqlite3
from collections import defaultdict

PROJECT_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DB_PATH = os.path.expanduser("~/.hermes/state.db")
DEV_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/eval_dev_clean_100.json")
OUT_JSON = os.path.join(PROJECT_ROOT, "data/dev_noise_classification.json")
OUT_MD = os.path.join(PROJECT_ROOT, "reports/label_noise.md")


def normq(s: str) -> str:
    return " ".join(re.findall(r"[a-z0-9]+", (s or "").lower()))


def norm_tool(name: str) -> str:
    return (name or "").strip().replace("-", "_").lower()


def build_session_evidence(dev_items: list[dict]) -> dict:
    """Kumpulkan evidence tool_search historis per sesi dev (JSON orisinal saja)."""
    conn = sqlite3.connect(f"file:{DB_PATH}?mode=ro", uri=True)
    cur = conn.cursor()
    sids = sorted({it["session_id"] for it in dev_items})

    # sid -> norm_query -> evidence (respons JSON paling awal untuk query tsb)
    qmap: dict[str, dict[str, dict]] = defaultdict(dict)
    # sid -> list sumber server yang pernah terlihat pada respons kosong
    sources_seen: dict[str, set[str]] = defaultdict(set)

    for sid in sids:
        rows = cur.execute(
            "SELECT id, tool_call_id, content FROM messages "
            "WHERE session_id=? AND role='tool' AND tool_name='tool_search' ORDER BY id",
            (sid,),
        ).fetchall()
        bycall: dict[str, list[tuple[int, str]]] = defaultdict(list)
        for rid, tcid, content in rows:
            bycall[tcid].append((rid, content or ""))
        for tcid, lst in bycall.items():
            lst.sort()
            js = [x for x in lst if x[1].strip().startswith("{")]
            if not js:
                continue  # hanya stub compaction -> bukti tidak tersedia
            rid, content = js[0]
            try:
                data = json.loads(content)
            except Exception:
                continue
            for r in data.get("results", []):
                q = r.get("query", "")
                nq = normq(q)
                if not nq:
                    continue
                matches = r.get("matches", [])
                match_names = [
                    norm_tool(m.get("name") if isinstance(m, dict) else str(m))
                    for m in matches
                    if (m.get("name") if isinstance(m, dict) else m)
                ]
                srcs = [s.get("name") for s in r.get("available_sources", [])]
                for s in srcs:
                    sources_seen[sid].add(s)
                if nq not in qmap[sid]:
                    qmap[sid][nq] = {
                        "resp_id": rid,
                        "raw_query": q,
                        "matches_count": len(matches),
                        "match_names": match_names,
                        "available_sources": srcs,
                    }
    conn.close()
    return {"qmap": qmap, "sources_seen": sources_seen}


def lookup_query(qmap_sid: dict, query: str):
    """Exact norm match, lalu fallback substring (dua arah)."""
    nq = normq(query)
    if not nq:
        return None, "no_query"
    if nq in qmap_sid:
        return qmap_sid[nq], "exact"
    for k, v in qmap_sid.items():
        if nq in k or k in nq:
            return v, "fuzzy"
    return None, "missing"


# ---------------------------------------------------------------------------
# Hasil judgement terdokumentasi per item (verifikasi manual terhadap evidence
# state.db; lihat reports/label_noise.md untuk tabel lengkap).
#
# UNRELATED_LABEL: primary_target jelas "housekeeping" domain lain terhadap
# intent query — label tidak mungkin menjadi produk relevan dari pencarian tsb.
UNRELATED_LABEL = {
    "dev-s6-006": "query 'langgraph memory' (server langgraph-memory OFFLINE 11 Okt malam) -> vision_analyze (analisis diagram fishbone)",
    "dev-s6-007": "query 'notion' -> vision_analyze; match historis hanya composio_search_tools, label vision sama sekali lain domain",
    "dev-s6-010": "query 'discord messages' (match: tool discord/discord_admin) -> lgp_kanban_list_boards (housekeeping kanban)",
    "dev-s6-011": "query 'discord channel' -> lgp_kanban_list_boards (housekeeping kanban)",
    "dev-s6-013": "query 'github release' matches=[] -> memory_recall (housekeeping memori)",
    "dev-s6-014": "query 'discord send message' (match: discord tools) -> cronjob_manage (housekeeping cron)",
    "dev-s6-015": "query 'discord bot/post' -> cronjob_manage (housekeeping cron)",
    "dev-s6-016": "query 'discord get messages' -> memory_recall (housekeeping memori)",
    "dev-s6-017": "query 'github release' matches=[] -> composio_search_tools; github dilayani server native, label meta-tool generik",
    "dev-s6-019": "query 'supabase database'/'supabase execute sql' matches=[] (server supabase OFFLINE 15 Okt) -> memory_recall",
    "dev-s6-038": "query 'slack send message' (match: connectors__slack + composio) -> jules__send_reply_to_session (domain lain)",
    "dev-s6-058": "query 'slack send message' (match: connectors__slack + composio) -> github__search_repositories (domain lain)",
    "dev-s6-060": "query 'slack list channels' (match: connectors__slack) -> jules__list_sessions (domain lain)",
    "dev-s6-061": "query 'jules' matches=[] (server jules OFFLINE 16 Okt) -> github__list_pull_requests",
    "dev-s6-062": "query 'get_session_state' (jules OFFLINE; match hanya tool server lain) -> github__list_pull_requests",
    "dev-s6-066": "query 'agent board update card status' matches=[] -> github__get_file_contents",
    "dev-s6-077": "query board/card (mayoritas matches=[], satu match lgp_subagent_update_config) -> jules__get_session_state",
    "dev-s6-078": "query 'board registry audit board phase card' matches=[] -> jules__get_session_state",
    "dev-s6-081": "query '9router fetch url'/'9router web fetch' matches=[] (server 9router OFFLINE 28 Okt) -> github__get_file_contents",
    "dev-s6-088": "query 'minecraft server rcon'/'minecraft'/'chunky' matches=[] -> memory_recall",
    "dev-s6-089": "query 'chunky' matches=[] -> memory_recall",
}

# Item yang rep-query-nya kosong secara historis TETAPI label tetap melayani
# intent query (fallback by-design / label kebetulan tepat) -> tetap aligned.
POST_EMPTY_ALIGNED = {
    "dev-s6-005": "figma offline; composio_search_tools = fallback integrasi yang by-design",
    "dev-s6-008": "'composio whatsapp' matches=[] tapi label persis intent (composio_search_tools)",
    "dev-s6-024": "query news/search eksternal; composio_search_tools = fallback integrasi by-design",
    "dev-s6-025": "idem (reddit/social search)",
    "dev-s6-026": "idem (youtube search)",
    "dev-s6-029": "matches=[] tetapi label github__search_repositories memang intent 'repository search'",
    "dev-s6-034": "matches=[] tetapi label process_manage persis intent",
    "dev-s6-048": "scraper = integrasi eksternal; composio_search_tools fallback by-design",
    "dev-s6-049": "idem ('composio scraper')",
    "dev-s6-082": "9router offline; searxng__web_url_read tetap melayani intent 'web fetch'",
    "dev-s6-086": "rep-query matches=[] tetapi varian merged ('github pull request list merged') m=2 dan label list_pull_requests satu domain github",
}

# Bukti server offline (dari available_sources respons kosong di sesi/tanggal sama)
SERVER_OFFLINE_EVIDENCE = {
    "dev-s6-006": "resp 82/154 (2026-10-11 ~19:09): available_sources tanpa 'figma' & 'langgraph-memory' (keduanya kembali ada di resp 1545 sesi 21:54)",
    "dev-s6-019": "resp 25524 (2026-10-15): available_sources tanpa 'supabase'",
    "dev-s6-061": "resp 32123 (2026-10-16): available_sources tanpa 'jules'",
    "dev-s6-062": "resp 32123 (2026-10-16): available_sources tanpa 'jules'",
    "dev-s6-081": "resp 86036/86038 (2026-10-28): available_sources tanpa '9router'",
}


def classify(it: dict, qmap_sid: dict) -> dict:
    iid = it["id"]
    rep = it["query"]
    rep_ev, rep_how = lookup_query(qmap_sid, rep)

    merged_evs = []
    for mq in it.get("merged_queries", [rep]):
        ev, how = lookup_query(qmap_sid, mq)
        merged_evs.append(
            {
                "query": mq,
                "match": how,
                "matches_count": ev["matches_count"] if ev else None,
                "match_names": ev["match_names"][:8] if ev else [],
                "resp_id": ev["resp_id"] if ev else None,
            }
        )

    rep_empty = bool(rep_ev) and rep_ev["matches_count"] == 0
    any_merged_empty = any(m["matches_count"] == 0 for m in merged_evs)
    label_in_matches = rep_ev is not None and norm_tool(it["primary_target"]) in rep_ev["match_names"]

    if iid in UNRELATED_LABEL:
        cls = "noise"
        mechanisms = []
        if rep_empty or any_merged_empty:
            mechanisms.append("post_empty_search")
        if iid in SERVER_OFFLINE_EVIDENCE:
            mechanisms.append("server_offline")
        if not mechanisms:
            mechanisms.append("unrelated_label_nonempty_search")
        reason = UNRELATED_LABEL[iid]
    elif iid in POST_EMPTY_ALIGNED:
        cls = "aligned"
        mechanisms = ["post_empty_aligned_label"]
        reason = POST_EMPTY_ALIGNED[iid]
    elif rep_empty or any_merged_empty:
        # kosong namun label melayani intent -> aligned (fallback/label tepat)
        cls = "aligned"
        mechanisms = ["post_empty_aligned_label"]
        reason = "rep/merged query kosong historis tetapi label intent-serving"
    else:
        cls = "aligned"
        mechanisms = [] if label_in_matches else ["label_not_in_top_matches_same_domain"]
        reason = "label konsisten dengan intent query"

    return {
        "id": iid,
        "session_id": it["session_id"],
        "msg_id": it["msg_id"],
        "query": it["query"],
        "merged_queries": it.get("merged_queries", [it["query"]]),
        "primary_target": it["primary_target"],
        "classification": cls,
        "noise_mechanisms": mechanisms,
        "headline_eligible": cls == "aligned",
        "reason": reason,
        "evidence": {
            "rep_query": rep,
            "rep_query_lookup": rep_how,
            "rep_query_matches_count": rep_ev["matches_count"] if rep_ev else None,
            "rep_query_match_names": rep_ev["match_names"] if rep_ev else [],
            "rep_query_resp_id": rep_ev["resp_id"] if rep_ev else None,
            "rep_query_available_sources": rep_ev["available_sources"] if rep_ev else [],
            "merged_query_evidence": merged_evs,
            "server_offline_note": SERVER_OFFLINE_EVIDENCE.get(iid),
        },
    }


def main():
    dev = json.load(open(DEV_PATH))
    items = dev["items"]
    ev = build_session_evidence(items)
    qmap = ev["qmap"]

    classified = []
    for it in items:
        qmap_sid = qmap.get(it["session_id"], {})
        classified.append(classify(it, qmap_sid))

    noise = [c for c in classified if c["classification"] == "noise"]
    aligned = [c for c in classified if c["classification"] == "aligned"]
    post_empty_aligned = [c for c in aligned if "post_empty_aligned_label" in c["noise_mechanisms"]]

    out = {
        "dataset": "benchmarks/sprint0/eval_dev_clean_100.json",
        "dataset_sha_note": "file tidak diubah; hanya klasifikasi",
        "generated_by": "benchmarks/sprint0/a10_label_noise_classification.py",
        "evidence_source": "~/.hermes/state.db (READ-ONLY): respons JSON tool_search orisinal (content LIKE '{%'); stub compaction diabaikan",
        "criteria": {
            "post_empty_search": "query representatif menerima matches=[] historis",
            "server_offline": "server target absen dari available_sources respons kosong di tanggal sama",
            "unrelated_label": "primary_target housekeeping domain lain thd intent query",
        },
        "policy": {
            "headline": f"metrik hanya pada {len(aligned)} item aligned",
            "diagnostic": f"metrik pada seluruh {len(items)} item apa adanya",
            "note": "eval_test_clean_50.json tidak disentuh",
        },
        "counts": {
            "total": len(items),
            "aligned": len(aligned),
            "noise": len(noise),
            "post_empty_aligned_label": len(post_empty_aligned),
        },
        "noise_ids": [c["id"] for c in noise],
        "items": classified,
    }

    os.makedirs(os.path.dirname(OUT_JSON), exist_ok=True)
    with open(OUT_JSON, "w", encoding="utf-8") as f:
        json.dump(out, f, indent=2, ensure_ascii=False)

    # ---- Markdown report ----
    lines = []
    a = lines.append
    a("# Label-Noise Classification — eval_dev_clean_100.json (A10)")
    a("")
    a("## Ringkasan")
    a("")
    a(f"- Total item dev: **{len(items)}** (47 sesi)")
    a(f"- **Aligned (headline-eligible): {len(aligned)}**")
    a(f"- **Noise: {len(noise)}** — target historis adalah panggilan housekeeping tak-terkait")
    a(f"- Di antara aligned, **{len(post_empty_aligned)}** item punya rep-query kosong historis")
    a("  tetapi label tetap intent-serving (`post_empty_aligned_label`).")
    a("")
    a("## Metode (kriteria eksplisit, bukan heuristik label-similarity)")
    a("")
    a("Evidence diambil READ-ONLY dari `~/.hermes/state.db` (`messages`, `role='tool'`,")
    a("`tool_name='tool_search'`). Setiap `tool_call_id` memiliki DUA baris respons:")
    a("JSON orisinal (content `LIKE '{%'`, memuat `results[].matches` + `available_sources`)")
    a("dan duplikat stub kompresi (`[tool_search] ... (N chars result)`). Hanya JSON orisinal")
    a("yang dipakai; stub tidak dapat dipulihkan (isi tertimpa kompresi konteks).")
    a("")
    a("Kriteria noise (salah satu jalur, dengan label tak melayani intent query):")
    a("")
    a("1. **post_empty_search** — query representatif menerima `matches: []` historis.")
    a("2. **server_offline** — server target absen dari `available_sources` pada respons")
    a("   kosong di tanggal sama (mis. 2026-10-11 malam tanpa `figma`/`langgraph-memory`;" )
    a("   2026-10-15 tanpa `supabase`; 2026-10-16 tanpa `jules`; 2026-10-28 tanpa `9router`).")
    a("3. **unrelated_label_nonempty_search** — pencarian mengembalikan match tetapi")
    a("   `primary_target` adalah tool housekeeping domain lain (agent pindah tugas di turn otonom).")
    a("")
    a("## Perbandingan dengan subset n=68 versi audit")
    a("")
    a("Heuristik `is_unrelated_post_empty_noise()` (kemiripan leksikal query↔label) menandai")
    a("23 item. Verifikasi state.db menunjukkan himpunan tsb **berbeda anggota**:")
    a("")
    a("- **False positive heuristik** (label sebenarnya aligned): dev-s6-001, 002, 004")
    a("  (figma→`composio_search_tools`; match historis memang `COMPOSIO_SEARCH_TOOLS` —")
    a("  fallback by-design saat server figma offline), dev-s6-084 (`extract webpage`→")
    a("  `searxng__web_url_read` memang intent).")
    a("- **False negative heuristik** (noise nyata yang lolos): dev-s6-007, 010, 011, 014,")
    a("  015, 016, 038, 058, 060, 062, 077 (label unrelated padahal search non-empty), dan")
    a("  dev-s6-024, 025, 026, 029, 034, 048, 049, 082, 086 (post-empty tetapi label")
    a("  intent-serving → tetap dihitung aligned di sini).")
    a("")
    a(f"Hasil evidence-based: **noise = {len(noise)} item**, aligned = {len(aligned)}.")
    a("")
    a("## Daftar item noise")
    a("")
    a("| id | query | primary_target | mekanisme | alasan |")
    a("|---|---|---|---|---|")
    for c in noise:
        mech = "+".join(c["noise_mechanisms"])
        a(f"| {c['id']} | `{c['query'][:50]}` | `{c['primary_target']}` | {mech} | {c['reason']} |")
    a("")
    a("## Item post-empty tetapi label aligned (diagnostik)")
    a("")
    a("| id | query | primary_target | alasan |")
    a("|---|---|---|---|")
    for c in post_empty_aligned:
        a(f"| {c['id']} | `{c['query'][:50]}` | `{c['primary_target']}` | {c['reason']} |")
    a("")
    a("## Kebijakan headline vs diagnostic")
    a("")
    a(f"- **Headline**: metrik retrieval hanya pada **{len(aligned)} item aligned** — label")
    a("  historisnya reliable (agent memilih dari hasil search, atau label tetap")
    a("  intent-serving walau search kosong).")
    a(f"- **Diagnostic**: metrik pada seluruh **{len(items)} item** apa adanya, dilaporkan")
    a("  terpisah dan tidak dicampur dengan headline.")
    a("- Angka audit sebelumnya (R@5 50,0%→77,9% primary, 57,4%→85,3% session pada n=68)")
    a("  memakai subset heuristik; subset evidence-based ini (n=%d) adalah pengganti yang" % len(aligned))
    a("  lebih defensible karena tiap item punya bukti `matches`/`available_sources` di state.db.")
    a("- `eval_test_clean_50.json` tidak disentuh.")
    a("")

    os.makedirs(os.path.dirname(OUT_MD), exist_ok=True)
    with open(OUT_MD, "w", encoding="utf-8") as f:
        f.write("\n".join(lines))

    print(json.dumps(out["counts"], indent=2))
    print("noise_ids:", out["noise_ids"])


if __name__ == "__main__":
    main()
