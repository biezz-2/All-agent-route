# 20 Sampel Pasangan Prompt -> Tool untuk Review Manual Manusia

> Diekstrak secara empiris dari riwayat nyata Hermes (`~/.hermes/state.db`) dengan rahasia yang telah diredaksi.

| No | ID | Cuplikan Prompt User | Target Tools yang Dipanggil | Jenis Tool |
| :--- | :--- | :--- | :--- | :--- |
| 1 | `eval-046` | kemudian ketika saya membuka page chat di hermes dashboard https://hermes.biezz.my.id/biezz/main/cha... | `terminal` | Native Only |
| 2 | `eval-090` | Independently review the implemented seven-platform simulation changes in the repository. Do not mod... | `read_file`, `search_files`, `skill_view`, `terminal` | Native Only |
| 3 | `eval-059` | rangkum chat WhatsApp hari ini | `terminal` | Native Only |
| 4 | `eval-035` | [Triggering message id: `1560674404780740718` — use as `message_id` for reply/react/pin via the disc... | `mcp__figma__use_figma`, `terminal` | MCP + Native |
| 5 | `eval-040` | [lucifiz] ya setup 4 subagent agar pekerjaan lebih cepat selesai. | `mcp__github_biezz_2__create_repository`, `terminal` | MCP + Native |
| 6 | `eval-033` | [Triggering message id: `1559148867835011122` — use as `message_id` for reply/react/pin via the disc... | `mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS`, `mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL`, `terminal`, `tool_call` | MCP + Native |
| 7 | `eval-030` | [lucifiz] yasudah kalau begitu analisis secara lengkap, komprehensif, dan juga mendetail agar kamu t... | `delegate_task`, `mcp__jules__create_session`, `mcp__langgraph_memory__lgp_kanban_create_board`, `mcp__langgraph_memory__lgp_kanban_create_card` (+7 lainnya) | MCP + Native |
| 8 | `eval-016` | Uji end-to-end API dispatch Ruang, validasi keamanan payload, verifikasi kanban task lifecycle, dan ... | `read_file`, `search_files`, `terminal` | Native Only |
| 9 | `eval-093` | [Attabi | Slack user [REDACTED_SLACK_USER_ID]] analisis PR yang open di repo _biezz-2/OSIS-SMAIT-FI-WEBSITE-WI... | `mcp__github_biezz_2__get_pull_request_files`, `mcp__github_biezz_2__list_pull_requests`, `read_file` | MCP + Native |
| 10 | `eval-025` | [lucifiz] ya silahkan tambahkan semua poin diatas | `delegate_task`, `mcp__langgraph_memory__lgp_kanban_create_card`, `tool_describe` | MCP + Native |
| 11 | `eval-041` | [lucifiz] [ASYNC DELEGATION BATCH COMPLETE — deleg_1502cbc0] A background fan-out unit you dispatche... | `read_file`, `tool_describe` | Native Only |
| 12 | `eval-096` | [lucifiz] lalu apakah website osis dan juga dashboard nya sudah menyala? | `terminal` | Native Only |
| 13 | `eval-069` | [lucifiz] ya lanjutkan | `mcp__mirofish__list_projects`, `search_files`, `terminal`, `tool_describe` | MCP + Native |
| 14 | `eval-098` | [Triggering message id: `1564009977163816980` — use as `message_id` for reply/react/pin via the disc... | `mcp__waha__send_file`, `terminal` | MCP + Native |
| 15 | `eval-089` | [lucifiz] apakah kamu bisa ssh ke 192.168.101.19 | `mcp__langgraph_memory__memory_recall`, `terminal` | MCP + Native |
| 16 | `eval-024` | [lucifiz] setelah ter pool ke github, lalu akses jules lalu suruh dia menganalisis semua halaman UI ... | `execute_code`, `mcp__jules__create_session`, `mcp__jules__get_session_state`, `mcp__jules__list_sessions` (+4 lainnya) | MCP + Native |
| 17 | `eval-028` | gunakan databasenya menggunakan supabase. kamu coba akses menggunakan MCP supabase untuk setup. | `mcp__supabase__list_tables`, `patch`, `read_file`, `terminal` (+1 lainnya) | MCP + Native |
| 18 | `eval-095` | [lucifiz] hai apakah kamu bisa berbahasa indonesia. dan apakah kamu bisa mengakses MCP figma dan jug... | `mcp__composio__COMPOSIO_MANAGE_CONNECTIONS`, `tool_call`, `tool_describe`, `tool_search` | MCP + Native |
| 19 | `eval-062` | Kan saya Sudah bilang jika kamu Ingin audit jangan menggunakan github.action action. Karena saya bel... | `memory`, `terminal` | Native Only |
| 20 | `eval-036` | [CONTEXT COMPACTION — REFERENCE ONLY] Earlier turns were compacted into the summary below. This is a... | `browser_exec`, `browser_vault_list`, `mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL`, `mcp__composio__COMPOSIO_SEARCH_TOOLS` (+7 lainnya) | MCP + Native |