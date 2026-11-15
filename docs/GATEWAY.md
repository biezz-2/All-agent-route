# OmniGate — Gateway MCP Aktif (pasca-keputusan revitalize)

Status: **BERFUNGSI end-to-end** (diverifikasi live 2026-11-15).
`KEPUTUSAN_OMNIGATE` berubah dari `BELUM_DIPUTUSKAN` → gateway diaktifkan
untuk klien non-Hermes dan Hermes sendiri.

## Arsitektur

```
Klien MCP (Hermes/Claude/dll)
  └─ stdio → src/index.ts (6 meta-tools: search_tools, describe_tool,
             invoke_read, invoke_write, invoke_destructive, read_artifact)
       ├─ GatewayCore: tier gate, hash pinning, rug-pull, audit, output governor
       ├─ UpstreamConnector × N → server MCP upstream (stdio/http)
       └─ SkillRegistry → 114 SKILL.md sebagai tool tier-0
```

## Sumber upstream

1. `~/.hermes/config.yaml` → `mcp_servers` (read-only). Hanya `enabled != false`.
   Entry `omnigate` (pointer ke gateway sendiri) otomatis di-skip — mencegah
   rekursi spawn.
2. `omnigate.servers.yaml` (opsional, cwd) — tambah/override; `autoApprove: false`
   untuk mewajibkan approval manual.

## Autentikasi upstream

- **OAuth** (`auth: oauth`): OmniGate me-*reuse* token Hermes dari
  `~/.hermes/mcp-tokens/<key>.json`. Access token kedaluwarsa → refresh_token
  grant ke `token_endpoint` (meta.json), hasil ditulis atomik kembali.
  Lock `*.refresh.lock` Hermes dihormati. Token TIDAK pernah di-print.
- **`${VAR}`** di url/headers/args/command di-expand dari `~/.hermes/.env`
  lalu `process.env` (process.env menang).
- **Header statis** di config tetap menang atas token injeksi.

Hermes sendiri kini juga memakai OmniGate: entry `omnigate` ditambahkan ke
`~/.hermes/config.yaml` (backup: `config.yaml.bak-pre-omnigate`). Hermes melihat
hanya 6 meta-tools, bukan ~300 schema — pengurangan konteks sesuai tujuan gateway.

## Status live terakhir

- 19 upstream dikonfigurasi → **18 ACTIVE** (semua OAuth reuse token berhasil:
  composio, figma, canva, wisprflow; 9remote via token `~/.9remote/state/mcpToken`).
- ~594 tools terdaftar (266 tier-0 / 283 tier-1 / 45 tier-2) + 114 skills.
- Satu-satunya gagal: `ouroboros` (uvx spawn timeout 30s — bisa jadi cold start
  dependency; row sempat ACTIVE via reconnect background).
- Verifikasi: `invoke_read searxng::searxng_instance_info` dan
  `search_tools figma` mengembalikan data nyata lewat full path gateway.

## Menjalankan

```bash
npm install && npm run build
npm start          # stdio MCP server (daemon)
npm run dev        # watch mode
```

DB: `~/.omnigate/omnigate.db` (WAL, schema v3). Artifact besar di
`~/.omnigate/artifacts/`.

## Batasan jujur

- `invoke_destructive` tetap deny-by-default (belum ada konfirmasi host).
- OAuth reuse token Hermes — bila refresh_token ikut kedaluwarsa/dirotasi,
  server kembali DEGRADED sampai Hermes re-auth (jalankan flow OAuth di Hermes).
- Token upstream dishare dengan Hermes; rotasi refresh_token dilakukan
  write-back atomik, tapi concurrent refresh sangat rapat tetap berisiko
  (dim mitigasi lock-file 30s).
- Skills diekspos sebagai tool yang mengembalikan konten SKILL.md (bukan
  eksekusi skill) — klien memuat instruksi lalu berjalan sendiri.
- HTTP transport (Fastify, `src/transport/http.ts`) ada sebagai skeleton
  teruji-terpisah; `index.ts` saat ini stdio only.
