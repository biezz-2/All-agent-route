# Desain OAuth Upstream OmniGate — Langkah 1–2

Status: langkah 1-7 terimplementasi di branch ini (mock AS, cargo test hijau); langkah 8 deploy menunggu jendela restart Maringai, Figma live belum diuji. Contoh Figma: FIGMA.md + servers.example.yaml (servers.yaml produksi tidak diubah). Branch `feat/upstream-oauth`
dari `main` `f002e3b` (ahead 8 dari `origin/main`, working tree bersih
saat branch dibuat, 2026-12-24). Rujukan:
`DOKUMEN-INFRASTRUKTUR-OAUTH-UPSTREAM.md` (2026-12-23) langkah 1–9.
Dokumen ini menutup langkah 1 (inventaris) dan merancang langkah 2
(migrasi DB + modul kripto + unit test). Langkah 3–9 di luar cakupan.
**Tanpa restart/deploy produksi.** Secret/token tidak masuk dokumen,
log, atau commit.

## 1. Inventaris kode yang ada [VERIFIED 2026-12-24]

Codebase biezz `~/Documents/Project/coding/All-Agent-Route`, Rust
`rust/app` (edition 2024, axum 0.8, rusqlite 0.32 bundled, reqwest 0.12
tanpa TLS default; HTTPS upstream butuh feature `https-upstream`).
Modul flat di `rust/app/src/`, didaftarkan manual di `main.rs`.

| Modul | Isi relevan | Pakai ulang untuk upstream OAuth |
|---|---|---|
| `oauth.rs` (1110 baris) | OmniGate sebagai **authorization server** untuk client-nya sendiri: metadata RFC 9728, DCR RFC 7591, consent+CSRF, PKCE S256 sisi verifier, `/token`, refresh rotation. `pkce_s256()` pub; `base64url_encode`, `hex_to_bytes`, `ct_eq`, `random_token` privat. | `pkce_s256` langsung; naikkan `base64url_encode`/`ct_eq` jadi `pub(crate)`. Jangan campur flow client ke file ini — arah kepercayaan berlawanan. |
| `auth.rs` (276) | Autentikasi request masuk (client token/OAuth token OmniGate), `Permission`, `require_permission`. | Gerbang admin untuk endpoint connect/callback/disconnect (langkah 4). |
| `security.rs` (495) | SHA-256 murni hand-rolled `sha256_hex` (teruji vektor "abc"), masking argumen sensitif, `sanitize_error_string`, tier tool. | Hash state pending; sanitasi error upstream. Bukan tempat kripto simetris baru. |
| `db.rs` (917) | SQLite WAL `~/.omnigate/omnigate.db`, `SCHEMA_VERSION = 10`, `BASE_DDL` idempoten (`CREATE TABLE IF NOT EXISTS`) dieksekusi tiap `init_database`, lalu `run_migrations` (`ensure_column` + bump `user_version`). Tabel OAuth yang ada (`oauth_clients/codes/tokens`) milik AS OmniGate, token disimpan sebagai hash. Expiry OAuth = epoch ms INTEGER. | Pola migrasi yang sama, versi 11 (§3). Tabel baru prefix `upstream_oauth_` agar tidak tertukar dengan tabel AS. |
| `config.rs` (971) | Parser/serializer YAML hand-rolled untuk `~/.omnigate/servers.yaml` (chmod 600 saat tulis, snapshot history). `ServerYamlEntry` sudah punya field `auth: Option<String>` — diparse, di-expand `${ENV}`, diserialisasi, diterima `normalize_entry` di `upstream.rs` — **tetapi `entry_to_config` mengabaikannya**: transport HTTP hanya membawa `url` + `headers` statis. Env expansion dari `~/.hermes/.env` + env proses. | `auth: oauth` adalah titik konfigurasi alami (§5); tidak perlu field auth baru. |
| `upstream.rs` (2674) | `HttpTransport`: header statis `BTreeMap` disalin saat konstruksi, ditempel di tiap `send_raw`; `mcp-session-id` di `RwLock`; error non-2xx menyertakan 400 char body upstream. `UpstreamConnector` punya `connect_lock: Mutex`, health, upsert baris `servers`. | Injeksi Bearer dinamis + refresh single-flight masuk di sini (langkah 5, §6). Body error harus disanitasi sebelum token hidup di jalur ini. |
| `dashboard.rs` (2196) | Sesi admin (token hash SHA-256), approvals tier-2, grants, masking YAML secret. | UI/status connect (langkah 4); pola token acak+hash. |
| `main.rs` (3478) | Router axum; route OAuth AS (`/register`, `/authorize`, `/token`, well-known), `/admin/*`, `/dashboard/api/*`. `AppState` memegang `db: Arc<Mutex<Connection>>`, registry, issuer. | Route callback baru `GET /oauth/upstream/callback` (langkah 4). |

Kripto yang ada: **tidak ada enkripsi simetris sama sekali.** Tidak ada
crate `aes-gcm`/`ring`/`chacha20poly1305` di `Cargo.toml`; `Cargo.lock`
hanya memuat transitif `base64`, `getrandom`, `rand`, `subtle`,
`zeroize` (bukan dependensi langsung — tidak boleh dipakai diam-diam).
Keacakan saat ini = `Uuid::new_v4()` digabung (`random_token` di
`oauth.rs`/`dashboard.rs`): cukup untuk token buram, tetapi nonce
GCM/state/verifier butuh byte CSPRNG mentah yang eksplisit (§4).
Tidak ada secret store/encryption key yang sudah ada: secret hidup di
env/`~/.hermes/.env`/`servers.yaml` (600). Kunci enkripsi adalah
keputusan baru (§4.2), bukan "pakai yang sudah ada".

Keadaan file produksi saat inventaris (stat saja, isi tidak dibaca):
`~/.omnigate/` 0700, `servers.yaml` 0600, `omnigate.db` 0644 —
mode DB longgar terkompensasi direktori 0700; perketat ke 0600
(termasuk `-wal`/`-shm`) pada jendela deploy langkah 8, bukan sekarang.

Test yang ada: unit test inline per modul (±41) + `tests/integration_http.rs`
(2). Pola DB test: `init_database` in-memory. Langkah 2 mengikuti pola
yang sama, tanpa harness baru.

## 2. Keputusan desain ringkas

1. Modul baru `rust/app/src/upstream_oauth/` (`mod.rs`, `crypto.rs`,
   `store.rs`; `discovery.rs`/`flow.rs`/`refresh.rs` menyusul langkah
   3–5). Terpisah dari `oauth.rs` (AS) agar dua peran tidak tercampur.
2. Enkripsi AES-256-GCM (RustCrypto `aes-gcm`), envelope berversi,
   AAD mengikat server+field. Kunci 32 byte dari file 0600 atau env.
3. State pending disimpan sebagai hash SHA-256, sekali pakai atomik,
   TTL 10 menit. Code verifier terenkripsi.
4. Skema DB versi 11, tiga tabel `upstream_oauth_*`, tanpa FK ke
   `servers` (sumber kebenaran konfigurasi adalah `servers.yaml`;
   baris `servers` hanya proyeksi runtime yang bisa belum ada saat
   connect dan bisa dihapus tanpa harus menghapus kredensial).
5. `servers.yaml`: `auth: oauth` mengaktifkan; header `Authorization`
   statis bersamaan = error konfigurasi, bukan diam-diam ditimpa.

## 3. Migrasi DB (skema v10 → v11)

Mekanisme mengikuti pola yang ada persis: DDL baru masuk `BASE_DDL`
(idempoten, jalan tiap init), `SCHEMA_VERSION` 10 → 11,
`run_migrations` membump `user_version`. Tidak ada migrasi data.
Rollback aman: binary lama mengabaikan tabel baru; `user_version`
tetap 11 (tidak diturunkan) dan `run_migrations` lama tidak
memaksakan turun. Semua timestamp tabel baru epoch ms INTEGER,
konsisten dengan `oauth_codes`/`oauth_tokens`.

```sql
CREATE TABLE IF NOT EXISTS upstream_oauth_clients (
  server_id TEXT PRIMARY KEY,
  issuer TEXT NOT NULL,
  client_id TEXT NOT NULL,
  client_secret_enc TEXT,               -- NULL = client publik PKCE
  token_endpoint_auth_method TEXT NOT NULL DEFAULT 'none'
    CHECK (token_endpoint_auth_method IN
      ('none','client_secret_basic','client_secret_post')),
  authorization_endpoint TEXT NOT NULL,
  token_endpoint TEXT NOT NULL,
  registration_endpoint TEXT,
  revocation_endpoint TEXT,
  scope TEXT,
  resource TEXT,                        -- RFC 8707, mis. URL MCP upstream
  redirect_uri TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS upstream_oauth_tokens (
  server_id TEXT PRIMARY KEY,
  access_token_enc TEXT NOT NULL,
  refresh_token_enc TEXT,
  token_type TEXT NOT NULL DEFAULT 'Bearer',
  expires_at INTEGER,                   -- epoch ms; NULL = tidak diketahui
  scope TEXT,
  obtained_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  refresh_failures INTEGER NOT NULL DEFAULT 0,
  last_error_code TEXT,                 -- kode OAuth tersanitasi saja
  last_error_at INTEGER
);

CREATE TABLE IF NOT EXISTS upstream_oauth_pending (
  state_hash TEXT PRIMARY KEY,          -- sha256_hex(state), state mentah tak disimpan
  server_id TEXT NOT NULL,
  issuer TEXT NOT NULL,
  code_verifier_enc TEXT NOT NULL,
  nonce_hash TEXT,                      -- hanya bila scope openid diminta
  redirect_uri TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,          -- created_at + 600_000
  consumed_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_upstream_oauth_pending_expiry
  ON upstream_oauth_pending(expires_at);
CREATE INDEX IF NOT EXISTS idx_upstream_oauth_pending_server
  ON upstream_oauth_pending(server_id);
```

Perbedaan dari sketsa dokumen rujukan, disengaja: `state` → `state_hash`
(bocornya DB tidak memberi state yang bisa dipakai), tambah
`token_endpoint_auth_method`/`revocation_endpoint`/`resource`
(discovery langkah 3 butuh menyimpannya), `expires_at` token boleh
NULL (tidak semua penyedia mengirim `expires_in`), dan kolom
kegagalan refresh agar DEGRADED punya alasan tanpa log token.
`nonce` mentah tidak disimpan; tanpa scope `openid` kolom NULL.

Aturan store (`store.rs`, semua lewat `&Connection` yang sudah
dimutex `AppState`):

- Konsumsi pending atomik sekali pakai:
  `UPDATE ... SET consumed_at=? WHERE state_hash=? AND consumed_at IS NULL AND expires_at>?`
  lalu baca baris hanya bila `changes()==1`; replay/kedaluwarsa = gagal
  generik yang sama. Pembersihan berkala: `DELETE WHERE expires_at<=?`.
- Simpan/rotasi token satu `INSERT ... ON CONFLICT(server_id) DO UPDATE`
  dalam satu statement — access+refresh tidak pernah setengah terganti.
  Refresh tanpa refresh token baru mempertahankan yang lama
  (`COALESCE(excluded.refresh_token_enc, refresh_token_enc)`).
- Disconnect = hapus baris tokens (+pending server itu); baris client
  dipertahankan agar reconnect tidak DCR ulang, kecuali operator
  memilih hapus client juga.
- Tidak ada plaintext token/secret/verifier yang pernah masuk SQL,
  log, audit, atau error. `last_error_code` hanya dari daftar kode
  OAuth yang dikenal (`invalid_grant`, dst.), bukan body upstream.

## 4. Modul kripto (`upstream_oauth/crypto.rs`)

### 4.1 Dependensi

Tambah dependensi langsung (pin versi saat implementasi, cek
`cargo tree` + audit sebelum commit): `aes-gcm` (RustCrypto, fitur
`getrandom` untuk `OsRng`), `zeroize`. Byte acak state/verifier/nonce
dari `getrandom`/`OsRng` yang sama — bukan UUID. `base64url_encode`
yang ada dinaikkan `pub(crate)` dari `oauth.rs`; decoder base64url
ketat ditulis di `crypto.rs` (decoder di `governor.rs` privat dan
khusus base64 standar berpadding; decoder di `oauth.rs` longgar —
keduanya tidak cocok untuk envelope).

Alternatif ditolak: implementasi AES-GCM hand-rolled (pola SHA-256
hand-rolled yang ada bukan preseden untuk AEAD), `ring` (build C/asm,
lebih berat untuk kebutuhan ini).

### 4.2 Kunci

Belum ada kunci enkripsi di OmniGate. Urutan muat:

1. `OMNIGATE_UPSTREAM_OAUTH_KEY` — base64url 32 byte, bila diset.
2. File `OMNIGATE_UPSTREAM_OAUTH_KEY_FILE`, default
   `~/.omnigate/upstream-oauth.key`, isi base64url 32 byte, wajib
   0600 (lebih longgar = error keras, bukan peringatan).

Pembuatan kunci hanya eksplisit (perintah/dashboard saat connect
pertama, langkah 4) dengan `O_EXCL` + 0600 — **tidak** auto-generate
diam-diam saat startup: DB hasil restore tanpa kunci harus gagal
tertutup (server OAuth DEGRADED "kunci tidak tersedia"), bukan
mengenkripsi ulang dengan kunci baru dan menghanguskan token lama.
Kunci salah/hilang saat token ada = error tertutup yang sama; tidak
pernah menimpa token yang tidak bisa didekripsi. `key_id` =
8 hex pertama `sha256(kunci)` untuk mengenali kunci tanpa
membocorkannya, dan membuka jalan rotasi kunci kelak (enkripsi ulang
per baris; di luar cakupan langkah 2).

### 4.3 Envelope dan API

Format teks satu kolom: `v1.<key_id>.<nonce_b64url>.<ciphertext_b64url>`
(nonce 12 byte acak per enkripsi; tag GCM 16 byte menempel di
ciphertext oleh crate). AAD =
`omnigate-upstream-oauth:v1:{server_id}:{field}` dengan `field` ∈
`client_secret|access_token|refresh_token|code_verifier` — ciphertext
tidak bisa dipindah antar server maupun antar field.

```rust
pub struct SecretBox { /* kunci Zeroizing<[u8;32]>, key_id */ }
impl SecretBox {
    pub fn load(omnigate_dir: &Path) -> Result<Option<Self>, CryptoError>;
    pub fn encrypt(&self, server_id: &str, field: Field, plaintext: &str)
        -> Result<String, CryptoError>;
    pub fn decrypt(&self, server_id: &str, field: Field, envelope: &str)
        -> Result<Zeroizing<String>, CryptoError>;
}
```

`Debug` manual teredaksi untuk `SecretBox` dan tipe plaintext;
`CryptoError` tidak membawa plaintext/kunci/ciphertext. Dekripsi
gagal (tag/AAD/kunci/format) = satu error generik ke pemanggil.

### 4.4 PKCE dan state

- `code_verifier`: 32 byte CSPRNG → base64url 43 char (rentang
  RFC 7636 43–128, alfabet unreserved). Challenge =
  `oauth::pkce_s256(verifier)` yang sudah ada, metode selalu `S256`.
- `state`: 32 byte CSPRNG → base64url; yang disimpan hanya
  `sha256_hex(state)`; perbandingan lewat lookup hash, bukan
  perbandingan string state mentah.
- `nonce` (bila openid): pola sama, disimpan sebagai hash.

## 5. Konfigurasi `servers.yaml`

`auth: oauth` pada entry HTTP mengaktifkan jalur ini; `entry_to_config`
diperluas membawa `auth` ke `UpstreamServerConfig` (enum
`UpstreamAuth::None | OAuth`), dan `normalize_entry`/serializer
mempertahankannya (field sudah dikenal parser, jadi tidak hilang saat
dashboard menulis ulang YAML — risiko yang wajib diuji untuk field
baru mana pun). Scope opsional `oauthScopes: "..."` hanya ditambah
bila parser+serializer+`normalize_entry` diperbarui dalam commit yang
sama; default scope dari discovery. Entry `auth: oauth` dengan header
`Authorization` statis = ditolak saat load dengan error jelas.
Server `figma-official` berdampingan dengan `figma` Composio
(langkah 6); tidak ada token di YAML.

## 6. Titik sentuh transport (desain langkah 5, dicatat sekarang)

`HttpTransport` menerima `Option<Arc<dyn BearerProvider>>`;
`send_raw` meminta token per request (bukan header statis saat
konstruksi), refresh proaktif 60 detik sebelum `expires_at`,
single-flight per server (mutex di provider, pola `connect_lock`
yang ada), satu kali retry sesudah refresh pada 401 lalu DEGRADED
"perlu reconnect". `mcp-session-id` direset bila token berganti.
Error non-2xx tidak lagi menyertakan body mentah untuk server OAuth
(`sanitize_error_string` + potong), agar token yang dieko upstream
tidak masuk log/audit.

## 7. Rencana unit test langkah 2

Inline `#[cfg(test)]` mengikuti pola repo; DB in-memory.

Kripto (`crypto.rs`):
- Roundtrip tiap `field`; envelope cocok format `v1.…` dan tidak
  mengandung plaintext.
- KAT AES-256-GCM vektor NIST dengan nonce suntikan (API internal
  `encrypt_with_nonce` khusus test) — membuktikan pemakaian crate
  benar, bukan sekadar roundtrip sendiri.
- Tamper: ubah 1 bit ciphertext, tag, nonce, `key_id`, versi →
  dekripsi gagal; AAD beda server dan beda field → gagal; kunci
  beda → gagal.
- Nonce unik: 1000 enkripsi plaintext sama → 1000 envelope beda.
- Kunci: panjang ≠32 ditolak; base64 rusak ditolak; file mode
  longgar ditolak; file hilang + tanpa env → `Ok(None)`; env
  mengalahkan file. `Debug` tidak memuat kunci/plaintext.

PKCE/state:
- Vektor RFC 7636 Appendix B untuk `pkce_s256` (verifier contoh →
  challenge contoh).
- Verifier hasil generate: 43 char, alfabet base64url, 1000 sampel
  unik; state sama.

Store/migrasi (`store.rs`, `db.rs`):
- Init segar → `user_version == 11`, tiga tabel + indeks ada.
- Upgrade: buat DB skema v10 (DDL lama), isi baris `servers`/
  `oauth_tokens`, init ulang → v11, baris lama utuh, tabel baru kosong.
- Init dua kali idempoten; tidak ada error `user_version`.
- Pending: buat → konsumsi sukses sekali; konsumsi kedua gagal;
  kedaluwarsa (jam disuntik) gagal; state salah gagal dengan error
  yang sama; cleanup menghapus hanya yang kedaluwarsa.
- Token: simpan → baca; rotasi mengganti keduanya atomik; refresh
  tanpa refresh token baru mempertahankan lama; disconnect menghapus
  token+pending, client tetap.
- Tidak ada plaintext di DB: sesudah simpan, dump teks semua tabel
  `upstream_oauth_*` tidak mengandung token/secret/verifier contoh.

Di luar langkah 2 (langkah 3+): mock authorization server untuk
discovery/DCR, flow callback, refresh/401, grep log token.

## 8. Urutan commit langkah 2 (implementasi, belum dikerjakan)

1. `db.rs`: DDL v11 + `SCHEMA_VERSION` + test migrasi.
2. `Cargo.toml`: `aes-gcm`, `zeroize`; `upstream_oauth/crypto.rs`
   + test; `base64url_encode`/`ct_eq` jadi `pub(crate)`.
3. `upstream_oauth/store.rs` + test pending/token.
4. `config.rs`/`upstream.rs`: `auth: oauth` terbawa ke
   `UpstreamServerConfig` + test roundtrip YAML (tanpa perilaku
   transport baru; server oauth belum bisa connect sampai langkah 4).

Tiap commit: `cargo test` di `rust/app` hijau, identity
`biezz-2 <215272421+biezz-2@users.noreply.github.com>`, tanpa push
tanpa perintah Maringai, tanpa restart produksi.

## 9. Keputusan terbuka untuk Maringai

1. Sumber kunci: file `~/.omnigate/upstream-oauth.key` (rekomendasi)
   vs env saja. Keduanya didukung desain; default file.
2. Crate `aes-gcm` RustCrypto (rekomendasi) vs `ring`.
3. Scope Figma awal: read dulu sesuai dokumen rujukan; scope persis
   diverifikasi saat discovery langkah 3, bukan ditebak di sini.
