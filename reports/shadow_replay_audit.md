# A7 — Audit Shadow Replay (day6_step3)

Tanggal audit: run paralel A7. File yang diaudit:
`benchmarks/sprint0/day6_step3_shadow_replay.py`,
`benchmarks/sprint0/day6_step456_eval_listing_turn1.py`,
`benchmarks/sprint0/raw/day6_step3_shadow_replay_report.json`.

Tidak ada file benchmark/data yang diubah. Artefak baru:
`scripts/shadow_replay_v2.py` dan
`benchmarks/sprint0/raw/shadow_replay_v2_audit.json` (output audit, read-only
db `~/.hermes/state.db` mode=ro).

---

## 1. Temuan utama

### 1a. Replay corpus mengandung query dari sesi eval (indirect leakage)

Replay menarik **semua** sub-query `tool_search` dari `state.db` tanpa filter
tanggal maupun split. Dataset eval (`eval_test_clean_50.json`,
`eval_dev_clean_100.json`) dibangun dari session yang sama di `state.db`,
sehingga query eval ikut terekam di korpus replay. Replay **bukan** held-out.

Hasil ekstraksi ulang (`scripts/shadow_replay_v2.py`, 187 sub-query / 86 sesi —
lebih banyak dari 180/?? di report lama karena `state.db` bertambah sejak report
dibangkitkan):

| Metrik | Nilai |
|---|---|
| Session unik di korpus replay | 86 |
| Session test-set yang overlap | **19 dari 23** session test |
| Session dev-set yang overlap | 41 session dev |
| Pasangan (session_id, query) eksak yang ada di item test | **34** |
| Pasangan eksak yang ada di item dev | banyak (dev 91 item) |

Daftar `session_id` test-set yang muncul di korpus replay:

```
20261014_113609_36461223   20261015_164255_8e5e9098
20261015_172255_791808b6   20261020_162423_5c2a2920
20261022_002941_380fd6     20261104_065805_43eeb847
20261104_150241_87edc41f
cron_b3a59de616e2_20261015_033039  cron_b3a59de616e2_20261016_001637
cron_b3a59de616e2_20261017_192840  cron_b3a59de616e2_20261018_002039
cron_b3a59de616e2_20261018_044039  cron_b3a59de616e2_20261021_094052
cron_b3a59de616e2_20261021_155127  cron_b3a59de616e2_20261026_121818
cron_b3a59de616e2_20261028_011418
local-4a5fe7b03ef33fdd0ad555c0d3fec6ad7341f9a2c67264a1229f08f1a1b9019e
local-50602914f54facae810c309a271a021c18a0e5145e32d1a4b362189ca846e4e5
local-eb0da550a239180b014df594a75ea6ce6a5e81b2ba00fa445bca2d8035785012
```

Konsekuensi: angka "improved from empty" (44 kasus) dan "changed non-empty"
(37) dihitung pada populasi yang ~sebagian adalah query yang sama dengan item
eval — improvement di replay tidak bisa diklaim sebagai generalisasi.

### 1b. Metrik EMPTINESS vs RELEVANCE tercampur

Report lama hanya mengukur *emptiness*: `empty -> non-empty` otomatis
dihitung "improved". Tidak ada cek apakah hasil non-empty itu relevan.
Dari 44 kasus improved, sampling manual 20 kasus (lihat §2) menunjukkan
hanya ~separuh yang relevan; sisanya false-positive platform atau noise
lintas-server.

Angka emptiness dari report lama (untuk konteks): historis 56/180 (31.1%),
old-search 53/180 (29.4%), day5-relaxed-gate 9/180 (5.0%).
Run v2 menemukan 46 improved (187 sub-query, DB bertambah), 9+ masih kosong.

---

## 2. Sampling manual 20 kasus "improved from empty"

Kriteria relevance: (a) server/platform yang diminta query benar-benar
tersedia & cocok; (b) tool di top-5 cocok dengan intent; (c) tidak ada
mismatch platform (mis. Discord/Telegram ≠ WhatsApp).

Fakta katalog: tidak ada server discord/telegram/tiktok/linkedin; WAHA =
WhatsApp HTTP API; server github tidak punya tool release/dependabot;
integrasi eksternal umumnya hanya terjangkau via
`mcp__composio__composio_search_tools`.

| idx | query | verdict | alasan |
|---|---|---|---|
| 11 | discord fetch messages | **SALAH (platform)** | → `waha__chats_get_messages` dll. WAHA=WhatsApp, bukan Discord; + noise ui_skills/mirofish |
| 13 | discord messages | **SALAH (platform)** | → `waha__chats_*_message`; kasus yang ditandai — "discord messages" → tool WAHA adalah false positive |
| 14 | discord channel | **SALAH (platform)** | → `waha__channels_*` |
| 23 | github release | parsial | server github benar, tapi tidak ada tool release di katalog; top-hit `search_repositories`/`get_pull_request` tidak menjawab intent |
| 24 | discord send message | **SALAH (platform)** | → `waha__send_*` + `coding_agent__send_reply_to_session` |
| 25 | discord post | **SALAH (platform)** | → `waha__status_*`/`chats_overview_post` |
| 28 | github create release | parsial | `create_branch`/`create_repository`/`create_issue` — server benar, capability salah; tool release memang tidak ada |
| 46 | github repository file search Mirofish... | **relevan** | `search_code` + `search_repositories` menjawab intent file/repo search |
| 52 | dependabot alerts list repository | parsial | `list_pull_requests`/`list_commits`/`list_issues`; tidak ada tool dependabot → ceiling rendah (juga di sesi TEST) |
| 54 | composio github vulnerability alert | **relevan (gateway)** | `composio_search_tools` adalah jalur yang benar utk integrasi eksternal; `supabase__get_advisors` noise |
| 69 | composio social media scraper | **IRRELEVAN** | hasil hanya `canva__*` — nol tool composio; degraded_or_noisy sudah menandainya |
| 70 | composio create scraper | parsial | `composio_manage_skill`/`get_tool_schemas`/`manage_connections` — server benar tapi meta-tool, bukan eksekusi scraper |
| 72 | twitter scraper | parsial | `composio_search_tools` relevan; `mirofish__create_simulation_job` noise |
| 75 | tiktok scraping | **relevan (gateway)** | satu-satunya hasil `composio_search_tools` — jalur benar |
| 76 | mcp composio tiktok | parsial | composio meta-tools (`manage_connections`, `get_tool_schemas`, dst.) |
| 77 | tiktok get video | **IRRELEVAN** | `canva__get_assets`, `waha__send_video`, `figma__export_video` — platform salah semua |
| 78 | tiktok extract content | lemah | `searxng__web_url_read` setengah masuk akal; sisanya canva/figma noise |
| 79 | composio tiktok | parsial | composio meta-tools |
| 80 | tiktok API | lemah/irrelevan | `lgp_api_request`, `waha__api_*`, `supabase__get_project_url` — tidak ada yang menyentuh TikTok |
| 97 | telegram get updates messages | **IRRELEVAN** | `waha__status_new_message_id` + `github__create_or_update_file` + `figma__update_*` (juga di sesi TEST) |

**Ringkasan sampel 20:** relevan ~4 (46, 54, 75, +72 parsial),
parsial-ceiling ~6 (23, 28, 52, 70, 76, 79), false-positive platform
(discord/telegram→WAHA) 6 (11, 13, 14, 24, 25, 97),
irrelevan/noise murni 3 (69, 77, 80), lemah 1 (78).
→ Estimasi hanya **~20–35%** dari 44 kasus "improved" yang benar-benar
meningkatkan kualitas; mayoritas hanya mengubah *empty → non-empty*.

Catatan tambahan: query `agent board update card status` berulang ~10× dari
sesi cron berbeda → kasus improved/changed ter-distorsi duplikasi; metrik
per-hitung-per-kasus melebih-lebihkan dampak patch pada intent unik.

---

## 3. Rekomendasi perbaikan skrip

Untuk `day6_step3_shadow_replay.py` (dan `shadow_replay_180_all_stages` di
`day6_step456_eval_listing_turn1.py:201-253` yang punya masalah sama):

1. **Pisahkan EMPTINESS vs RELEVANCE secara eksplisit.** Laporkan dua sumbu:
   `empty_rate` (sudah ada) dan `relevance_rate` / `irrelevant_nonempty_rate`.
   Definisi relevance minimal: (a) jika query menyebut server/platform →
   minimal 1 hit dari server itu; (b) integrasi eksternal →
   `composio_search_tools` diterima sebagai relevan; (c) blacklist
   platform-mismatch (discord/telegram/slack→waha kecuali query whatsapp).
2. **Guard leakage**: muat `session_id` dari `eval_test_clean_50.json` dan
   `eval_dev_clean_100.json`; laporkan metrik replay pada subset
   `held_out = replay − eval_sessions` secara terpisah, dan tandai kasus
   improved yang berasal dari sesi eval.
3. **Persist semua kasus**, bukan `[:15]`/`[:10]` — simpan full list
   `improved_from_empty` agar audit tidak harus re-run.
4. **Dedup**: agregat per `(session_id, normalized_query)` dan laporkan
   unique-query metrics di samping raw counts (cron sessions menduplikasi
   query yang sama).
5. **Relevance floor untuk fallback**: `relaxed_gate`/`empty_fallback`
   mengisi slot dengan tool server lain (canva untuk query composio,
   github untuk query dependabot) — tambahkan penalti/penanda "cross-server
   filler" agar tidak dihitung sebagai improvement.
6. **Catatan temporal**: replay memakai katalog *saat ini* (445 tool)
   terhadap query historis; idealnya sertakan timestamp sesi dan/atau
   flag `--as-of` agar tidak membandingkan query era-lama dengan katalog
   era-baru.
7. Opsional: simpan `historical_matches` bersama hasil baru untuk analisis
   apakah runtime historis sendiri mengembalikan tool yang relevan
   (sekarang `historical_matches` hanya dipakai untuk hitung empty).

`scripts/shadow_replay_v2.py` (file baru, tidak menimpa apapun) sudah
mengimplementasikan poin 1–4 sebagian: ekstraksi full sub-query, flag
`in_test_session`/`in_dev_session`/`matches_eval_*_query`, label relevance
heuristik, dan dump semua kasus improved ke
`benchmarks/sprint0/raw/shadow_replay_v2_audit.json`.
