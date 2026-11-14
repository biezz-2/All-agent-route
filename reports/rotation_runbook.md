# Runbook: Rotasi `github_pat_` yang Bocor di Git History (7 commit)

> **Konteks:** Token GitHub Personal Access Token (`github_pat_...`) terdeteksi bocor di git history pada **7 commit**. Token TIDAK BOLEH ditulis di dokumen/PR/issue manapun — runbook ini sengaja tidak menyertakan nilai token.
>
> **Prinsip:** Treat token sebagai sudah dikompromikan. Revoke DULU, audit, baru buat token baru. History rewrite adalah langkah TERAKHIR dan opsional.

---

## Langkah 1 — Segera Revoke Token Lama (SEGERA, prioritas tertinggi)

1. Login ke GitHub → klik avatar → **Settings**.
2. Sidebar kiri → **Developer settings** → **Personal access tokens** → **Fine-grained tokens** (atau **Tokens (classic)** bila applicable).
3. Temukan token yang bocor (identifikasi via prefix/suffix, nama, atau scope — JANGAN copy nilainya).
4. Klik token → **Delete** / **Revoke** → konfirmasi.
5. Verifikasi token benar-benar mati: `curl -H "Authorization: token github_pat_xxx" https://api.github.com/user` harus return `401 Bad credentials` (gunakan token lama untuk test, bukan dicatat di manapun).

> Catat: revocation bersifat instan. Semua integrasi yang masih memakai token lama akan mulai gagal.

## Langkah 2 — Audit Penggunaan Token Lama

Tujuan: ketahui siapa/apa yang memakai token dan apakah ada aktivitas mencurigakan sebelum revoke.

1. **GitHub Audit Log** (org/repo → Settings → Audit log, atau `/settings/security-log`):
   - Filter `action:personal_access_token.*`, `action:git.clone`, `action:git.push`.
   - Cari clone/push/Abrupt API call di luar jam kerja atau dari IP/geo asing.
   - Untuk fine-grained PAT, cek apakah ada akses lintas-repo di luar yang dimaksud.
2. **GitHub Actions runs**:
   - Repo → **Actions** → cek runs yang memakai secret `GH_TOKEN`/token ini di 7 commit terkait dan setelahnya.
   - Periksa log run untuk command `gh`, `git push`, `curl api.github.com` yang mungkin meng-exfiltrasi token.
3. **Dependabot / scheduled workflows**: cek apakah token dipakai di cron job.
4. **Notifikasi**: aktifkan GitHub security alerts + dependabot alerts di repo.
5. **Cek eksfiltrasi**: cari di commit history pola `echo $TOKEN`, `curl -d`, webhook/discord/pastebin calls. Scan dengan tool seperti `gitleaks`/`trufflehog` terhadap range 7 commit.

Output audit: catat tanggal revoke, caller yang ditemukan, indikasi abuse (ya/tidak).

## Langkah 3 — Buat Token Baru (Minimal Scope)

1. Settings → Developer settings → **Fine-grained personal access tokens** → **Generate new token**.
2. **Repository access:** pilih HANYA repo yang dibutuhkan (bukan "All repositories").
3. **Permissions:** minimal — misal `Contents: Read` (atau `Read and write` hanya bila perlu push). Jangan beri admin/write scope yang tidak perlu.
4. **Expiration:** pendek — maks **30 hari** (idealnya 7–14 hari), aktifkan reminder GitHub.
5. **Resource owner:** pastikan owner org/user yang benar.
6. Generate → salin token SEKALI ke password manager / secret store — **JANGAN** commit, paste ke chat, atau tulis di file.

> Alternatif lebih baik: bila caller adalah CI, ganti PAT dengan **GitHub App** atau `GITHUB_TOKEN` bawaan workflow (otomatis scoped ke repo + expire per-run).

## Langkah 4 — Update Semua Tempat yang Memakai Token

### 4a. Cari di repo

```bash
# JANGAN grep nilai token asli di log yang publik; pakai prefix
rg -n "github_pat_" --hidden -g '!node_modules' .
rg -n "GH_TOKEN|GITHUB_TOKEN|GITHUB_PAT|PAT" -g '!node_modules' .
```

Juga cek history agar tahu 7 commit mana saja yang mengandungnya:

```bash
git log -p --all -S "github_pat_" --oneline
```

Update setiap match ke referensi secret/env var baru — jangan hardcode token baru di kode.

### 4b. Catat lokasi non-repo

Checklist tempat yang HARUS dicek manual (tidak terlihat dari grep repo):

- [ ] **GitHub repo secrets**: Settings → Secrets and variables → Actions/Dependabot/Codespaces → update `GH_TOKEN` dsb.
- [ ] **GitHub org secrets** (bila token org-wide).
- [ ] **CI/CD eksternal**: Jenkins, GitLab CI mirror, CircleCI, Travis, Vercel/Netlify env vars.
- [ ] **Environment variables lokal**: `~/.bashrc`, `~/.profile`, `~/.zshrc`, `direnv` `.envrc`, `~/.config/gh/hosts.yml` (`gh auth login` token).
- [ ] **Secrets manager**: Vault, AWS/GCP/Azure Secrets Manager, Doppler, 1Password Connect.
- [ ] **Docker/K8s**: image env, secrets, configmaps, `docker-compose.yml`.
- [ ] **IDE/Tooling**: VS Code settings, Continue/Cline config, script automation.
- [ ] **Dokumentasi internal**: wiki/runbook lama yang mungkin menuliskan token.

## Langkah 5 — Verifikasi Tidak Ada Caller Tersisa

1. `rg "github_pat_"` di seluruh worktree → **0 hasil** (kecuali dokumen runbook ini yang menyebut prefix saja — pertimbangkan apakah prefix pun perlu dihindari; prefix `github_pat_` tanpa nilai aman).
2. `git grep "github_pat_" $(git rev-list --all)` → hanya 7 commit historis (akan ditangani di langkah 6).
3. Deploy/config baru → jalankan **satu run CI penuh** dan verifikasi job yang pakai token **hijau** (auth OK).
4. Monitor **48 jam**: audit log GitHub untuk `401`/failed auth pada workflow; pastikan tidak ada cron job yang gagal.
5. Verifikasi token baru berfungsi: `gh auth status` / `curl /user` dengan token baru → `200`.
6. Setelah yakin stabil, pertimbangkan mencabut akses manual lain yang tidak terpakai.

## Langkah 6 — History Rewrite (OPSIONAL, LANGKAH TERAKHIR)

> ⚠️ Hanya lakukan SETELAH langkah 1–5 selesai dan diverifikasi. Revoke sudah menetralkan risiko; rewrite history bersifat kosmetik/higiene dan berisiko mengganggu clone/rebase.

- Lihat runbook terpisah: **D3 — history rewrite runbook** (`reports/` sibling doc) untuk prosedur `git filter-repo`/`BFG`, koordinasi force-push, dan notifikasi kontributor.
- Ringkas: rewrite hanya menghapus string token dari 7 commit; karena token sudah revoked, rewrite TIDAK wajib untuk keamanan — lakukan bila kebijakan repo menuntut history bersih.
- Ingatkan: siapapun yang punya clone lama masih memegang history berisi token — tapi token sudah mati, jadi aman.

---

## Checklist Verifikasi Akhir

- [ ] Token lama di-revoke dan terverifikasi return `401`.
- [ ] Audit log + Actions runs ditinjau; tidak ada indikasi abuse (atau abuse sudah ditangani).
- [ ] Token baru dibuat: fine-grained, repo-scoped, expiry ≤30 hari, permission minimal.
- [ ] Semua referensi di repo diupdate (grep bersih di working tree).
- [ ] Semua lokasi non-repo (secrets CI, env, secrets manager, `.envrc`, `gh` config) sudah dicek/diupdate.
- [ ] CI run penuh hijau dengan token baru.
- [ ] Monitoring 48 jam: tidak ada auth failure tak terduga.
- [ ] Nilai token TIDAK pernah ditulis di file, commit, issue, atau chat.
- [ ] (Opsional) History rewrite dikoordinasikan via runbook D3 setelah verifikasi.
