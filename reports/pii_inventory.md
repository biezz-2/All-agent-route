# D2 — Inventaris PII di Git History (8 commit)

Branch: `agent/D2` · Worktree: `All-Agent-Route-wt/D2`
Metode: `git show <commit>` per file + `git grep` pada tree tiap commit. Semua nilai PII **diredaksi** — hanya jenis & jumlah.
Catatan: `eval_test_clean_50.json` TIDAK disentuh.

## Ringkasan Temuan Kritis

| Temuan | Lokasi | Status |
|---|---|---|
| Blok kredensial nyata (nama user + password) | `eval_dev_100.json` @ `ecb7cf9` | Dihapus di rewrite `799a413`, tapi **masih ada di history** |
| Email asli | `eval_dev_100.json` @ `ecb7cf9` | Sama — hanya di history |
| Log sesi SSH + public key `ssh-ed25519` | `eval_test_50.json`, `eval_dev_100.json` @ `ecb7cf9` | Sama — hanya di history |
| Discord invite URL | `eval_dev_100.json`, `eval_dev_clean_100.json` @ `799a413`+ | **Persisten sampai `9690138`** di `eval_dev_100.json` |
| Slack user ID (1 uniq) + username (`[lucifiz]`, `[Attabi …]`) | semua file eval prompt-format | Persisten di `eval_dev_100.json`, `eval_test_50.json`, `eval_test_clean_50.json` |
| Path `/home/biezz` | ~15 file lintas commit | Persisten (path absolut user) |
| `phone_62` literal | — | **0** — tidak ada nomor HP riil; 1 angka "nomor saya" ternyata Discord message-id snowflake |

## Detail per Commit

### `ecb7cf9` — chore(sprint0): day 2 audit + eval dataset

| File | Jenis PII | Jumlah (occ/uniq) |
|---|---|---|
| `benchmarks/sprint0/eval_dev_100.json` | slack_user_id | 8 / 1 |
| | email (1 asli + domain pribadi) | 1 / 1 |
| | **kredensial: password user** | 57 / 7 |
| | **nama user non-regex** (Malik, KPT, Attabi, attab) | incl. di atas |
| | ssh_log/pubkey (`ssh-ed25519`, `AAAAC3…`, IP `192.168.x`) | 18 / 4 |
| | IP internal | 2 / 1 |
| | path `/home/biezz` | 60 / 1 |
| | domain pribadi `*.biezz.*` | 52 / 1 |
| | username tag `[lucifiz]`/`[Attabi…]` | 90 / 2 |
| | discord_msgid (snowflake) | 22 / 22 |
| | phone_62 | 0 |
| `benchmarks/sprint0/eval_test_50.json` | slack_user_id | 6 / 1 |
| | ssh_log/pubkey + IP internal | 5 / 4 |
| | kredensial (word) | 2 / 2 |
| | path `/home/biezz` | 4 / 1 |
| | username tag | 43 / 2 |
| | discord_msgid | 12 / 12 |
| | domain pribadi | 4 / 2 |
| `benchmarks/sprint0/eval_20_samples_review.md` | slack_user_id | 1 / 1 |
| | username tag + IP internal + domain | 10 / 2 (+1/+1/+1) |
| | discord_msgid | 3 / 3 |
| `benchmarks/sprint0/raw/raw_request_payload.json` *(diintroduce `99e98f0`, hadir di sini)* | email (2, contoh/fake) | 3 / 2 |
| | path `/home/biezz` | 38 / 1 |
| | IP internal | 1 / 1 |
| `benchmarks/sprint0/raw/system_audit_summary.json` | path `/home/biezz` | 27 / 1 |
| `benchmarks/sprint0/{extract_eval_dataset,step0_2_server_table,step0_3_skill_prompt_tokens,step0_4_arm_b_profiles,audit_step0_2_system}.py`, `day1_report.md`, `day2_report.md` | path `/home/biezz` | 1–3 per file |
| `docs/TECH_STACK_FINAL.md` | path `/home/biezz` + slack_user_id | 1 / 1 |

### `799a413` — docs(sprint0): cleaned eval sets + raw logs

Rewrite `eval_dev_100.json`/`eval_test_50.json` (kredensial & SSH log hilang), tambah file clean:

| File | Jenis PII | Jumlah (occ/uniq) |
|---|---|---|
| `benchmarks/sprint0/eval_dev_100.json` (rewrite) | **discord_invite** | 1 / 1 |
| | slack_user_id | 10 / 1 |
| | username tag | 31 / 2 |
| | path `/home/biezz` | 3 / 1 |
| `benchmarks/sprint0/eval_dev_clean_100.json` (baru) | discord_invite | 1 / 1 |
| | slack_user_id | 10 / 1 |
| | username tag | 31 / 2 |
| | path `/home/biezz` | 3 / 1 |
| `benchmarks/sprint0/eval_test_50.json` (rewrite) | slack_user_id | 3 / 1 |
| | username tag | 21 / 2 |
| | domain pribadi | 2 / 1 |
| `benchmarks/sprint0/eval_test_clean_50.json` (baru) | slack_user_id | 3 / 1 |
| | username tag | 21 / 2 |
| | domain pribadi | 2 / 1 |
| `benchmarks/sprint0/raw/eval_tool_search_recall_report.json` (baru) | slack_user_id | 2 / 1 |
| | username tag | 4 / 2 |
| | path `/home/biezz` | 1 / 1 |
| `benchmarks/sprint0/raw/hop2_hermes_to_llm.json` (baru) | kata "password" (doc schema, bukan nilai) | 1 / 1 |
| `benchmarks/sprint0/raw/raw_request_payload.json` | (persist dari `99e98f0`) email fake + path + IP | spt. di atas |

### `1741a33` — eval_dev_clean_54.json + step0_5_clean_dev_eval.py

| File | Jenis PII | Jumlah |
|---|---|---|
| `benchmarks/sprint0/eval_dev_clean_54.json` | — | bersih (format `query` pendek, tanpa tag nama) |
| `benchmarks/sprint0/step0_5_clean_dev_eval.py` | path `/home/biezz` | 1 |

### `c1a67d8` / `fd12ee6` — supervisor stdio (add + revert)

| File | Jenis PII | Jumlah |
|---|---|---|
| `.state/validation/validation-omnigate-p01.md` | kata "passwords" generik di dok validasi | 1 |
| lainnya (`.state/*`, `src/*`, `dist/*`, `tests/*`) | — | 0 |

### `2151b61` — day5 step A/B/C + eval_dev_clean_100 rewrite

| File | Jenis PII | Jumlah |
|---|---|---|
| `benchmarks/sprint0/eval_dev_clean_100.json` (rewrite format clean) | discord_invite, slack, nama tag | **0** (tersanitasi) |
| `benchmarks/sprint0/eval_dev_clean_44.json` (baru) | — | bersih |
| `benchmarks/sprint0/raw/day5_step{AB,C}_*.json` (baru) | — | bersih |
| `day5_stepAB_reconcile_and_realworld.py`, `day5_stepC_clean_dataset.py` | path `/home/biezz` | 1 per file |

Catatan: `eval_dev_100.json` & `eval_test_50.json` versi `799a413` (dengan invite + slack + nama) **masih ada di tree** commit ini.

### `0315fb2` — failing test gate_token

| File | Jenis PII | Jumlah |
|---|---|---|
| `benchmarks/sprint0/raw/day5_stepD6_failing_test_output.txt` | path `/home/biezz` | 1 |
| `hermes_search_fix/PINNED_VERSION.json` | path `/home/biezz` | 1 |
| `hermes_search_fix/tests/test_gate_token_df0.py` | path `/home/biezz` | 1 |

### `9690138` — day5 step D7-D8

| File | Jenis PII | Jumlah |
|---|---|---|
| `benchmarks/sprint0/day5_stepD_eval_and_listing.py` | path `/home/biezz` (PROJECT_DIR, UPSTREAM_ROOT) | 2 |
| `benchmarks/sprint0/raw/day5_stepD7_passing_test_output.txt` | path `/home/biezz` | 2 |
| `benchmarks/sprint0/SPRINT0_STATE.md` | path `/home/biezz` | 2 |
| `hermes_search_fix/tests/test_gate_token_df0.py` | path `/home/biezz` | 1 |
| `benchmarks/sprint0/raw/day5_stepD_eval_report.json` | — | bersih |

## PII Non-Regex yang Berpotensi Lolos

1. **Kredensial plaintext** — `eval_dev_100.json` @ `ecb7cf9`: blok "Password …" untuk ≥2 akun + email pemilik. Bukan pola `phone_62`/`discord`/`slack` — hanya ketahuan via kata "password/kredensial".
2. **Nama orang** — "Attabi" (juga username Windows `C:\Users\attab`), "Malik", "KPT", "lucifiz", "biezz"/"nbiezz" (system user) tersebar di prompt eval & log SSH.
3. **Email asli** — 1 alamat gmail pribadi di `eval_dev_100.json` @ `ecb7cf9`.
4. **SSH session log + public key** — `eval_test_50.json`/`eval_dev_100.json` @ `ecb7cf9`: hostname `*-aws-souteast-*`, IP `192.168.101.19`, prompt shell `[user@host ~]$`, key `ssh-ed25519 AAAA…`.
5. **Slack user ID** — 1 ID unik (`U…`, format `<@U…>`) muncul di eval files, `eval_20_samples_review.md`, `eval_tool_search_recall_report.json`, `docs/TECH_STACK_FINAL.md`.
6. **Discord invite** — 1 URL `discord.gg/<code>` di `eval_dev_100.json` + `eval_dev_clean_100.json` @ `799a413` (persist di `eval_dev_100.json` sampai `9690138`).
7. **Discord message-id snowflakes** — puluhan ID 17–19 digit di eval files (identifier pesan, bukan PII langsung tapi quasi-identifier).
8. **Path absolut `/home/biezz`** — ≥15 file; juga `C:\Users\attab` di log SSH.
9. **Domain/IP infrastruktur pribadi** — `*.biezz.my.id`, hostname AWS, IP `192.168.101.19`.
10. **`phone_62`**: tidak ada nomor HP format `+62`/`08xx` di seluruh 8 commit. Satu angka panjang di prompt "…itu Nomor saya" adalah Discord message-id snowflake (bukan telepon).

## Rekomendasi

- PII terberat (kredensial, email, SSH key) hanya ada di `ecb7cf9`; rewrite `799a413` membersihkannya dari working tree, tapi **history masih menyimpan** — perlu `git filter-repo`/BFG bila repo akan dipublish.
- `discord_invite` + slack ID + username tag masih persist di `eval_dev_100.json`/`eval_test_50.json`/`eval_test_clean_50.json` hingga `9690138`.
