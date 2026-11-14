# D1 — Inventaris Secret di Git History (tanpa nilai)

**Worktree**: `All-Agent-Route-wt/D1` · **Branch**: `agent/D1` · **Tanggal**: audit D1 (run 50 agent)
**Cakupan**: `git rev-list --all` (66 commit, semua branch termasuk `agent/D3` dkk.), pathspec mengecualikan `node_modules` untuk scan nilai; working tree diverifikasi terpisah.
**Prinsip**: tidak ada nilai secret/PII yang dicetak di laporan ini — hanya commit, file, tipe, dan lokasi baris.

## 1. Ringkasan Eksekutif

| Kategori | Status |
|---|---|
| `github_pat_` (fine-grained GitHub PAT, nilai asli ~90 char) | **TERKONFIRMASI** di 7 commit pada file dataset eval |
| PII (`phone_62`/`+62`, Discord invite, Slack user ID `U0…`/`<@U…>`) | **TERKONFIRMASI** di 8 commit pada file dataset eval |
| Secret lain (`ghp_/gho_/ghu_/ghs_/ghr_`, `sk-`, `sbp_`, `xox*`, `AKIA/ASIA`, JWT `eyJ…`, Bearer) | Hanya fixture sintetis di `tests/security.test.ts` & `benchmarks/sprint0/test_redaction.py` — **bukan secret asli** |
| Temuan tambahan di luar audit | Commit `bf24219` (`reports/rewrite_runbook.md`, branch `agent/D3`) **mengulang nilai asli** yang bocor (PAT prefix, invite Discord, nomor HP, Slack ID) |
| Working tree HEAD | **0 temuan nilai asli** (hanya nama pola/regex & fixture uji) |

## 2. Metodologi

1. `git log --all -S 'github_pat_' --oneline` → hanya 4 commit (`799a413`, `2151b61`, `ecb7cf9`, `6407ad7`) karena `-S` hanya menangkap perubahan *jumlah kemunculan* string; commit antara yang mewarisi blob kotor tidak terdeteksi — maka verifikasi dilakukan per-commit via `git grep` pada tree tiap commit.
2. Scan pola per commit (`git grep -l -E <pola> <commit> -- <pathspec>`), pola: `github_pat_`, `gh[pousr]_`, `sbp_`, `xox[baprs]-`, `AKIA|ASIA`, `sk-`, JWT `eyJ….`, `phone_62`/`+62`/`62<9-13 digit>`, `discord.gg/` & `discord.com/invite/`, Slack ID `<@U…>`/`U0…`.
3. Setiap kandidat diverifikasi manual (konten di-mask sebelum evaluasi); pembedaan nilai asli vs. referensi pola/resmi.

## 3. Temuan Nilai Asli — `github_pat_` (GitHub fine-grained PAT)

Lokasi nilai: field `"query"` baris **203** (prefix query: `[<nama> | Slack user <@U0…>] … github_pat_…`).

| Commit | File | Catatan |
|---|---|---|
| `799a413` | `benchmarks/sprint0/eval_dev_100.json:203` | Introduksi (bersama `eval_dev_clean_100.json:203`) |
| `799a413` | `benchmarks/sprint0/eval_dev_clean_100.json:203` | |
| `1741a33` | `benchmarks/sprint0/eval_dev_100.json:203` | mewarisi blob |
| `1741a33` | `benchmarks/sprint0/eval_dev_clean_100.json:203` | |
| `c1a67d8` | `benchmarks/sprint0/eval_dev_100.json:203` | mewarisi blob |
| `c1a67d8` | `benchmarks/sprint0/eval_dev_clean_100.json:203` | |
| `fd12ee6` | `benchmarks/sprint0/eval_dev_100.json:203` | mewarisi blob |
| `fd12ee6` | `benchmarks/sprint0/eval_dev_clean_100.json:203` | |
| `2151b61` | `benchmarks/sprint0/eval_dev_100.json:203` | `eval_dev_clean_100.json` sudah tidak memuat token (regenerasi/redaksi clean set) |
| `0315fb2` | `benchmarks/sprint0/eval_dev_100.json:203` | |
| `9690138` | `benchmarks/sprint0/eval_dev_100.json:203` | |

- Commit `6407ad7` (`security(sprint0-d6-1): scan secrets/PII, add comprehensive redactor…`) menghapus token dari working tree; blob tetap ada di 7 commit di atas.
- Commit `ecb7cf9` **tidak** memuat `github_pat_` (hanya PII — lihat §4).
- **Aksi wajib**: rotasi/revoke PAT di GitHub; rewrite history atau terima eksposur (keputusan ada di runbook D3).

## 4. Temuan Nilai Asli — PII dataset (8 commit)

Commit: `ecb7cf9`, `799a413`, `1741a33`, `c1a67d8`, `fd12ee6`, `2151b61`, `0315fb2`, `9690138`.

| Tipe | File (path relatif `benchmarks/sprint0/`) | Commit |
|---|---|---|
| `phone_62` / `+62` / `62…` (nomor HP Indonesia, ~14 digit) | `eval_test_50.json`, `eval_test_clean_50.json` | `799a413`–`9690138` (7 commit) |
| `phone_62` | `eval_dev_100.json`, `eval_test_50.json` | `ecb7cf9` |
| Discord invite (`discord.gg/…`) | `eval_dev_100.json`, `eval_dev_clean_100.json` | `799a413`–`fd12ee6` (token+invite masih ada di clean); `2151b61`–`9690138` hanya `eval_dev_100.json` |
| Slack user ID (`<@U0…>`, `U0…`) | `eval_dev_100.json` (~10×), `eval_dev_clean_100.json`, `eval_test_50.json`, `eval_test_clean_50.json`, `eval_20_samples_review.md`, `raw/eval_tool_search_recall_report.json` | semua 8 commit (clean-file Slack ID hilang mulai `2151b61`) |

Catatan: `ecb7cf9` tidak memuat file `*_clean_*` (belum ada) sehingga hanya `eval_dev_100.json` + `eval_test_50.json` + `eval_20_samples_review.md` yang terdampak.

## 5. Temuan Tambahan — di luar klaim audit

**Commit `bf24219`** (`D3: rewrite dry-run runbook`, hanya ada di branch `agent/D3`, **bukan** leluhur HEAD `agent/D1`):

- File: `reports/rewrite_runbook.md`
- Mengandung **nilai asli yang dibocorkan ulang** sebagai contoh dokumentasi:
  - token `github_pat_…` (2 kemunculan; panjang token 34 & 21 char — kemungkinan terpotong, tetap prefix sensitif),
  - invite Discord asli (`discord.gg/` + kode ~9 char),
  - nomor HP `62…`/`6289…` (14 digit, multi-kemunculan),
  - Slack user ID `U0…` (11 char, multi-kemunculan).
- Tidak ada commit lain yang memuat `reports/rewrite_runbook.md`; `reports/rotation_runbook.md` (commit `f50611d`) bersih dari nilai asli.
- **Rekomendasi**: file runbook ini tidak boleh ikut rewrite/merge apa pun yang membawanya ke branch publik tanpa redaksi.

## 6. Hasil Negatif (pola lain — tidak ada nilai asli)

| Pola | Hasil |
|---|---|
| `ghp_/gho_/ghu_/ghs_/ghr_` + `sk-` + `sbp_` + `xox[baprs]-` + `AKIA/ASIA` + JWT `eyJ…` | Hanya `tests/security.test.ts` (fixture string literal sintetis, mis. `ghp_`+`A×36`) dan `benchmarks/sprint0/test_redaction.py` (fixture **dibangun dinamis** via konkatenasi string agar tidak terdeteksi scanner statis — by design). `node_modules/` (ter-track!) hanya README badge Discord & contoh JWT docs `zod` — benign. |
| `slack` (kata) | Puluhan file — kata "slack" pada query eval & nama tool; bukan ID. |
| `[UW][A-Z0-9]{9,12}` longgar | False positive massal: `UNSP…`/`UNCL…`/`UF6P…`/`UVWX…` (potongan identifier/keyword), bukan Slack ID. |
| `package-lock.json`, `docs/TECH_STACK_FINAL.md`, `benchmarks/sprint0/raw/raw_request_payload.json`, `src/`, `dist/`, `hermes_search_fix/`, `hooks/` | 0 nilai asli untuk semua pola strict. |

## 7. Verifikasi Working Tree (HEAD `c8563b2`, branch `agent/D1`)

Scan `git grep` seluruh file tracked (termasuk `node_modules` yang ikut ter-track) dengan pola strict:

- **0 nilai asli** `github_pat_`, `gh*_`, `sk-`, `sbp_`, `xox`, `AKIA`, JWT, `phone_62`/`62…`/`+62`, Discord invite, Slack user ID.
- Yang tersisa hanya: (a) referensi **nama pola** di `benchmarks/sprint0/{redactor.py,test_redaction.py,day6_step1_security_scan_and_redact.py,SPRINT0_STATE.md,raw/day6_step1_security_report.json}`; (b) fixture sintetis `tests/security.test.ts`; (c) badge/README `node_modules` (benign third-party).
- `eval_test_clean_50.json` (file yang **tidak disentuh**) tetap match kata `slack` pada teks query — bukan ID/secret.

## 8. Rekomendasi

1. **Revoke/rotate** GitHub PAT yang bocor (sudah di-flag runbook D3 §rotasi) — wajib sebelum apa pun.
2. Jika rewrite history dijalankan, commit yang harus dibersihkan: 7 commit §3 + 8 commit §4 (irisan = 7 commit dataset + `ecb7cf9`), plus `bf24219` bila branch `agent/D3` ikut dipublikasikan.
3. Pertahankan `tests/security.test.ts` & `test_redaction.py` apa adanya (fixture aman, bahkan dirancang anti-deteksi).
4. Working tree sudah bersih — tidak perlu tindakan redaksi lebih lanjut.

---
*Metode scan detail & file mentah: tidak ada nilai dicetak; semua verifikasi via `git grep -l`/`git show` dengan masking.*
