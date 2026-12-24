# Figma official via OAuth upstream — contoh langkah 6

Status: contoh konfigurasi/dokumentasi saja. `servers.yaml` produksi
**belum diubah**, belum deploy, Figma live **belum diuji** (butuh
kredensial/akun Figma Maringai + jendela restart langkah 8).
URL `https://mcp.figma.com/mcp` wajib diverifikasi ulang saat deploy
(discovery RFC 9728 akan membuktikan issuer/endpoint/scope sebenarnya;
jangan percaya dokumen ini untuk scope persis).

## Alur saat langkah 8 disetujui

1. Tambahkan entri `figma-official` dari `servers.example.yaml` di
   samping entri `figma` Composio existing (jangan hapus/timpa).
2. Deploy binary baru dalam jendela restart yang disepakati
   (build release wajib `--features https-upstream`), perketat mode
   `omnigate.db` 0600 seperti dicatat DESIGN.md §1.
3. Admin memulai connect (token admin, atau sesi dashboard + header
   `x-omnigate-dashboard: 1`):
   `POST /admin/servers/figma-official/oauth/connect`
   -> buka `authorize_url` di browser, login/consent Figma.
4. Callback `GET /oauth/upstream/callback` menukar code (PKCE S256,
   state hash sekali pakai), token tersimpan terenkripsi AES-256-GCM,
   connector reconnect otomatis.
5. Cek `GET /admin/servers/figma-official/oauth/status`, lalu bandingkan
   tool `figma-official` vs `figma` Composio sebelum memutuskan migrasi.
6. Putus: `POST /admin/servers/figma-official/oauth/disconnect`
   (revoke best-effort; `{"delete_client": true}` untuk hapus registrasi DCR).

Kunci enkripsi dibuat eksplisit saat connect pertama di
`~/.omnigate/upstream-oauth.key` (0600) bila env
`OMNIGATE_UPSTREAM_OAUTH_KEY`/`_FILE` tidak diset. Backup kunci bersama
DB: DB tanpa kunci = token tidak bisa dipulihkan (fail-closed, disengaja).
