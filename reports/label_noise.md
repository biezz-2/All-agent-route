# Label-Noise Classification — eval_dev_clean_100.json (A10)

## Ringkasan

- Total item dev: **91** (47 sesi)
- **Aligned (headline-eligible): 70**
- **Noise: 21** — target historis adalah panggilan housekeeping tak-terkait
- Di antara aligned, **11** item punya rep-query kosong historis
  tetapi label tetap intent-serving (`post_empty_aligned_label`).

## Metode (kriteria eksplisit, bukan heuristik label-similarity)

Evidence diambil READ-ONLY dari `~/.hermes/state.db` (`messages`, `role='tool'`,
`tool_name='tool_search'`). Setiap `tool_call_id` memiliki DUA baris respons:
JSON orisinal (content `LIKE '{%'`, memuat `results[].matches` + `available_sources`)
dan duplikat stub kompresi (`[tool_search] ... (N chars result)`). Hanya JSON orisinal
yang dipakai; stub tidak dapat dipulihkan (isi tertimpa kompresi konteks).

Kriteria noise (salah satu jalur, dengan label tak melayani intent query):

1. **post_empty_search** — query representatif menerima `matches: []` historis.
2. **server_offline** — server target absen dari `available_sources` pada respons
   kosong di tanggal sama (mis. 2026-10-11 malam tanpa `figma`/`langgraph-memory`;
   2026-10-15 tanpa `supabase`; 2026-10-16 tanpa `jules`; 2026-10-28 tanpa `9router`).
3. **unrelated_label_nonempty_search** — pencarian mengembalikan match tetapi
   `primary_target` adalah tool housekeeping domain lain (agent pindah tugas di turn otonom).

## Perbandingan dengan subset n=68 versi audit

Heuristik `is_unrelated_post_empty_noise()` (kemiripan leksikal query↔label) menandai
23 item. Verifikasi state.db menunjukkan himpunan tsb **berbeda anggota**:

- **False positive heuristik** (label sebenarnya aligned): dev-s6-001, 002, 004
  (figma→`composio_search_tools`; match historis memang `COMPOSIO_SEARCH_TOOLS` —
  fallback by-design saat server figma offline), dev-s6-084 (`extract webpage`→
  `searxng__web_url_read` memang intent).
- **False negative heuristik** (noise nyata yang lolos): dev-s6-007, 010, 011, 014,
  015, 016, 038, 058, 060, 062, 077 (label unrelated padahal search non-empty), dan
  dev-s6-024, 025, 026, 029, 034, 048, 049, 082, 086 (post-empty tetapi label
  intent-serving → tetap dihitung aligned di sini).

Hasil evidence-based: **noise = 21 item**, aligned = 70.

## Daftar item noise

| id | query | primary_target | mekanisme | alasan |
|---|---|---|---|---|
| dev-s6-006 | `langgraph memory` | `vision_analyze` | post_empty_search+server_offline | query 'langgraph memory' (server langgraph-memory OFFLINE 11 Okt malam) -> vision_analyze (analisis diagram fishbone) |
| dev-s6-007 | `notion` | `vision_analyze` | unrelated_label_nonempty_search | query 'notion' -> vision_analyze; match historis hanya composio_search_tools, label vision sama sekali lain domain |
| dev-s6-010 | `discord messages` | `mcp__langgraph_memory__lgp_kanban_list_boards` | unrelated_label_nonempty_search | query 'discord messages' (match: tool discord/discord_admin) -> lgp_kanban_list_boards (housekeeping kanban) |
| dev-s6-011 | `discord channel` | `mcp__langgraph_memory__lgp_kanban_list_boards` | unrelated_label_nonempty_search | query 'discord channel' -> lgp_kanban_list_boards (housekeeping kanban) |
| dev-s6-013 | `github release` | `mcp__langgraph_memory__memory_recall` | post_empty_search | query 'github release' matches=[] -> memory_recall (housekeeping memori) |
| dev-s6-014 | `discord send message` | `cronjob_manage` | unrelated_label_nonempty_search | query 'discord send message' (match: discord tools) -> cronjob_manage (housekeeping cron) |
| dev-s6-015 | `discord bot` | `cronjob_manage` | unrelated_label_nonempty_search | query 'discord bot/post' -> cronjob_manage (housekeeping cron) |
| dev-s6-016 | `discord get messages` | `mcp__langgraph_memory__memory_recall` | unrelated_label_nonempty_search | query 'discord get messages' -> memory_recall (housekeeping memori) |
| dev-s6-017 | `github release` | `mcp__composio__composio_search_tools` | post_empty_search | query 'github release' matches=[] -> composio_search_tools; github dilayani server native, label meta-tool generik |
| dev-s6-019 | `supabase database` | `mcp__langgraph_memory__memory_recall` | post_empty_search+server_offline | query 'supabase database'/'supabase execute sql' matches=[] (server supabase OFFLINE 15 Okt) -> memory_recall |
| dev-s6-038 | `slack send message` | `mcp__jules__send_reply_to_session` | unrelated_label_nonempty_search | query 'slack send message' (match: connectors__slack + composio) -> jules__send_reply_to_session (domain lain) |
| dev-s6-058 | `slack send message` | `mcp__github_biezz_2__search_repositories` | unrelated_label_nonempty_search | query 'slack send message' (match: connectors__slack + composio) -> github__search_repositories (domain lain) |
| dev-s6-060 | `slack list channels` | `mcp__jules__list_sessions` | unrelated_label_nonempty_search | query 'slack list channels' (match: connectors__slack) -> jules__list_sessions (domain lain) |
| dev-s6-061 | `jules` | `mcp__github_biezz_2__list_pull_requests` | post_empty_search+server_offline | query 'jules' matches=[] (server jules OFFLINE 16 Okt) -> github__list_pull_requests |
| dev-s6-062 | `get_session_state` | `mcp__github_biezz_2__list_pull_requests` | server_offline | query 'get_session_state' (jules OFFLINE; match hanya tool server lain) -> github__list_pull_requests |
| dev-s6-066 | `agent board update card status` | `mcp__github_biezz_2__get_file_contents` | post_empty_search | query 'agent board update card status' matches=[] -> github__get_file_contents |
| dev-s6-077 | `board card update status registry` | `mcp__jules__get_session_state` | post_empty_search | query board/card (mayoritas matches=[], satu match lgp_subagent_update_config) -> jules__get_session_state |
| dev-s6-078 | `board registry audit board phase card` | `mcp__jules__get_session_state` | post_empty_search | query 'board registry audit board phase card' matches=[] -> jules__get_session_state |
| dev-s6-081 | `9router fetch url` | `mcp__github_biezz_2__get_file_contents` | post_empty_search+server_offline | query '9router fetch url'/'9router web fetch' matches=[] (server 9router OFFLINE 28 Okt) -> github__get_file_contents |
| dev-s6-088 | `minecraft server rcon` | `mcp__langgraph_memory__memory_recall` | post_empty_search | query 'minecraft server rcon'/'minecraft'/'chunky' matches=[] -> memory_recall |
| dev-s6-089 | `chunky` | `mcp__langgraph_memory__memory_recall` | post_empty_search | query 'chunky' matches=[] -> memory_recall |

## Item post-empty tetapi label aligned (diagnostik)

| id | query | primary_target | alasan |
|---|---|---|---|
| dev-s6-005 | `figma diagram` | `mcp__composio__composio_search_tools` | figma offline; composio_search_tools = fallback integrasi yang by-design |
| dev-s6-008 | `composio whatsapp` | `mcp__composio__composio_search_tools` | 'composio whatsapp' matches=[] tapi label persis intent (composio_search_tools) |
| dev-s6-024 | `news search web current karhutla Indonesia` | `mcp__composio__composio_search_tools` | query news/search eksternal; composio_search_tools = fallback integrasi by-design |
| dev-s6-025 | `reddit search posts Indonesia forest fires` | `mcp__composio__composio_search_tools` | idem (reddit/social search) |
| dev-s6-026 | `youtube search videos karhutla Indonesia` | `mcp__composio__composio_search_tools` | idem (youtube search) |
| dev-s6-029 | `github repository file search Mirofish enterprise ` | `mcp__github_biezz_2__search_repositories` | matches=[] tetapi label github__search_repositories memang intent 'repository search' |
| dev-s6-034 | `process manage poll background test` | `process_manage` | matches=[] tetapi label process_manage persis intent |
| dev-s6-048 | `scraper creator` | `mcp__composio__composio_search_tools` | scraper = integrasi eksternal; composio_search_tools fallback by-design |
| dev-s6-049 | `composio scraper` | `mcp__composio__composio_search_tools` | idem ('composio scraper') |
| dev-s6-082 | `9router web fetch` | `mcp__searxng__web_url_read` | 9router offline; searxng__web_url_read tetap melayani intent 'web fetch' |
| dev-s6-086 | `github dependabot alerts repository` | `mcp__github_biezz_2__list_pull_requests` | rep-query matches=[] tetapi varian merged ('github pull request list merged') m=2 dan label list_pull_requests satu domain github |

## Kebijakan headline vs diagnostic

- **Headline**: metrik retrieval hanya pada **70 item aligned** — label
  historisnya reliable (agent memilih dari hasil search, atau label tetap
  intent-serving walau search kosong).
- **Diagnostic**: metrik pada seluruh **91 item** apa adanya, dilaporkan
  terpisah dan tidak dicampur dengan headline.
- Angka audit sebelumnya (R@5 50,0%→77,9% primary, 57,4%→85,3% session pada n=68)
  memakai subset heuristik; subset evidence-based ini (n=70) adalah pengganti yang
  lebih defensible karena tiap item punya bukti `matches`/`available_sources` di state.db.
- `eval_test_clean_50.json` tidak disentuh.
