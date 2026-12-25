# Menyambungkan device ke OmniGate

Panduan ini untuk PC Windows, laptop Windows, dan server Linux.
Ada dua peran. Jangan dicampur.

- Client MCP memakai tool lewat OmniGate.
- Host upstream menyediakan tool untuk OmniGate.

Satu device boleh menjalankan keduanya. Token dan izinnya tetap dipisah.

## Cara tercepat

1. Buka dashboard OmniGate, menu Connect Device.
2. Atau jalankan CLI interaktif dari repo ini:

```bash
python3 scripts/connect-device.py
```

CLI menanyakan peran, sistem operasi, dan client. Hasilnya berupa file
konfigurasi siap salin di folder yang Anda pilih. CLI tidak meminta token
dan tidak menulis token ke file.

Template mentah ada di `templates/device/`.

## Prasyarat

- Tailscale terpasang dan login akun yang sama untuk host upstream.
- Jam sistem sinkron.
- Token dibuat khusus untuk satu device dan satu client di dashboard,
  menu Clients and Tokens. Scope seminimal mungkin.
- Jangan memakai token ADMIN milik client lain.
- Simpan token di secret storage sistem operasi atau environment user.
  Jangan simpan di repo, chat, atau command line.

## Client MCP

Endpoint OmniGate:

```text
https://aimcp.biezz.my.id/mcp
```

### Claude Code, PC, laptop, dan server

```bash
claude mcp add --transport http omnigate https://aimcp.biezz.my.id/mcp
claude mcp get omnigate
```

Buka Claude Code, ketik `/mcp`, pilih omnigate, selesaikan login OAuth.
Verifikasi dengan satu panggilan tool baca sampai benar benar tereksekusi.
Status terhubung saja belum membuktikan tool bisa berjalan.

### VS Code

Salin `templates/device/vscode-mcp.json` ke konfigurasi MCP user.
Entri wajib berada di dalam objek `servers`. Entri di level atas tidak
dimuat VS Code. Klik Start pada omnigate, lalu login.

### Android Studio

Settings, Tools, AI Assistant, Model Context Protocol. Tambahkan server
HTTP dengan URL endpoint di atas. Selesaikan OAuth saat connect pertama.
Template: `templates/device/android-studio-mcp.json`.

### Claude Desktop dan client HTTP lain

Pakai template `templates/device/generic-http-mcp.json`. Transport
Streamable HTTP, OAuth dynamic client registration bila client mendukung.

## Host upstream

Host menyediakan service MCP sendiri, lalu OmniGate memanggilnya.

1. Jalankan service lokal. Bind ke 127.0.0.1 atau IP Tailscale saja.
   Jangan bind 0.0.0.0 tanpa autentikasi.
2. Autostart. Windows memakai Scheduled Task saat logon, contoh di
   `templates/device/windows-scheduled-task.ps1`. Linux memakai systemd
   atau PM2, contoh di `templates/device/linux-systemd.service`.
3. Token host dibaca dari file gitignored di samping program atau dari
   environment. Pola ini mencegah token terlihat di daftar proses.
4. Di dashboard OmniGate, menu Upstream Servers, klik Add Server.
   Isi URL Tailscale service dan header autentikasi bila perlu.
   Template entri: `templates/device/upstream-server.yaml`.
5. Tetapkan tier dengan sadar. Baca tier 0. Tulis tier 1.
   Destruktif atau eksternal tier 2 dengan approval manusia.
6. Klik Sync sampai status ACTIVE. Uji satu tool tier 0 end to end.

### Catatan laptop

Pastikan laptop tidak tidur saat tool dibutuhkan dan Tailscale online.
Periksa `tailscale status` sebelum menyalahkan gateway. SSH cukup lewat
Tailscale dengan keypair khusus device itu.

### Catatan server Linux

File secret chmod 600 di luar repo. Backup sebelum restart. Restart
OmniGate hanya dalam jendela yang disetujui pemilik. Disable dan enable
server upstream aman tanpa restart gateway.

## Checklist verifikasi device baru

1. Tailscale ping dua arah untuk host upstream.
2. Client menampilkan daftar tool.
3. Satu tool tier 0 dipanggil dan hasilnya kembali.
4. Host berstatus ACTIVE dan Sync bersih.
5. Token device lain tidak ikut terpakai.
6. Catat nama device, peran, client, dan tanggal. Jangan catat token.

## Keamanan

- Satu token untuk satu device dan satu client. Token bocor cukup
  dicabut sendiri di dashboard.
- Rotasi token bila pernah lewat chat, screenshot, atau command line.
- Jangan expose upstream ke internet publik tanpa Cloudflare Access
  atau Tailscale.
- OAuth upstream untuk provider seperti Figma mengikuti kebijakan
  provider. Figma hanya menerima client terdaftar di Figma MCP Catalog,
  jadi Connect OmniGate ditolak HTTP 403 selama belum terdaftar.
