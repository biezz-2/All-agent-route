# RUNBOOK — Rewrite Riwayat Git untuk Redaksi Secrets/PII (Dry-Run D3)

**Status:** DRY-RUN SELESAI di mirror clone. **Repo asli TIDAK disentuh.**
**Tanggal:** run 50-agent, subagent D3.
**Sumber kebenaran cakupan:** `benchmarks/sprint0/raw/day6_step1_security_report.json`
(menetapkan kategori temuan: `github_pat`, `discord_invite`, `slack_user_id`,
`phone_62`, plus fixture dummy `ghp_`/`sk-`/`sbp_` di `tests/security.test.ts`).

---

## 1. Ringkasan Eksekutif

- Mirror clone dibuat di `/tmp/omnigate-mirror.git` dari
  `/home/biezz/Documents/Project/coding/All-Agent-Route`.
- `git-filter-repo` **tidak terinstall** → diinstall via
  `pip install --break-system-packages git-filter-repo` → versi **2.47.0**
  (wheel `git_filter_repo-2.47.0`, commit `a40bce548d2c`).
- Dry-run `--replace-text` dengan `/tmp/replacements.txt` **berhasil**:
  18 commit diproses, **18/18 commit mendapat hash baru**, 52 ref dipetakan
  ulang (commit-map: `/tmp/omnigate-mirror.git/filter-repo/commit-map`,
  ref-map: `filter-repo/ref-map`).
- Verifikasi pasca-rewrite: **nol residu** — scan seluruh `git rev-list --all`
  untuk `github_pat_*`, `discord.gg/*`, `REMOVED_SLACK_USER_ID`, `REMOVED_PHONE_ID`
  menghasilkan 0 match.
- **Collateral damage terdeteksi** (lihat §5) — aturan privat-key & discord
  invite mengenai file `node_modules` vendored, termasuk string literal di
  `node_modules/jose/dist/webapi/key/import.js` yang **mematahkan cek
  `REMOVED_PRIVATE_KEY_BEGIN`** pada kode library.
- **Rewrite TIDAK menghapus rahasia dari GitHub** — token PAT tetap harus
  di-rotate/revoke. Rewrite hanya membersihkan histori lokal/remote ke depan.

---

## 2. Lingkungan & Artefak Dry-Run

| Item | Nilai |
|---|---|
| Mirror | `/tmp/omnigate-mirror.git` (bare, `git clone --mirror`) |
| Repo sumber (TIDAK diubah) | `/home/biezz/Documents/Project/coding/All-Agent-Route` |
| Tool | `git filter-repo` 2.47.0 (`pip install --break-system-packages git-filter-repo`) |
| File aturan | `/tmp/replacements.txt` |
| Commit-map | `/tmp/omnigate-mirror.git/filter-repo/commit-map` (18 baris data, semua old≠new) |
| Ref-map | `/tmp/omnigate-mirror.git/filter-repo/ref-map` (53 baris incl. header → 52 ref) |
| First-changed | `filter-repo/first-changed-commits`, `changed-refs`, `suboptimal-issues` |
| Jumlah commit unik | 18 (`git rev-list --all --count`), 52 refs (`refs/heads/*` termasuk `master` + 51 branch `agent/*` — branch cabang agent ikut ter-clone karena mirror mengambil semua ref) |

Catatan: mirror berisi **semua** branch `agent/A1..F3` + `master` karena
`--mirror` menyalin seluruh namespace ref. Semua branch tersebut menunjuk ke
commit yang sama/beririsan, sehingga commit-map hanya memuat 18 commit unik.

---

## 3. File Aturan `/tmp/replacements.txt`

Format `git filter-repo --replace-text`: baris `regex:<pola>==>PENGGANTI`.
Semua pengganti memakai prefiks `REMOVED_*` agar mudah diaudit.

```text
regex:github_pat_[A-Za-z0-9_]{20,}==>REMOVED_GITHUB_PAT
regex:gh[pousr]_[A-Za-z0-9]{20,}==>REMOVED_GITHUB_TOKEN
regex:sk-[A-Za-z0-9]{20,}==>REMOVED_API_KEY
regex:xox[baprs]-[A-Za-z0-9-]{10,}==>REMOVED_SLACK_TOKEN
regex:<@U[A-Z0-9]{8,}>==>REMOVED_SLACK_MENTION
regex:(?<![A-Za-z0-9])U0[A-Z0-9]{9}(?![A-Za-z0-9])==>REMOVED_SLACK_USER_ID
regex:(?:discord(?:app)?\.com/invite|discord\.gg)/[A-Za-z0-9-]{4,}==>REMOVED_DISCORD_INVITE
regex:(?<![0-9])(?:\+62|62|08)[0-9]{8,12}(?![0-9])==>REMOVED_PHONE_ID
regex:(?<![A-Z0-9])(?:AKIA|ASIA)[0-9A-Z]{16}(?![A-Z0-9])==>REMOVED_AWS_ACCESS_KEY
regex:-----BEGIN [A-Z ]*PRIVATE KEY-----==>REMOVED_PRIVATE_KEY_BEGIN
regex:-----END [A-Z ]*PRIVATE KEY-----==>REMOVED_PRIVATE_KEY_END
```

### Nilai konkret yang ditemukan & teredaksi (pra-rewrite)

| Pola | Lokasi | Contoh |
|---|---|---|
| `github_pat_…` (fine-grained PAT, ~82 char) | `benchmarks/sprint0/eval_dev_100.json:203`, `eval_dev_clean_100.json:203` pada 7 commit (`799a413`, `1741a33`, `c1a67d8`, `fd12ee6`, `2151b61`, `0315fb2`, `9690138`) | `REMOVED_GITHUB_PAT…XnN7a` |
| `discord.gg/<invite>` | `eval_dev_100.json`, `eval_dev_clean_100.json` | `REMOVED_DISCORD_INVITE` |
| Slack user ID | `eval_dev_100.json` (10× `REMOVED_SLACK_MENTION`), `eval_test_50.json`, `eval_test_clean_50.json`, `raw/eval_tool_search_recall_report.json`, `eval_20_samples_review.md` | `REMOVED_SLACK_USER_ID` |
| Phone `+62/62…` | `eval_test_50.json`, `eval_test_clean_50.json` | `REMOVED_PHONE_ID` |
| Fixture dummy | `tests/security.test.ts:75,76,80` | `sk-9834…`, `ghp_ABCD…`, `sbp_1234…` (sintetis, ikut teredaksi — tidak berbahaya) |

---

## 4. Hasil Dry-Run

Perintah yang dijalankan:

```bash
git clone --mirror /home/biezz/Documents/Project/coding/All-Agent-Route /tmp/omnigate-mirror.git
cd /tmp/omnigate-mirror.git
git filter-repo --replace-text /tmp/replacements.txt --force
# selesai dalam ~138 detik; repack otomatis; remote 'origin' dihapus (normal)
```

Hasil:

- **18/18 commit berubah hash** — commit-map memuat 18 baris, seluruhnya
  old ≠ new. Semua commit berubah karena blob `node_modules` (vendored,
  hadir sejak root `chore: scaffold pre-sprint0`) ikut terkena aturan
  PRIVATE KEY / Discord, sehingga perubahan merambat ke seluruh histori.
- **52 ref** dipetakan ulang (`ref-map`); HEAD kini `5855e7f` (dulu `c8563b2`).
- **Verifikasi residu = 0**: scan `git rev-list --all` + `git grep` untuk
  `github_pat_[A-Za-z0-9_]{20,}`, `discord\.gg/`, `discord(app)?.com/invite/`,
  `REMOVED_SLACK_USER_ID`, `REMOVED_PHONE_ID` → tidak ada match.
- File dataset kini berisi `REMOVED_GITHUB_PAT`, `REMOVED_DISCORD_INVITE`,
  `REMOVED_SLACK_MENTION` (10×), dll. — JSON tetap valid secara struktur
  (hanya nilai string yang diganti).

Commit-map (ringkas, old → new):

```text
0315fb2… → df182f0…   1741a33… → 4e63c73…   2151b61… → 5492eda…
6274a02… → 691557f…   6407ad7… → 7025253…   6d1b2f7… → 8fb48b4…
71f31ce… → b6c2b5f…   799a413… → eb3a055…   9690138… → 1cbb8e4…
99e98f0… → d43771f… (root "chore: scaffold pre-sprint0")
a1e6cb5… → ce475c1…   a4b6a39… → 909f171…   b4bee55… → 9e8b9b4…
c1a67d8… → aabdbad…   c8563b2… → 5855e7f… (HEAD lama)
e21d4b7… → 4356ba5…   ecb7cf9… → 57a6c70…   fd12ee6… → e7fafbf…
```

---

## 5. Temuan Penting — Collateral Damage & Kelemahan Aturan

Dry-run ini **sengaja** memakai aturan luas; hasilnya menunjukkan area yang
harus diketatkan sebelum rewrite sungguhan:

1. **`node_modules/jose/dist/webapi/key/import.js` RUSAK.** Kode library
   `pkcs8.indexOf("REMOVED_PRIVATE_KEY_BEGIN") !== 0` berubah menjadi
   `indexOf("REMOVED_PRIVATE_KEY_BEGIN")` → cek format PKCS8 tidak pernah
   cocok. Bila repo tidak mengabaikan `node_modules`, ini bug fungsional.
   **Rekomendasi:** tambahkan `--path node_modules` ke `--invert-paths`,
   atau commit `node_modules` dihapus dari histori dulu
   (`git filter-repo --path node_modules --invert-paths`).
2. **`node_modules/dotenv/README*.md`** — contoh `PRIVATE_KEY="-----BEGIN…"`
   terpotong; contoh `fastify/README.md` badge Discord `discord.gg/…` ikut
   teredaksi (kosmetik).
3. **Aturan PRIVATE KEY tidak menangkap body.** Hanya marker BEGIN/END yang
   diganti; base64 di antaranya (`Kh9NV…`) **tetap tersisa**. Untuk rahasia
   sungguhan, gunakan callback `--replace-text` kustom atau pola yang juga
   mencakup blok multi-baris (mis. `(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----` → satu token).
4. **`tests/security.test.ts`** — 3 fixture *sintetis* ikut teredaksi
   (`REMOVED_API_KEY`, `REMOVED_GITHUB_TOKEN`, dst.). Tidak berbahaya, tapi
   mengubah ekspektasi test redactor bila test memverifikasi literal lama.
   Opsi: kecualikan via `--path tests/security.test.ts` + `--invert-paths`
   bila fixture sengaja dipertahankan.
5. **Pola `U0[A-Z0-9]{9}`** cukup spesifik (diawali `U0`, 11 char total) —
   aman; `(?<!…)` lookbehind didukung Python `re` yang dipakai filter-repo.
6. **`sk-[A-Za-z0-9]{20,}`** berisiko false-positive pada string acak lain
   yang diawali `sk-`; pada repo ini hanya mengenai fixture — verifikasi
   diff sebelum produksi.
7. **`eval_test_clean_50.json`**: blob historisnya **ikut ter-rewrite**
   (history rewrite tidak bisa membedakan "file yang sedang dikerjakan").
   Bila constraint "jangan sentuh" dimaksudkan juga untuk histori, tambahkan
   `--path benchmarks/sprint0/eval_test_clean_50.json --invert-paths`.

---

## 6. Langkah Replikasi ke Repo Asli (NANTI — hanya jika manusia setuju)

> **JANGAN dijalankan tanpa approval eksplisit.** Rewrite mengubah SELURUH
> hash commit di semua branch — memutus worktree, PR, referensi CI, dan
> clone lokal 50 agent yang sedang berjalan.

### 6.1 Prasyarat & keamanan

```bash
# 0) WAJIB: rotasi token github_pat_11BTKMXZI0… di GitHub SEBELUM rewrite.
#    Rewrite TIDAK mencabut token yang sudah bocor — GitHub tetap menyimpan
#    objek lama di cache/fork sampai GC.

# 1) Backup penuh repo asli + semua worktree
cd /home/biezz/Documents/Project/coding/All-Agent-Route
git bundle create /tmp/All-Agent-Route-backup-$(date +%Y%m%d).bundle --all
# atau minimal: cp -a .git /tmp/All-Agent-Route-git-backup

# 2) Pastikan semua agent run selesai & worktree bersih
#    (rewrite saat worktree/branch agent aktif = konflik besar)
```

### 6.2 Prosedur rewrite (disarankan: via mirror baru, bukan in-place)

```bash
# 3) Buat mirror BARU dari repo asli (jangan reuse /tmp/omnigate-mirror.git
#    lama karena sudah berisi filter-repo/already_ran)
rm -rf /tmp/omnigate-rewrite.git
git clone --mirror /home/biezz/Documents/Project/coding/All-Agent-Route /tmp/omnigate-rewrite.git

# 4) Perketat aturan (lihat §5) — versi produksi disarankan:
#    a. Tambah flag: --path node_modules --invert-paths
#       (atau hapus node_modules dari histori lebih dulu)
#    b. Ganti 2 aturan PRIVATE KEY dengan satu pola blok:
#       regex:(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----==>REMOVED_PRIVATE_KEY_BLOCK
#    c. Pertimbangkan --path benchmarks/sprint0/eval_test_clean_50.json --invert-paths
#       bila file itu tidak boleh berubah sama sekali.

# 5) Jalankan rewrite
cd /tmp/omnigate-rewrite.git
git filter-repo --replace-text /tmp/replacements.txt --force \
    --path node_modules --invert-paths
#    (opsional) --path benchmarks/sprint0/eval_test_clean_50.json --invert-paths

# 6) Verifikasi mirror hasil rewrite
git rev-list --all | while read c; do
  git grep -l -E 'github_pat_[A-Za-z0-9_]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|discord\.gg/|discord(app)?\.com/invite/|<@U[A-Z0-9]{8,}>|REMOVED_SLACK_USER_ID|REMOVED_PHONE_ID' $c
done   # harus kosong
cat filter-repo/commit-map | wc -l     # dokumentasikan pemetaan hash
cat filter-repo/ref-map | wc -l

# 7) Pulihkan mirror ke repo asli — DUA OPSI:
#
#    Opsi A (paling aman, tapi rewrite permanen & semua clone lama yatim):
#      cd /home/biezz/Documents/Project/coding/All-Agent-Route
#      git fetch /tmp/omnigate-rewrite.git 'refs/heads/*:refs/heads/*' --force
#      # lalu untuk tiap branch: git update-ref / reset --hard ke hash baru
#      # PENTING: branch agent/* juga harus dipetakan via ref-map, atau dihapus.
#
#    Opsi B (ganti .git sepenuhnya):
#      mv .git .git.old && git clone /tmp/omnigate-rewrite.git . --no-checkout
#      # Konfigurasi remote & worktree harus direkonstruksi manual — RISIKO TINGGI.
#
#    Opsi C (bila ada remote GitHub): push --mirror ke remote BARU,
#      lalu ganti URL remote. Remote lama tetap memuat rahasia → harus
#      dihapus/dibuat ulang di sisi GitHub.
```

### 6.3 Penanganan branch `agent/*`

Mirror berisi 51 branch `agent/*` + `master`. Setelah rewrite, **semua**
branch mendapat hash baru. Worktree di `All-Agent-Route-wt/*` yang masih
checkout branch lama akan menunjuk objek yatim. Rencana:

- Setelah run 50-agent selesai, **hapus semua worktree & branch agent**
  (`git worktree remove`, `git branch -D agent/*`), baru terapkan rewrite,
  lalu (opsional) agent berikutnya clone ulang dari histori bersih.
- Atau map tiap branch lama→baru memakai `filter-repo/ref-map` lalu
  `git update-ref` — hanya layak bila tidak ada dua branch yang konflik.

### 6.4 Verifikasi pasca-rewrite (repo asli)

```bash
# a. Tidak ada token/PII di SELURUH histori
git rev-list --all | xargs -I{} git grep -l -E 'github_pat_|gh[pousr]_|discord\.gg/|REMOVED_PHONE_ID' {}
# b. Working tree build & test masih hijau
git status && npm ci && npm test   # atau perintah test repo
# c. Bandingkan commit-map dengan backup untuk audit
diff <(git rev-list --all | sort) <(cut -d' ' -f1 /tmp/.../commit-map | sort)
# d. Remote: pastikan tidak ada yang masih menyajikan histori lama
#    (GitHub: repo settings → atau buat repo baru & update remote URL)
```

---

## 7. Risiko

| Risiko | Dampak | Mitigasi |
|---|---|---|
| Token PAT sudah bocor di GitHub | **Tetap bisa dipakai siapa pun** sampai di-revoke | Rotasi/revoke SEGERA, sebelum & terlepas dari rewrite |
| Semua hash commit berubah | Worktree/branch agent, PR, CI cache, referensi lintas-repo putus | Terapkan hanya setelah semua run agent selesai; semua clone re-clone |
| Mirror `--mirror` menangkap branch agent | Rewrite ikut mengubah 51 branch agent | Hapus branch agent dulu atau map via ref-map |
| `node_modules` vendored | String literal di library bisa rusak (jose) | `--invert-paths node_modules` atau hapus dari histori |
| Objek lama masih ada di `.git` clone lain / GitHub cache | Rahasia masih bisa di-retrieve via SHA langsung | GC agresif + repo GitHub baru/force-push + rotasi token |
| Filter-repo tidak tersedia di mesin lain | Runbook tidak bisa direplikasi | Instruksi manual di §8 |
| `eval_test_clean_50.json` blob historis berubah | Melanggar constraint bila dimaksud literal | `--invert-paths` per-path (§5.7) |

---

## 8. Alternatif & Langkah Manual

### 8.1 Jika `git-filter-repo` tidak ada (offline)

```bash
# Opsi 1: unduh single-file script (butuh network sekali):
#   curl -L https://github.com/newren/git-filter-repo/releases/download/v2.47.0/git-filter-repo -o ~/.local/bin/git-filter-repo && chmod +x ~/.local/bin/git-filter-repo
# Opsi 2: Debian/Ubuntu: apt install git-filter-repo (sering tidak ada di repo stabil)
# Opsi 3: BFG Repo Cleaner (butuh Java + unduh bfg.jar):
#   java -jar bfg.jar --replace-text replacements.txt --no-blob-protection repo.git
#   BFG pakai format berbeda: barian 'literal==>replacement' atau 'regex:...==>...'
#   dan TIDAK mengubah hash commit pesan — hanya tree/blob (commit hash tetap berubah).
```

### 8.2 Dry-run alternatif tanpa filter-repo (sanity check cepat)

```bash
# Inventaris match tanpa mengubah apa pun:
git -C /path/to/repo rev-list --all | while read c; do
  git grep -n -E '<regex>' $c
done | sort -u > /tmp/secrets-inventory.txt
# Cocokkan jumlah match dengan laporan security Day-6.
```

### 8.3 Rollback

```bash
# Jika rewrite sudah diterapkan dan terbukti salah:
cd /home/biezz/Documents/Project/coding/All-Agent-Route
rm -rf .git && mv .git.old .git   # dari backup §6.1 langkah 1/B
# atau: git fetch /tmp/All-Agent-Route-backup-*.bundle --all  (bila bundle dibuat)
```

---

## 9. Lampiran — Perintah yang Benar-benar Dijalankan (D3)

```bash
git clone --mirror /home/biezz/Documents/Project/coding/All-Agent-Route /tmp/omnigate-mirror.git
pip install --break-system-packages git-filter-repo   # → 2.47.0
cd /tmp/omnigate-mirror.git
git filter-repo --replace-text /tmp/replacements.txt --force
# artefak: filter-repo/{commit-map,ref-map,first-changed-commits,changed-refs,suboptimal-issues,already_ran}
```

**Tidak ada perubahan apa pun pada `/home/biezz/Documents/Project/coding/All-Agent-Route`
atau worktree manapun. Tidak ada push/network ke remote.**
