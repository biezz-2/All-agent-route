<div align="center">

# OmniGate

### Satu pintu untuk semua tool MCP Anda.

OmniGate adalah gateway Model Context Protocol yang menyatukan banyak server MCP di belakang satu endpoint yang aman, terukur, dan mudah diaudit. Agent cukup terhubung sekali. OmniGate yang mengurus pencarian tool, izin, persetujuan, dan pencatatan setiap panggilan.

[![Rust](https://img.shields.io/badge/Rust-edition_2024-orange)](#mulai-cepat)
[![MCP](https://img.shields.io/badge/MCP-Streamable_HTTP-blue)](#arsitektur)
[![OAuth](https://img.shields.io/badge/OAuth-2.0_PKCE-green)](#keamanan)

</div>

## Kenapa OmniGate

Semakin banyak tool yang dipakai agent, semakin sulit mengelolanya satu per satu. Setiap server punya alamat, token, dan aturan sendiri. OmniGate memusatkan semuanya, lalu memberi agent hanya enam meta tool yang ringkas.

Hasilnya sederhana. Konfigurasi client tetap kecil, tool baru bisa ditambah tanpa mengubah client, dan setiap tindakan tercatat dengan jelas.

## Fitur utama

| Kemampuan | Manfaat |
| --- | --- |
| Pencarian tool | Agent menemukan tool yang relevan dengan kata kunci, tanpa memuat seluruh katalog ke konteks. |
| Tier izin 0, 1, dan 2 | Baca, tulis, dan tindakan destruktif dipisahkan dengan tegas. |
| Persetujuan manusia | Tindakan berisiko menunggu persetujuan admin di dashboard. |
| OAuth 2.0 dan PKCE | Client masuk dengan alur standar. Token upstream terenkripsi AES 256 GCM. |
| Dashboard admin | Pantau server, sesi, tool, audit, dan koneksi OAuth dari satu tempat. |
| Proteksi skema | Perubahan skema upstream dikunci sampai ditinjau admin. |
| Output governor | Hasil besar dipotong rapi dan disimpan sebagai artefak yang bisa dibaca bertahap. |
| Audit log | Setiap panggilan tercatat, termasuk penolakan izin. Rahasia disamarkan. |
| Transport fleksibel | Streamable HTTP untuk jaringan, stdio untuk client lokal. |

## Arsitektur

```text
Client MCP                OmniGate                     Server upstream
Claude Code     ---->     search_tools          ---->  GitHub, Figma, Composio
VS Code         ---->     describe_tool         ---->  PC, laptop, server Anda
Android Studio  ---->     invoke_read           ---->  Tool lokal dan cloud
                          invoke_write
                          invoke_destructive
                          read_artifact
```

Alurnya selalu sama. Agent mencari tool, membaca skemanya, lalu memanggilnya lewat jalur tier yang sesuai. Tier 0 untuk baca. Tier 1 untuk tulis dengan otorisasi persis. Tier 2 untuk tindakan destruktif atau eksternal, dan wajib melewati persetujuan manusia.

## Mulai cepat

Prasyarat: Rust toolchain terbaru dan Git.

```bash
git clone https://github.com/biezz-2/All-agent-route.git
cd All-agent-route/rust/app
cargo build --release --features https-upstream
cargo test --features https-upstream
```

Jalankan binary hasil build sesuai konfigurasi deployment Anda, lalu periksa endpoint kesehatan:

```bash
curl http://127.0.0.1:8640/health
```

Konfigurasi upstream tinggal di `~/.omnigate/servers.yaml` dengan mode file 600. Contoh format ada di `docs/upstream-oauth/servers.example.yaml`. Jangan pernah memasukkan file konfigurasi asli, token, atau kunci ke dalam repo.

## Menyambungkan device

Setiap device punya dua peran yang mungkin. Bedakan keduanya sejak awal.

**Client MCP** memakai tool lewat OmniGate. **Host upstream** menyediakan tool untuk OmniGate. Satu device bisa menjalankan keduanya, tetapi token dan izinnya tetap dipisah.

### PC Windows

Claude Code:

```bash
claude mcp add --transport http omnigate https://aimcp.biezz.my.id/mcp
```

Buka Claude Code, ketik `/mcp`, pilih omnigate, lalu selesaikan login OAuth di browser. Verifikasi dengan `claude mcp get omnigate` dan satu panggilan tool baca.

VS Code: tambahkan entri ini di dalam objek `servers` pada `mcp.json` pengguna. Entri di luar `servers` tidak akan dimuat.

```json
{
  "servers": {
    "omnigate": {
      "type": "http",
      "url": "https://aimcp.biezz.my.id/mcp"
    }
  }
}
```

Android Studio: buka Settings, Tools, AI Assistant, Model Context Protocol. Tambahkan URL yang sama dan selesaikan OAuth saat koneksi pertama.

Untuk host upstream di PC, jalankan service hanya di localhost atau alamat Tailscale. Buat autostart dengan Scheduled Task saat logon. Simpan token di file terpisah yang tidak masuk Git, bukan di command line.

### Laptop Windows

Langkah client sama seperti PC. Untuk host upstream, pastikan laptop tidak tidur saat tool dibutuhkan dan Tailscale tetap online. Periksa `tailscale status` lebih dulu sebelum menyalahkan gateway. Akses SSH cukup lewat Tailscale dengan keypair khusus device itu.

### Server Linux

Untuk client, konfigurasi Claude Code sama seperti di PC. Uji satu tool baca sampai benar benar tereksekusi. Status terhubung saja belum membuktikan tool bisa berjalan.

Untuk host upstream, jalankan service dengan PM2 atau systemd. Ikat service ke localhost atau Tailscale. Simpan rahasia di file mode 600 di luar repo. Daftarkan upstream di dashboard, tetapkan tier dengan sadar, lalu uji sampai status ACTIVE dan satu tool berhasil end to end.

### Checklist device baru

1. Tailscale terhubung dua arah.
2. Token dibuat khusus untuk device dan client ini, dengan scope seminimal mungkin.
3. Daftar tool muncul di client.
4. Satu tool tier 0 berhasil dipanggil.
5. Bila menjadi host, status upstream ACTIVE dan sinkronisasi bersih.
6. Catat nama device, peran, client, dan tanggal. Jangan catat nilai tokennya.

## OAuth upstream

Server upstream yang memakai OAuth bisa dihubungkan langsung dari dashboard. Tombol Connect, Reconnect, dan Disconnect muncul pada baris server yang dikonfigurasi dengan `auth: oauth`. Klik Connect membuka tab baru ke halaman login penyedia. Token hasil login disimpan terenkripsi dan diperbarui otomatis saat kedaluwarsa.

Catatan penting untuk Figma. Figma hanya menerima client yang terdaftar di Figma MCP Catalog. Selama OmniGate belum terdaftar di katalog itu, registrasi client ditolak dengan HTTP 403 dan tombol Connect tidak akan menghasilkan halaman login. Ini kebijakan penyedia, bukan kerusakan gateway. Jalur yang sah adalah mendaftarkan OmniGate ke katalog Figma, atau memakai client terdaftar seperti Claude Code untuk mengedit canvas.

## Keamanan

- Satu token untuk satu device dan satu client. Token bocor cukup dicabut sendiri, device lain tidak terganggu.
- Jangan memakai ulang token admin untuk client biasa.
- Jangan mengirim token lewat chat, screenshot, atau command line.
- File konfigurasi, database, dan kunci enkripsi memakai mode 600 dan tinggal di luar repo.
- Dashboard hanya diakses lewat HTTPS dengan sesi login.
- Upstream jangan dibuka ke internet publik tanpa lapisan akses seperti Tailscale atau Cloudflare Access.
- Restart gateway hanya pada jendela yang disetujui pemiliknya, karena client aktif bergantung padanya.

## Struktur repo

```text
rust/app/                 Kode gateway Rust dan dashboard terembed
docs/                     Arsitektur, guardrail, dan catatan keputusan
docs/upstream-oauth/      Desain OAuth upstream dan contoh konfigurasi
scripts/                  Skrip deploy dan backup
```

Dokumen lama di repo ini sebagian berasal dari era Node. Kode yang berjalan sekarang adalah implementasi Rust di `rust/app`. Bila ada perbedaan, kode Rust dan dokumen OAuth upstream yang menjadi acuan.

## Lisensi

Belum ada berkas lisensi di repo ini. Sampai pemilik repo menambahkan lisensi, anggap kode ini tidak bebas dipakai ulang, disalin, atau didistribusikan di luar izin pemiliknya.

## Kontribusi

Laporkan masalah dengan langkah reproduksi yang jelas. Jangan sertakan token, file konfigurasi asli, atau data pribadi dalam issue dan pull request. Perubahan yang menyentuh izin, OAuth, atau tier persetujuan wajib disertai tes.
