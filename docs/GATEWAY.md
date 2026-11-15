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
2. `omnigate.servers.yaml` (opsional, cwd) — tambah/override; `autoApprove: false`
   untuk mewajibkan approval manual.

Hermes sendiri kini juga memakai OmniGate: entry `omnigate` ditambahkan ke
`~/.hermes/config.yaml` (backup: `config.yaml.bak-pre-omnigate`). Hermes melihat
hanya 6 meta-tools, bukan ~300 schema — pengurangan konteks sesuai tujuan gateway.

## Status live terakhir

- 15 server ACTIVE, 465 tools terdaftar (193 tier-0 / 243 tier-1 / 29 tier-2).
- Gagal connect (perlu OAuth/token manual): composio, figma, canva, wisprflow,
  9remote → status DEGRADED, diblokir gate.
- Verifikasi: `invoke_read searxng::searxng_instance_info` mengembalikan data
  nyata dari instance SearXNG lokal melalui full path gateway.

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
- OAuth upstream belum diimplementasikan — server `auth: oauth` akan DEGRADED
  sampai token tersedia (perlu OAuth flow atau static token di config).
- Skills diekspos sebagai tool yang mengembalikan konten SKILL.md (bukan
  eksekusi skill) — klien memuat instruksi lalu berjalan sendiri.
- HTTP transport (Fastify, `src/transport/http.ts`) ada sebagai skeleton
  teruji-terpisah; `index.ts` saat ini stdio only.
