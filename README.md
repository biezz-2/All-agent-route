# OmniGate

Gateway MCP lokal yang mem-proxy beberapa upstream MCP server di balik facade
meta-tool yang kecil, dengan tiered authorization, proteksi rug-pull schema,
output governor, audit log, dan transport stdio + HTTP.

## Mode operasional

- **stdio** (default): `npm start` — satu instance per klien MCP lokal.
  Diperlakukan trusted/admin.
- **HTTP daemon**: `OMNIGATE_TRANSPORT=http npm start` (atau `--http`) —
  Fastify di `127.0.0.1:8640` (default), endpoint `/mcp` (Streamable HTTP),
  `/sse` + `/sse/messages` (legacy), `/health`, dan `/admin/*`.
  Auth `Bearer` token (SHA-256 di `client_tokens`), permission `AGENT`/`ADMIN`.
  Token disimpan di `~/.omnigate/http-tokens.json` (mode 0600).
  Untuk deployment publik: set `OMNIGATE_HOST`, `OMNIGATE_ALLOWED_HOSTS`,
  `OMNIGATE_ALLOWED_ORIGINS`, `OMNIGATE_PUBLIC_URL`, dan opsional TLS via
  `OMNIGATE_TLS_CERT`/`OMNIGATE_TLS_KEY`/`OMNIGATE_TLS_CA`.

## Meta-tools (7)

`search_tools`, `describe_tool`, `invoke_read`, `invoke_write`,
`invoke_destructive` (deny-by-default), `read_artifact`, dan `manage_server`
(**ADMIN-only** — disembunyikan dari `tools/list` untuk client non-ADMIN).

## Upstream & runtime management

- Sumber config: `~/.hermes/config.yaml` (`mcp_servers`) + `omnigate.servers.yaml`
  (cwd) + `~/.omnigate/servers.yaml` (kanonik; entry `enabled:false` di sini
  berfungsi sebagai tombstone yang menimpa config sumber lain).
- Runtime CRUD via `manage_server` (meta-tool) atau `/admin/servers*`
  (HTTP, ADMIN): add/update/remove/enable/disable/history/rollback.
  Perubahan dipersist ke `servers.yaml` (atomik, 0600) + snapshot history di
  `~/.omnigate/server-history/` untuk rollback.
- Schema upstream di-pin via canonical hash; perubahan -> `LOCKED_PENDING_REVIEW`.
- Connect upstream: bounded concurrency (4), timeout per transport, retry pass,
  degraded reaper tiap 5 menit.

## Artefak & audit

- Output >12.000 char dipotong + disimpan sebagai artefak (`~/.omnigate/artifacts/`,
  `chmod 700/600`, TTL 24 jam). Metadata artefak dicatat ke tabel `artifacts`
  (`expires_at`); `readArtifact` menolak artefak kedaluwarsa; sweeper berjalan
  tiap jam + saat `cleanExpiredArtifacts()` dipanggil.
- `audit_logs` mencatat `client_id` + `session_id` klien terautentikasi,
  `args_hash` + `masked_args_json` (secret di-mask), status termasuk
  `DENIED_PERMISSION` untuk penolakan admin. Kegagalan persistensi audit
  dihitung (`getAuditFailureCount`) dan dilaporkan ke stderr — tidak pernah
  menjatuhkan eksekusi tool.

## Pengembangan

```bash
npm install
npm run build     # tsc -> dist/
npm test          # node:test via tsx (tests/**/*.test.ts)
npm run dev       # tsx watch
```

Lihat `docs/GATEWAY.md` untuk arsitektur detail, `STATUS.md` untuk status
komponen vs spesifikasi, dan `docs/FR_DISPOSITION.md` untuk disposisi
requirement (Sprint 0: NO-GO untuk Hermes native; gateway ditujukan untuk
klien non-Hermes / full-schema).

## Batasan yang diketahui

- Retrieval masih **lexical-only** (MiniSearch/BM25); `src/retrieval/semantic.ts`
  berisi utilitas RRF/embedding + stub ONNX yang belum di-wire ke engine.
- `invoke_destructive` tetap deny-by-default sampai ada mekanisme konfirmasi host.
- Pinned tools: skema DB ada, daftar isi/override anotasi belum diimplementasi.
- Deploy publik wajib loopback-origin/host allowlist + TLS termination yang benar.
