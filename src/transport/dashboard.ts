/**
 * OmniGate Dashboard — single-page admin UI served by the Fastify transport.
 *
 * - GET /            -> login form (no session) atau SPA dashboard (session valid)
 * - GET /login       -> login form (mendukung ?next= untuk redirect pasca-login)
 * - POST /login      -> verifikasi token admin (client_tokens, permission ADMIN)
 *                       -> Set-Cookie HttpOnly `ogn_dash` (session acak,
 *                          dipersist di tabel dashboard_sessions agar survive
 *                          restart PM2)
 * - GET /dashboard/api/* -> JSON data real; semua wajib session admin
 *
 * Route /mcp, /health, /.well-known/* tidak disentuh.
 */

import crypto from 'node:crypto';
import os from 'node:os';
import fs from 'node:fs';
import type { FastifyInstance, FastifyRequest, FastifyReply } from 'fastify';
import type Database from 'better-sqlite3';
import type { GatewayCore } from '../core/gateway.js';
import { createOAuthClient } from './oauth.js';

export interface DashboardDeps {
  db: Database.Database;
  /** Gateway core — dipakai endpoint /dashboard/api/approvals (Tier-2). */
  gateway?: GatewayCore;
  /** Versi aplikasi (dari package.json via index.ts). */
  version?: string;
  /** Origin publik, mis. https://aimcp.biezz.my.id — untuk flag Secure cookie. */
  publicUrl?: string;
  /** Transport aktif: 'http' | 'https'. */
  protocol?: 'http' | 'https';
  /** Jumlah sesi MCP (Streamable HTTP + SSE) aktif — diisi http.ts. */
  mcpSessionCount?: () => number;
}

const COOKIE_NAME = 'ogn_dash';
const SESSION_TTL_MS = 12 * 60 * 60 * 1000; // 12 jam

// Pastikan tabel ada bahkan bila db tidak lewat initDatabase()/migrasi v7.
const SESSION_DDL = `
  CREATE TABLE IF NOT EXISTS dashboard_sessions (
    token_hash TEXT PRIMARY KEY,
    client_id TEXT NOT NULL,
    client_name TEXT NOT NULL,
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    expires_at INTEGER NOT NULL
  );
  CREATE INDEX IF NOT EXISTS idx_dashboard_sessions_expiry
    ON dashboard_sessions(expires_at);
`;

function createDashboardSession(
  db: Database.Database,
  clientId: string,
  clientName: string
): string {
  const token = crypto.randomBytes(32).toString('base64url');
  db.prepare(
    'INSERT INTO dashboard_sessions (token_hash, client_id, client_name, expires_at) VALUES (?, ?, ?, ?)'
  ).run(hashToken(token), clientId, clientName, Date.now() + SESSION_TTL_MS);
  return token;
}

function deleteDashboardSession(db: Database.Database, token: string): void {
  db.prepare('DELETE FROM dashboard_sessions WHERE token_hash = ?').run(hashToken(token));
}

function pruneExpiredSessions(db: Database.Database): void {
  db.prepare('DELETE FROM dashboard_sessions WHERE expires_at <= ?').run(Date.now());
}

function hashToken(token: string): string {
  return crypto.createHash('sha256').update(token, 'utf8').digest('hex');
}

interface TokenRow {
  id: string;
  client_name: string;
  permissions: string;
}

/** Verifikasi token admin: harus ada di client_tokens dengan permission ADMIN. */
function verifyAdminToken(db: Database.Database, token: string): { id: string; name: string } | null {
  if (!token) return null;
  const row = db
    .prepare('SELECT id, client_name, permissions FROM client_tokens WHERE token_hash = ?')
    .get(hashToken(token)) as TokenRow | undefined;
  if (!row) return null;
  const perms = row.permissions.split(/[\s,]+/).map((p) => p.trim().toUpperCase());
  if (!perms.includes('ADMIN')) return null;
  db.prepare('UPDATE client_tokens SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?').run(row.id);
  return { id: row.id, name: row.client_name };
}

function parseCookies(header: string | undefined): Record<string, string> {
  const out: Record<string, string> = {};
  if (!header) return out;
  for (const part of header.split(';')) {
    const idx = part.indexOf('=');
    if (idx === -1) continue;
    out[part.slice(0, idx).trim()] = decodeURIComponent(part.slice(idx + 1).trim());
  }
  return out;
}

/**
 * Public wrapper untuk lookup sesi dashboard — dipakai oauth.ts untuk
 * consent gate / DCR admin check tanpa import state internal.
 */
export function getDashboardSession(
  db: Database.Database,
  request: FastifyRequest
): { clientId: string; clientName: string } | null {
  return getSession(db, request);
}

function getSession(
  db: Database.Database,
  request: FastifyRequest
): { clientId: string; clientName: string } | null {
  const token = parseCookies(request.headers.cookie)[COOKIE_NAME];
  if (!token) return null;
  const row = db
    .prepare(
      'SELECT client_id, client_name, expires_at FROM dashboard_sessions WHERE token_hash = ?'
    )
    .get(hashToken(token)) as
    | { client_id: string; client_name: string; expires_at: number }
    | undefined;
  if (!row) return null;
  if (row.expires_at <= Date.now()) {
    deleteDashboardSession(db, token);
    return null;
  }
  return { clientId: row.client_id, clientName: row.client_name };
}

function sessionGuard(deps: DashboardDeps) {
  return async (request: FastifyRequest, reply: FastifyReply) => {
    if (!getSession(deps.db, request)) {
      return reply.code(401).send({ error: 'E_DASHBOARD_AUTH', message: 'Dashboard session required.' });
    }
  };
}

function cookieHeader(deps: DashboardDeps, value: string, maxAgeSec: number): string {
  const secure =
    deps.protocol === 'https' || (deps.publicUrl ?? '').startsWith('https://') ? '; Secure' : '';
  return `${COOKIE_NAME}=${value}; HttpOnly; SameSite=Lax; Path=/; Max-Age=${maxAgeSec}${secure}`;
}

/**
 * Sanitasi parameter `next` pasca-login: hanya path relatif same-origin.
 * Tolak protocol-relative (`//`), backslash (bisa di-normalize browser
 * menjadi `//host`), dan karakter kontrol. Selain itu fallback '/'.
 */
export function sanitizeNextPath(value: unknown): string {
  if (typeof value !== 'string') return '/';
  const v = value.trim();
  if (!v.startsWith('/') || v.startsWith('//')) return '/';
  if (/[\x00-\x1f\x7f\\]/.test(v)) return '/';
  return v;
}

// ---------------------------------------------------------------------------
// Data collectors — semua query langsung ke SQLite + os, tanpa mock.
// ---------------------------------------------------------------------------

function collectOverview(db: Database.Database, deps: DashboardDeps) {
  const serverRows = db
    .prepare('SELECT id, status FROM servers')
    .all() as Array<{ id: string; status: string }>;
  const byStatus: Record<string, number> = {};
  for (const s of serverRows) byStatus[s.status] = (byStatus[s.status] ?? 0) + 1;

  const toolsTotal = (
    db.prepare('SELECT COUNT(*) AS n FROM tools').get() as { n: number }
  ).n;
  const toolsEnabled = (
    db.prepare('SELECT COUNT(*) AS n FROM tools WHERE is_enabled = 1').get() as { n: number }
  ).n;

  const oauthClients = (
    db.prepare('SELECT COUNT(*) AS n FROM oauth_clients').get() as { n: number }
  ).n;

  const audit24h = (
    db.prepare(
      `SELECT COUNT(*) AS n FROM audit_logs
       WHERE created_at >= datetime('now', '-24 hours')`
    ).get() as { n: number }
  ).n;

  // Sesi MCP aktif: prefer hitungan live dari transport (http.ts inject
  // callback); fallback ke tabel mcp_sessions bila ada, else null.
  let mcpSessions: number | null = null;
  if (deps.mcpSessionCount) {
    mcpSessions = deps.mcpSessionCount();
  } else {
    const hasTable = db
      .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='mcp_sessions'")
      .get();
    if (hasTable) {
      mcpSessions = (db.prepare('SELECT COUNT(*) AS n FROM mcp_sessions').get() as { n: number }).n;
    }
  }

  return {
    version: deps.version ?? '0.1.0',
    transport: deps.protocol ?? 'http',
    uptime_seconds: Math.round(process.uptime()),
    hostname: os.hostname(),
    servers: {
      total: serverRows.length,
      active: byStatus['ACTIVE'] ?? 0,
      degraded: byStatus['DEGRADED'] ?? 0,
      down: (byStatus['DOWN'] ?? 0) + (byStatus['DISABLED'] ?? 0),
      by_status: byStatus,
    },
    tools: { total: toolsTotal, enabled: toolsEnabled },
    oauth_clients: oauthClients,
    audit_24h: audit24h,
    mcp_sessions: mcpSessions,
  };
}

function collectUpstreams(db: Database.Database) {
  const servers = db
    .prepare(
      `SELECT s.id, s.display_name, s.transport, s.status, s.url, s.updated_at,
              (SELECT COUNT(*) FROM tools t WHERE t.server_id = s.id) AS tools_count,
              (SELECT COUNT(*) FROM tools t WHERE t.server_id = s.id AND t.is_enabled = 1) AS tools_enabled
       FROM servers s ORDER BY s.display_name`
    )
    .all() as Array<Record<string, unknown>>;

  // Latency/error terakhir per server: tool_id audit berbentuk 'server::tool'.
  const lastAudit = db
    .prepare(
      `SELECT a.tool_id, a.status, a.latency_ms, a.created_at
       FROM audit_logs a ORDER BY a.created_at DESC LIMIT 500`
    )
    .all() as Array<{ tool_id: string | null; status: string; latency_ms: number; created_at: string }>;

  const lastByServer = new Map<string, { status: string; latency_ms: number; created_at: string }>();
  for (const row of lastAudit) {
    if (!row.tool_id) continue;
    const serverId = row.tool_id.split('::')[0];
    if (!lastByServer.has(serverId)) {
      lastByServer.set(serverId, {
        status: row.status,
        latency_ms: row.latency_ms,
        created_at: row.created_at,
      });
    }
  }

  return servers.map((s) => ({
    ...s,
    last_call: lastByServer.get(String(s.id)) ?? null,
  }));
}

function collectTools(db: Database.Database, q: string | undefined, limit: number) {
  const params: unknown[] = [];
  let where = '';
  if (q && q.trim()) {
    // Escape wildcard LIKE (% _ \) — input user tidak boleh mengubah
    // semantik pencarian (mis. '%' match-all).
    where =
      "WHERE t.name LIKE ? ESCAPE '\\' OR t.description_compact LIKE ? ESCAPE '\\' OR t.server_id LIKE ? ESCAPE '\\'";
    const like = `%${q.trim().replace(/[\\%_]/g, (c) => `\\${c}`)}%`;
    params.push(like, like, like);
  }
  params.push(limit);
  const rows = db
    .prepare(
      `SELECT t.id, t.server_id, t.name, t.tier, t.status, t.is_enabled,
              t.description_compact, t.updated_at
       FROM tools t ${where} ORDER BY t.server_id, t.name LIMIT ?`
    )
    .all(...(params as never[])) as Array<Record<string, unknown>>;
  return rows;
}

function collectAudit(db: Database.Database, limit: number) {
  const rows = db
    .prepare(
      `SELECT a.id, a.created_at, a.client_id, ct.client_name, a.tool_id,
              a.status, a.latency_ms, a.action_tier
       FROM audit_logs a
       LEFT JOIN client_tokens ct ON ct.id = a.client_id
       ORDER BY a.created_at DESC LIMIT ?`
    )
    .all(limit) as Array<Record<string, unknown>>;
  return rows;
}

function collectSystem() {
  const mem = { total: os.totalmem(), free: os.freemem() };
  let disk: { total_bytes: number; free_bytes: number } | null = null;
  try {
    const s = fs.statfsSync('/');
    disk = {
      total_bytes: Number(s.blocks) * Number(s.bsize),
      free_bytes: Number(s.bavail) * Number(s.bsize),
    };
  } catch {
    // statfs tidak tersedia di semua platform
  }
  return {
    hostname: os.hostname(),
    platform: os.platform(),
    release: os.release(),
    arch: os.arch(),
    node: process.version,
    uptime_seconds: Math.round(os.uptime()),
    loadavg: os.loadavg(),
    cpu_count: os.cpus().length,
    memory: { ...mem, used: mem.total - mem.free },
    disk,
  };
}

function collectOAuthClients(db: Database.Database) {
  // JANGAN expose client_secret_hash.
  const rows = db
    .prepare(
      'SELECT client_id, client_name, redirect_uris, grant_types, created_at FROM oauth_clients ORDER BY created_at DESC'
    )
    .all() as Array<Record<string, unknown>>;
  return rows.map((r) => {
    let redirectUris: string[] = [];
    try {
      const parsed = JSON.parse(String(r.redirect_uris || '[]'));
      if (Array.isArray(parsed)) redirectUris = parsed.filter((u): u is string => typeof u === 'string');
    } catch {
      redirectUris = [];
    }
    return {
      client_id: r.client_id,
      client_name: r.client_name,
      redirect_uris: redirectUris,
      grant_types: r.grant_types,
      created_at: r.created_at,
    };
  });
}

// ---------------------------------------------------------------------------
// HTML — Blocks Flat Kinetic UI (tanpa gradient/shadow/radius/blur).
// ---------------------------------------------------------------------------

const LOGIN_HTML = `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>OMNIGATE // LOGIN</title>
<link rel="preconnect" href="https://fonts.googleapis.com">
<link href="https://fonts.googleapis.com/css2?family=Inter+Tight:wght@300;500;700&family=JetBrains+Mono:wght@500;700&display=swap" rel="stylesheet">
<style>
:root{
  --ink:#111111; --bone:#F3F0E6; --paper:#E6E4DE; --ghost:#1C1C1B;
  --rule-dark:#3A3A38;
  --c1:#F4F03A; --c4:#FF5A14; --mint:#B9F0C6; --blue:#6E8BFF;
}
*{margin:0;padding:0;box-sizing:border-box;border-radius:0}
html,body{background:var(--ink);color:var(--bone);font-family:'Inter Tight',system-ui,sans-serif}
body{min-height:100vh;display:grid;place-items:center;padding:32px}
.card{width:100%;max-width:520px;background:var(--paper);color:var(--ink);border:3px solid var(--bone);padding:48px 40px}
.kicker{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;color:var(--ink);opacity:.6;margin-bottom:24px}
h1{font-weight:300;font-size:clamp(40px,8vw,64px);line-height:.95;letter-spacing:-0.03em;text-transform:uppercase}
h1 em{font-style:normal;color:var(--c4)}
.sub{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;margin-top:16px;opacity:.7}
form{margin-top:36px;display:flex;flex-direction:column;gap:14px}
label{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase}
input{font-family:'JetBrains Mono',monospace;font-size:14px;letter-spacing:.06em;padding:14px 16px;background:var(--bone);border:1.5px solid var(--ink);color:var(--ink);outline:none;width:100%}
input:focus{border-color:var(--c4)}
button{font-family:'JetBrains Mono',monospace;font-size:13px;font-weight:700;letter-spacing:.12em;text-transform:uppercase;padding:16px;background:var(--c1);color:var(--ink);border:1.5px solid var(--ink);cursor:pointer;transition:transform .12s ease}
button:hover{background:var(--ink);color:var(--bone)}
button:active{transform:scale(.96)}
.err{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.08em;text-transform:uppercase;color:var(--c4);margin-top:14px;min-height:14px}
.foot{margin-top:32px;font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.45}
</style>
</head>
<body>
<main class="card">
  <div class="kicker">OMNIGATE / ADMIN CONSOLE / v__VERSION__</div>
  <h1>GATE<br><em>KEEPER</em></h1>
  <div class="sub">Restricted — admin token required</div>
  <form id="f" autocomplete="off">
    <label for="t">Admin Token</label>
    <input id="t" name="token" type="password" placeholder="ogn_..." required autofocus>
    <button type="submit">ENTER →</button>
    <div class="err" id="err"></div>
  </form>
  <div class="foot">127.0.0.1:8640 · session cookie httponly · 12h ttl</div>
</main>
<script>
document.getElementById('f').addEventListener('submit', async (e) => {
  e.preventDefault();
  const err = document.getElementById('err');
  err.textContent = '';
  const token = document.getElementById('t').value.trim();
  const next = new URLSearchParams(location.search).get('next') || '';
  const res = await fetch('/login', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ token, next }),
  });
  if (res.ok) {
    const data = await res.json().catch(() => ({}));
    location.href = (data && typeof data.next === 'string' && data.next) || '/';
    return;
  }
  err.textContent = res.status === 401 ? 'INVALID TOKEN — ADMIN ONLY' : 'ERROR ' + res.status;
});
</script>
</body>
</html>`;

const APP_HTML = `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>OMNIGATE // DASHBOARD</title>
<link rel="preconnect" href="https://fonts.googleapis.com">
<link href="https://fonts.googleapis.com/css2?family=Inter+Tight:wght@300;400;500;700&family=JetBrains+Mono:wght@400;500;700&display=swap" rel="stylesheet">
<style>
:root{
  --ink:#111111; --bone:#F3F0E6; --paper:#E6E4DE; --ghost:#1C1C1B;
  --rule-dark:#3A3A38;
  --c1:#F4F03A; --c2:#FFA8E4; --c3:#B9B744; --c4:#FF5A14; --c5:#E3A83C;
  --c6:#FF6B57; --lav:#A9A2E0; --mint:#B9F0C6; --blue:#6E8BFF;
  --lime:#D7F246; --cyan:#6BE8F2; --peach:#FFB58A;
}
*{margin:0;padding:0;box-sizing:border-box;border-radius:0}
html{background:var(--ink)}
body{background:var(--ink);color:var(--bone);font-family:'Inter Tight',system-ui,sans-serif;min-height:100vh}
.mono{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;font-weight:500}
a{color:inherit}

/* ---------- header ---------- */
header{padding:28px 64px 0;display:flex;flex-wrap:wrap;gap:24px;align-items:flex-end;justify-content:space-between;border-bottom:1.5px solid var(--rule-dark)}
.brand h1{font-weight:300;font-size:clamp(34px,5vw,56px);line-height:.92;letter-spacing:-0.03em;text-transform:uppercase}
.brand h1 b{font-weight:300;color:var(--c1)}
.brand .tag{margin-top:10px}
.head-right{display:flex;gap:16px;align-items:center;flex-wrap:wrap}
.pill{border:1.5px solid var(--bone);padding:8px 14px}
.pill b{font-weight:700}
.btn{font-family:'JetBrains Mono',monospace;font-size:11px;font-weight:700;letter-spacing:.12em;text-transform:uppercase;padding:10px 16px;background:transparent;color:var(--bone);border:1.5px solid var(--bone);cursor:pointer;transition:transform .1s ease,background .15s,color .15s;text-decoration:none;display:inline-block}
.btn:hover{background:var(--bone);color:var(--ink)}
.btn:active{transform:scale(.94)}
.btn.solid{background:var(--c1);border-color:var(--c1);color:var(--ink)}
.btn.solid:hover{background:var(--ink);color:var(--bone);border-color:var(--bone)}

/* ---------- segmented uptime bar ---------- */
.uptime-bar{margin:24px 64px 0}
.uptime-bar .lbl{display:flex;justify-content:space-between;margin-bottom:8px}
.segs{display:flex;gap:3px;height:14px}
.seg{flex:1;background:var(--ghost);border:1px solid var(--rule-dark)}
.seg.on{background:var(--mint)}
.seg.warn{background:var(--c5)}

/* ---------- grid ---------- */
main{padding:24px 64px 64px;display:grid;grid-template-columns:repeat(12,1fr);gap:12px}
.block{border:1.5px solid var(--rule-dark);padding:20px;position:relative;overflow:hidden;min-height:150px;display:flex;flex-direction:column;justify-content:space-between}
.block .lbl{color:var(--bone);opacity:.85}
.block .ghost-num{position:absolute;right:8px;bottom:-18px;font-weight:300;font-size:96px;line-height:1;opacity:.08;pointer-events:none;font-variant-numeric:tabular-nums}
.num{font-weight:300;font-size:clamp(44px,6vw,72px);line-height:.9;letter-spacing:-0.03em;font-variant-numeric:tabular-nums}
.sub{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.65;margin-top:8px}
.b-c1{background:var(--c1);color:var(--ink);border-color:var(--ink)}
.b-c2{background:var(--c2);color:var(--ink);border-color:var(--ink)}
.b-c3{background:var(--c3);color:var(--ink);border-color:var(--ink)}
.b-c4{background:var(--c4);color:var(--bone);border-color:var(--ink)}
.b-c5{background:var(--c5);color:var(--ink);border-color:var(--ink)}
.b-lav{background:var(--lav);color:var(--ink);border-color:var(--ink)}
.b-mint{background:var(--mint);color:var(--ink);border-color:var(--ink)}
.b-blue{background:var(--blue);color:var(--ink);border-color:var(--ink)}
.b-paper{background:var(--paper);color:var(--ink);border-color:var(--ink)}
.b-ghost{background:var(--ghost);color:var(--bone)}
.b-lime{background:var(--lime);color:var(--ink);border-color:var(--ink)}
.b-cyan{background:var(--cyan);color:var(--ink);border-color:var(--ink)}
.b-peach{background:var(--peach);color:var(--ink);border-color:var(--ink)}
.b-ink{background:var(--ink);color:var(--bone)}

.span-3{grid-column:span 3}.span-4{grid-column:span 4}.span-5{grid-column:span 5}
.span-6{grid-column:span 6}.span-7{grid-column:span 7}.span-8{grid-column:span 8}
.span-12{grid-column:span 12}
@media(max-width:1100px){.span-3,.span-4,.span-5,.span-6,.span-7,.span-8{grid-column:span 12}}
@media(max-width:900px){header,main,.uptime-bar{padding-left:20px;padding-right:20px}}

/* ---------- tables ---------- */
.panel{background:var(--paper);color:var(--ink);border:1.5px solid var(--ink)}
.panel .p-head{display:flex;justify-content:space-between;align-items:center;padding:14px 18px;border-bottom:1.5px solid var(--ink);gap:12px;flex-wrap:wrap}
.panel .p-head h2{font-weight:300;font-size:22px;letter-spacing:-0.02em;text-transform:uppercase}
.scroll{overflow:auto;max-height:420px}
table{width:100%;border-collapse:collapse;font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.06em;text-transform:uppercase}
th{position:sticky;top:0;background:var(--ink);color:var(--bone);text-align:left;padding:10px 14px;font-weight:500;letter-spacing:.12em;z-index:1}
td{padding:9px 14px;border-bottom:1px dashed var(--rule-dark);font-variant-numeric:tabular-nums;white-space:nowrap}
tr:last-child td{border-bottom:none}
tbody tr:hover{background:rgba(17,17,17,.06)}
.swatch{display:inline-block;width:10px;height:10px;margin-right:8px;vertical-align:-1px}
.dotleader{border-bottom:1.5px dotted var(--rule-dark);flex:1;margin:0 8px;min-width:20px}
.row-flex{display:flex;align-items:baseline;gap:6px}
.badge{display:inline-block;padding:3px 8px;font-weight:700;font-size:10px;letter-spacing:.1em}
.b-mint .badge,.badge.mint{background:var(--mint);color:var(--ink)}
.badge.degraded{background:var(--c5);color:var(--ink)}
.badge.down,.badge.error{background:var(--c4);color:var(--bone)}
.badge.ok{background:var(--mint);color:var(--ink)}
.badge.blocked,.badge.warn{background:var(--c5);color:var(--ink)}
.badge.muted{background:var(--ghost);color:var(--bone)}
.badge.info{background:var(--blue);color:var(--ink)}
input[type=search]{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.08em;padding:8px 12px;background:var(--bone);border:1.5px solid var(--ink);color:var(--ink);outline:none;text-transform:uppercase;width:220px}
input[type=search]:focus{border-color:var(--c4)}
.empty{padding:32px;text-align:center;font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;opacity:.5}

/* ---------- system panel ---------- */
.sys-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:0}
.sys-cell{padding:14px 18px;border-right:1px dashed var(--rule-dark)}
.sys-cell:last-child{border-right:none}
.sys-cell .k{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.55}
.sys-cell .v{font-weight:300;font-size:clamp(20px,2.4vw,30px);letter-spacing:-0.02em;margin-top:6px;font-variant-numeric:tabular-nums;word-break:break-all}
.meter{height:10px;background:var(--ghost);border:1px solid var(--rule-dark);margin-top:8px;position:relative}
.meter i{position:absolute;inset:0 auto 0 0;background:var(--c1)}
.meter i.hot{background:var(--c4)}

/* ---------- motion ---------- */
@keyframes rise{from{transform:scaleY(0);transform-origin:bottom}to{transform:scaleY(1);transform-origin:bottom}}
@keyframes slideX{from{transform:scaleX(0);transform-origin:left}to{transform:scaleX(1);transform-origin:left}}
.rise{animation:rise .45s cubic-bezier(.2,.8,.2,1) both}
.slide{animation:slideX .45s cubic-bezier(.2,.8,.2,1) both}
@media (prefers-reduced-motion:reduce){
  .rise,.slide{animation:fade .3s ease both}
  @keyframes fade{from{opacity:0}to{opacity:1}}
  *{transition:none!important}
}
.refresh-note{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.5}
.btn.mini{padding:6px 10px;font-size:10px}

/* ---------- oauth client management ---------- */
.oauth-grid{display:grid;grid-template-columns:1fr 380px}
@media(max-width:1100px){.oauth-grid{grid-template-columns:1fr}}
.oauth-form{border-left:1.5px solid var(--ink);padding:18px;display:flex;flex-direction:column;gap:12px}
@media(max-width:1100px){.oauth-form{border-left:none;border-top:1.5px solid var(--ink)}}
.oauth-form h3{font-weight:300;font-size:18px;letter-spacing:-0.01em;text-transform:uppercase}
.oauth-form label{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.7}
.oauth-form input,.oauth-form textarea{font-family:'JetBrains Mono',monospace;font-size:12px;letter-spacing:.04em;padding:10px 12px;background:var(--bone);border:1.5px solid var(--ink);color:var(--ink);outline:none;width:100%;text-transform:none}
.oauth-form textarea{min-height:96px;resize:vertical;font-size:11px;line-height:1.5}
.oauth-form input:focus,.oauth-form textarea:focus{border-color:var(--c4)}
.oauth-form .btn{border-color:var(--ink);color:var(--ink);background:transparent}
.oauth-form .btn:hover{background:var(--ink);color:var(--bone)}
.oauth-form .btn.solid{background:var(--c1);border-color:var(--ink);color:var(--ink)}
.oauth-form .btn.solid:hover{background:var(--ink);color:var(--bone)}
.oauth-err{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.08em;text-transform:uppercase;color:var(--c4);min-height:12px}
.cred{margin:0 18px 18px;background:var(--mint);border:1.5px solid var(--ink);padding:14px 16px;font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.06em;text-transform:uppercase}
.cred .k{font-weight:700;margin-bottom:8px}
.cred .row{display:flex;gap:8px;margin-top:4px;word-break:break-all}
.cred .lbl2{opacity:.6;min-width:56px}
.cred .secret{font-weight:700}
</style>
</head>
<body>

<header>
  <div class="brand">
    <h1>OMNI<b>GATE</b></h1>
    <div class="tag mono">UNIFIED MCP GATEWAY / __PUBLIC_URL__</div>
  </div>
  <div class="head-right">
    <div class="pill mono" id="head-status">…</div>
    <div class="pill mono" id="head-ver">v—</div>
    <button class="btn" id="btn-refresh" type="button">REFRESH</button>
    <form method="post" action="/logout" style="margin:0"><button class="btn" type="submit">LOGOUT</button></form>
  </div>
</header>

<div class="uptime-bar">
  <div class="lbl mono"><span>UPTIME — SEGMENTED / 1 SEG = 1 HOUR (MAX 72)</span><span><span class="refresh-note" id="ov-refreshed"></span> <span id="uptime-label">—</span></span></div>
  <div class="segs" id="segs"></div>
</div>

<main>
  <!-- metric blocks -->
  <section class="block b-c1 span-3 rise" style="animation-delay:0ms">
    <div class="lbl">UPSTREAMS ACTIVE</div>
    <div class="num" id="m-active">0</div>
    <div class="sub" id="m-active-sub">of 0 total</div>
    <div class="ghost-num" id="g-active">0</div>
  </section>
  <section class="block b-c5 span-3 rise" style="animation-delay:60ms">
    <div class="lbl">DEGRADED</div>
    <div class="num" id="m-deg">0</div>
    <div class="sub">retrying via reaper</div>
    <div class="ghost-num" id="g-deg">0</div>
  </section>
  <section class="block b-c4 span-3 rise" style="animation-delay:120ms">
    <div class="lbl">DOWN / DISABLED</div>
    <div class="num" id="m-down">0</div>
    <div class="sub">blocked by gate C6</div>
    <div class="ghost-num" id="g-down">0</div>
  </section>
  <section class="block b-mint span-3 rise" style="animation-delay:180ms">
    <div class="lbl">TOOLS REGISTERED</div>
    <div class="num" id="m-tools">0</div>
    <div class="sub" id="m-tools-sub">enabled</div>
    <div class="ghost-num" id="g-tools">0</div>
  </section>
  <section class="block b-lav span-3 rise" style="animation-delay:240ms">
    <div class="lbl">OAUTH CLIENTS</div>
    <div class="num" id="m-oauth">0</div>
    <div class="sub">registered clients</div>
    <div class="ghost-num" id="g-oauth">0</div>
  </section>
  <section class="block b-cyan span-3 rise" style="animation-delay:300ms">
    <div class="lbl">AUDIT EVENTS 24H</div>
    <div class="num" id="m-audit">0</div>
    <div class="sub">gateway calls</div>
    <div class="ghost-num" id="g-audit">0</div>
  </section>
  <section class="block b-blue span-3 rise" style="animation-delay:330ms">
    <div class="lbl">MCP SESSIONS</div>
    <div class="num" id="m-mcp">—</div>
    <div class="sub">active streamable + sse</div>
    <div class="ghost-num" id="g-mcp">0</div>
  </section>

  <!-- upstreams -->
  <section class="block b-ink span-7 panel rise" style="animation-delay:360ms;padding:0">
    <div class="p-head"><h2>UPSTREAM SERVERS</h2><span><span class="refresh-note" id="up-refreshed"></span> <button class="btn mini" id="up-refresh" type="button">REFRESH</button></span></div>
    <div class="scroll"><table>
      <thead><tr><th>Server</th><th>Status</th><th>Transport</th><th>Tools</th><th>Last Call</th><th>Latency</th></tr></thead>
      <tbody id="up-body"><tr><td colspan="6" class="empty">loading…</td></tr></tbody>
    </table></div>
  </section>

  <!-- system ops -->
  <section class="block b-paper span-5 rise" style="animation-delay:420ms;padding:0">
    <div class="p-head"><h2>HOST / SYSTEM</h2><span><span class="refresh-note" id="sys-refreshed"></span> <button class="btn mini" id="sys-refresh" type="button">REFRESH</button></span></div>
    <div class="sys-grid" id="sys-grid"><div class="empty" style="grid-column:1/-1">loading…</div></div>
  </section>

  <!-- tools -->
  <section class="block b-ghost span-12 panel rise" style="animation-delay:480ms;padding:0">
    <div class="p-head">
      <h2>TOOLS REGISTRY</h2>
      <span style="display:flex;gap:10px;align-items:center">
        <span class="refresh-note" id="tool-refreshed"></span>
        <button class="btn mini" id="tool-refresh" type="button">REFRESH</button>
        <input type="search" id="tool-q" placeholder="FILTER…">
      </span>
    </div>
    <div class="scroll" style="max-height:380px"><table>
      <thead><tr><th>Tool</th><th>Server</th><th>Tier</th><th>Status</th><th>Description</th></tr></thead>
      <tbody id="tool-body"><tr><td colspan="5" class="empty">loading…</td></tr></tbody>
    </table></div>
  </section>

  <!-- audit -->
  <section class="block b-ink span-12 panel rise" style="animation-delay:540ms;padding:0">
    <div class="p-head"><h2>AUDIT LOG — LATEST</h2><span><span class="refresh-note" id="audit-refreshed"></span> <button class="btn mini" id="audit-refresh" type="button">REFRESH</button></span></div>
    <div class="scroll" style="max-height:340px"><table>
      <thead><tr><th>Time (UTC)</th><th>Client</th><th>Tool</th><th>Tier</th><th>Status</th><th>Latency</th></tr></thead>
      <tbody id="audit-body"><tr><td colspan="6" class="empty">loading…</td></tr></tbody>
    </table></div>
  </section>

  <!-- tier-2 approvals -->
  <section class="block b-c5 span-12 panel rise" style="animation-delay:660ms;padding:0">
    <div class="p-head"><h2>TIER-2 APPROVALS — PENDING</h2><span><span class="refresh-note" id="appr-refreshed"></span> <button class="btn mini" id="appr-refresh" type="button">REFRESH</button></span></div>
    <div class="scroll" style="max-height:300px"><table>
      <thead><tr><th>Requested</th><th>Client</th><th>Tool</th><th>Args (masked)</th><th>Expires (epoch ms)</th><th></th></tr></thead>
      <tbody id="appr-body"><tr><td colspan="6" class="empty">loading…</td></tr></tbody>
    </table></div>
  </section>

  <!-- oauth clients -->
  <section class="block b-paper span-12 panel rise" style="animation-delay:600ms;padding:0">
    <div class="p-head"><h2>OAUTH CLIENTS</h2><span><span class="refresh-note" id="oauth-refreshed"></span> <button class="btn mini" id="oauth-refresh" type="button">REFRESH</button></span></div>
    <div class="oauth-grid">
      <div class="scroll" style="max-height:380px"><table>
        <thead><tr><th>Client ID</th><th>Name</th><th>Redirect URIs</th><th>Created</th><th></th></tr></thead>
        <tbody id="oauth-body"><tr><td colspan="5" class="empty">loading…</td></tr></tbody>
      </table></div>
      <form class="oauth-form" id="oauth-form" autocomplete="off">
        <h3>Register Client</h3>
        <div>
          <label for="oc-name">Client Name</label>
          <input id="oc-name" name="client_name" type="text" placeholder="my-agent" required>
        </div>
        <div>
          <label for="oc-uris">Redirect URIs — satu per baris</label>
          <textarea id="oc-uris" name="redirect_uris" placeholder="https://example.com/callback" required></textarea>
        </div>
        <div>
          <label for="oc-grants">Grant Types — opsional, koma-separated</label>
          <input id="oc-grants" name="grant_types" type="text" placeholder="authorization_code,client_credentials,refresh_token">
        </div>
        <button class="btn solid" type="submit">CREATE CLIENT →</button>
        <div class="oauth-err" id="oauth-err"></div>
      </form>
    </div>
    <div id="oauth-result"></div>
  </section>
</main>

<script>
const $ = (id) => document.getElementById(id);
const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;

function countUp(el, to, dur = 400) {
  if (reduced) { el.textContent = to; return; }
  const t0 = performance.now();
  const tick = (t) => {
    const p = Math.min(1, (t - t0) / dur);
    el.textContent = Math.round(to * (1 - Math.pow(1 - p, 3)));
    if (p < 1) requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}

function fmtUptime(sec) {
  const d = Math.floor(sec / 86400), h = Math.floor((sec % 86400) / 3600),
        m = Math.floor((sec % 3600) / 60), s = sec % 60;
  const p = (n) => String(n).padStart(2, '0');
  return (d ? d + 'd ' : '') + p(h) + ':' + p(m) + ':' + p(s);
}
function fmtBytes(b) {
  if (b == null) return '—';
  const u = ['B','KB','MB','GB','TB']; let i = 0, v = b;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return v.toFixed(v >= 100 ? 0 : 1) + ' ' + u[i];
}
function esc(s) { return String(s ?? '').replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c])); }

function statusBadge(st) {
  const map = { ACTIVE: 'ok', DEGRADED: 'degraded', DOWN: 'down', DISABLED: 'muted',
    PENDING_APPROVAL: 'warn', LOCKED_PENDING_REVIEW: 'warn', REJECTED: 'down',
    SUCCESS: 'ok', ERROR: 'error', BLOCKED_TIER: 'blocked', TRUNCATED: 'warn',
    REGISTERED: 'info', APPROVED: 'ok', RUG_PULL_DETECTED: 'down', REVIVED: 'info',
    DENIED_PERMISSION: 'blocked' };
  const cls = map[st] ?? 'muted';
  return '<span class="badge ' + cls + '">' + esc(st) + '</span>';
}
function swatch(st) {
  const map = { ACTIVE: 'var(--mint)', DEGRADED: 'var(--c5)', DOWN: 'var(--c4)',
    DISABLED: 'var(--ghost)', ERROR: 'var(--c4)', SUCCESS: 'var(--mint)',
    BLOCKED_TIER: 'var(--c5)' };
  return '<span class="swatch" style="background:' + (map[st] ?? 'var(--ghost)') + '"></span>';
}

class ApiFail extends Error {}
const isAuthErr = (e) => e && e.message === 'auth';

// Semua fetch /dashboard/api/* lewat sini: timeout 10 detik supaya loading
// state tidak menggantung selamanya; network error dilempar sebagai ApiFail.
async function fetchApi(path, opts) {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 10000);
  try {
    return await fetch('/dashboard/api/' + path, { ...(opts || {}), signal: ctrl.signal });
  } catch (e) {
    throw new ApiFail('unreachable');
  } finally {
    clearTimeout(timer);
  }
}

async function api(path) {
  const r = await fetchApi(path);
  if (r.status === 401) { location.href = '/'; throw new Error('auth'); }
  if (!r.ok) throw new ApiFail('HTTP ' + r.status);
  return r.json();
}

// Blok error vermilion per section — dipakai saat fetch gagal total.
function errRow(cols) {
  return '<tr><td colspan="' + cols + '" style="background:var(--c4);color:var(--bone);font-weight:700;letter-spacing:.12em">API UNREACHABLE — FETCH FAILED / TIMEOUT</td></tr>';
}
function errCell(text) {
  return '<div class="sys-cell" style="grid-column:1/-1;background:var(--c4);color:var(--bone);font-weight:700;letter-spacing:.1em">' + esc(text) + '</div>';
}

function renderUptime(sec) {
  const hours = Math.min(72, Math.floor(sec / 3600));
  const segs = [];
  for (let i = 0; i < 72; i++) {
    segs.push('<div class="seg' + (i < hours ? ' on' : '') + '"></div>');
  }
  $('segs').innerHTML = segs.join('');
  $('uptime-label').textContent = fmtUptime(sec) + ' / 72H WINDOW';
}

async function loadOverview() {
  let o;
  try {
    o = await api('overview');
  } catch (e) {
    if (isAuthErr(e)) return;
    $('ov-refreshed').textContent = 'API UNREACHABLE';
    $('ov-refreshed').style.color = 'var(--c4)';
    $('uptime-label').textContent = 'API UNREACHABLE';
    $('head-status').innerHTML = '<b style="color:var(--c4)">● API DOWN</b>';
    return;
  }
  $('ov-refreshed').style.color = '';
  $('ov-refreshed').textContent = 'updated ' + new Date().toISOString().slice(11, 19) + ' UTC';
  $('head-ver').textContent = 'v' + o.version + ' / ' + o.transport.toUpperCase();
  const allOk = o.servers.active === o.servers.total && o.servers.total > 0;
  $('head-status').innerHTML = '<b>' + (o.servers.total ? (allOk ? '● NOMINAL' : '● ' + o.servers.active + '/' + o.servers.total + ' UP') : '○ NO UPSTREAMS') + '</b>';
  renderUptime(o.uptime_seconds);
  countUp($('m-active'), o.servers.active); $('g-active').textContent = o.servers.total;
  $('m-active-sub').textContent = 'of ' + o.servers.total + ' total';
  countUp($('m-deg'), o.servers.degraded); $('g-deg').textContent = o.servers.degraded;
  countUp($('m-down'), o.servers.down); $('g-down').textContent = o.servers.down;
  countUp($('m-tools'), o.tools.total); $('g-tools').textContent = o.tools.total;
  $('m-tools-sub').textContent = o.tools.enabled + ' enabled / ' + o.tools.total + ' registered';
  countUp($('m-oauth'), o.oauth_clients); $('g-oauth').textContent = o.oauth_clients;
  countUp($('m-audit'), o.audit_24h); $('g-audit').textContent = o.audit_24h;
  if (o.mcp_sessions == null) {
    $('m-mcp').textContent = '—';
    $('g-mcp').textContent = '—';
  } else {
    countUp($('m-mcp'), o.mcp_sessions); $('g-mcp').textContent = o.mcp_sessions;
  }
}

async function loadUpstreams() {
  let rows;
  try {
    rows = await api('upstreams');
  } catch (e) {
    if (isAuthErr(e)) return;
    $('up-body').innerHTML = errRow(6);
    return;
  }
  $('up-refreshed').textContent = 'updated ' + new Date().toISOString().slice(11, 19) + ' UTC';
  if (!rows.length) { $('up-body').innerHTML = '<tr><td colspan="6" class="empty">no servers</td></tr>'; return; }
  $('up-body').innerHTML = rows.map(s => {
    const st = s.status;
    const last = s.last_call;
    const lat = last ? (last.latency_ms < 10 ? last.latency_ms.toFixed(1) : Math.round(last.latency_ms)) + 'ms' : '—';
    const lastTxt = last ? esc(String(last.created_at).slice(5, 19).replace('T', ' ')) + ' ' + statusBadge(last.status) : '<span class="mono" style="opacity:.4">never</span>';
    return '<tr><td><span class="row-flex">' + swatch(st) + '<b>' + esc(s.display_name || s.id) + '</b></span><div class="mono" style="opacity:.5;font-size:9px">' + esc(s.id) + '</div></td>' +
      '<td>' + statusBadge(st) + '</td>' +
      '<td class="mono">' + esc(s.transport) + '</td>' +
      '<td class="mono" style="font-weight:700">' + s.tools_enabled + '<span style="opacity:.45">/' + s.tools_count + '</span></td>' +
      '<td>' + lastTxt + '</td>' +
      '<td class="mono">' + lat + '</td></tr>';
  }).join('');
}

async function loadSystem() {
  let s;
  try {
    s = await api('system');
  } catch (e) {
    if (isAuthErr(e)) return;
    $('sys-grid').innerHTML = errCell('API UNREACHABLE — SYSTEM');
    return;
  }
  $('sys-refreshed').textContent = 'updated ' + new Date().toISOString().slice(11, 19) + ' UTC';
  const memPct = Math.round(100 * s.memory.used / s.memory.total);
  const diskPct = s.disk ? Math.round(100 * (1 - s.disk.free_bytes / s.disk.total_bytes)) : null;
  const cells = [
    ['HOSTNAME', esc(s.hostname)],
    ['OS', esc(s.platform + ' ' + s.release)],
    ['UPTIME', fmtUptime(s.uptime_seconds)],
    ['LOAD', s.loadavg.map(v => v.toFixed(2)).join(' / ')],
    ['CPU', s.cpu_count + ' cores'],
    ['MEMORY', fmtBytes(s.memory.used) + ' / ' + fmtBytes(s.memory.total) + ' (' + memPct + '%)'],
    ['DISK /', diskPct == null ? '—' : fmtBytes(s.disk.total_bytes - s.disk.free_bytes) + ' / ' + fmtBytes(s.disk.total_bytes) + ' (' + diskPct + '%)'],
    ['NODE', esc(s.node)],
  ];
  $('sys-grid').innerHTML = cells.map(c =>
    '<div class="sys-cell"><div class="k">' + c[0] + '</div><div class="v">' + c[1] + '</div>' +
    (c[0] === 'MEMORY' ? '<div class="meter"><i class="' + (memPct > 85 ? 'hot' : '') + '" style="width:' + memPct + '%"></i></div>' : '') +
    (c[0] === 'DISK /' && diskPct != null ? '<div class="meter"><i class="' + (diskPct > 85 ? 'hot' : '') + '" style="width:' + diskPct + '%"></i></div>' : '') +
    '</div>').join('');
}

let toolTimer;
async function loadTools() {
  const q = $('tool-q').value.trim();
  let rows;
  try {
    rows = await api('tools' + (q ? '?q=' + encodeURIComponent(q) : ''));
  } catch (e) {
    if (isAuthErr(e)) return;
    $('tool-body').innerHTML = errRow(5);
    return;
  }
  $('tool-refreshed').textContent = 'updated ' + new Date().toISOString().slice(11, 19) + ' UTC';
  if (!rows.length) { $('tool-body').innerHTML = '<tr><td colspan="5" class="empty">no tools match</td></tr>'; return; }
  $('tool-body').innerHTML = rows.map(t =>
    '<tr><td><b>' + esc(t.name) + '</b><div class="mono" style="opacity:.45;font-size:9px">' + esc(t.id) + '</div></td>' +
    '<td class="mono">' + esc(t.server_id) + '</td>' +
    '<td class="mono" style="font-weight:700">T' + (t.tier ?? '—') + '</td>' +
    '<td>' + statusBadge(t.status) + (t.is_enabled ? '' : ' <span class="badge muted">OFF</span>') + '</td>' +
    '<td style="white-space:normal;max-width:340px">' + esc((t.description_compact || '').slice(0, 140)) + '</td></tr>'
  ).join('');
}
$('tool-q').addEventListener('input', () => { clearTimeout(toolTimer); toolTimer = setTimeout(loadTools, 250); });

async function loadAudit() {
  let rows;
  try {
    rows = await api('audit');
  } catch (e) {
    if (isAuthErr(e)) return;
    $('audit-body').innerHTML = errRow(6);
    return;
  }
  $('audit-refreshed').textContent = 'updated ' + new Date().toISOString().slice(11, 19) + ' UTC';
  if (!rows.length) { $('audit-body').innerHTML = '<tr><td colspan="6" class="empty">no audit events</td></tr>'; return; }
  $('audit-body').innerHTML = rows.map(a =>
    '<tr><td class="mono">' + esc(String(a.created_at).replace(' ', 'T') + 'Z') + '</td>' +
    '<td class="mono">' + esc(a.client_name || a.client_id || '—') + '</td>' +
    '<td><b>' + esc(a.tool_id || '—') + '</b></td>' +
    '<td class="mono">' + esc(a.action_tier) + '</td>' +
    '<td>' + statusBadge(a.status) + '</td>' +
    '<td class="mono">' + (a.latency_ms < 10 ? Number(a.latency_ms).toFixed(1) : Math.round(a.latency_ms)) + 'ms</td></tr>'
  ).join('');
}

async function loadApprovals() {
  let rows;
  try {
    const data = await api('approvals?status=PENDING');
    rows = (data && data.approvals) || [];
  } catch (e) {
    if (isAuthErr(e)) return;
    $('appr-body').innerHTML = errRow(6);
    return;
  }
  $('appr-refreshed').textContent = 'updated ' + new Date().toISOString().slice(11, 19) + ' UTC · ' + rows.length + ' pending';
  if (!rows.length) { $('appr-body').innerHTML = '<tr><td colspan="6" class="empty">no pending tier-2 approvals</td></tr>'; return; }
  $('appr-body').innerHTML = rows.map(a =>
    '<tr><td class="mono">' + esc(String(a.created_at || '—')) + '</td>' +
    '<td class="mono">' + esc(a.client_id || '—') + '</td>' +
    '<td><b>' + esc(a.tool_id || '—') + '</b><div class="mono" style="opacity:.45;font-size:9px">' + esc(a.id) + '</div></td>' +
    '<td style="white-space:normal;max-width:280px;font-size:10px">' + esc((a.masked_args_json || '').slice(0, 160)) + '</td>' +
    '<td class="mono">' + esc(String(a.expires_at ?? '—')) + '</td>' +
    '<td style="white-space:nowrap">' +
      '<button class="btn mini" type="button" data-appr="' + esc(a.id) + '" data-decision="approve">APPROVE</button> ' +
      '<button class="btn mini" type="button" data-appr="' + esc(a.id) + '" data-decision="reject">REJECT</button>' +
    '</td></tr>'
  ).join('');
}

$('appr-body').addEventListener('click', async (e) => {
  const btn = e.target.closest('[data-appr]');
  if (!btn) return;
  const id = btn.getAttribute('data-appr');
  const decision = btn.getAttribute('data-decision');
  if (!confirm('MARK APPROVAL ' + id + ' AS ' + decision.toUpperCase() + '?')) return;
  btn.disabled = true;
  let r;
  try {
    r = await fetchApi('approvals/' + encodeURIComponent(id) + '/' + decision, { method: 'POST' });
  } catch (e) {
    btn.disabled = false;
    alert('API UNREACHABLE — GATEWAY TIDAK MERESPON');
    return;
  }
  if (r.status === 401) { location.href = '/'; return; }
  if (!r.ok) { btn.disabled = false; alert('DECISION GAGAL — HTTP ' + r.status); return; }
  loadApprovals();
});

async function loadOAuth() {
  let rows;
  try {
    rows = await api('oauth-clients');
  } catch (e) {
    if (isAuthErr(e)) return;
    $('oauth-body').innerHTML = errRow(5);
    return;
  }
  $('oauth-refreshed').textContent = 'updated ' + new Date().toISOString().slice(11, 19) + ' UTC · ' + rows.length + ' clients';
  if (!rows.length) { $('oauth-body').innerHTML = '<tr><td colspan="5" class="empty">no oauth clients</td></tr>'; return; }
  $('oauth-body').innerHTML = rows.map(c => {
    const uris = Array.isArray(c.redirect_uris) ? c.redirect_uris : [];
    const uriTxt = uris.length
      ? uris.map(u => '<div class="mono" style="font-size:10px;white-space:normal;word-break:break-all">' + esc(u) + '</div>').join('')
      : '<span style="opacity:.4">—</span>';
    return '<tr><td class="mono"><b>' + esc(c.client_id) + '</b></td>' +
      '<td>' + esc(c.client_name || '—') + '</td>' +
      '<td style="white-space:normal;max-width:280px">' + uriTxt + '</td>' +
      '<td class="mono">' + esc(String(c.created_at || '—')) + '</td>' +
      '<td><button class="btn mini" type="button" data-revoke="' + esc(c.client_id) + '">REVOKE</button></td></tr>';
  }).join('');
}

$('oauth-body').addEventListener('click', async (e) => {
  const btn = e.target.closest('[data-revoke]');
  if (!btn) return;
  const cid = btn.getAttribute('data-revoke');
  if (!confirm('REVOKE CLIENT ' + cid + '? Tokens terkait ikut dicabut.')) return;
  btn.disabled = true;
  let r;
  try {
    r = await fetchApi('oauth-clients/' + encodeURIComponent(cid), { method: 'DELETE' });
  } catch (e) {
    btn.disabled = false;
    alert('API UNREACHABLE — GATEWAY TIDAK MERESPON');
    return;
  }
  if (r.status === 401) { location.href = '/'; return; }
  if (!r.ok) { btn.disabled = false; alert('REVOKE GAGAL — HTTP ' + r.status); return; }
  loadOAuth();
});

$('oauth-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const err = $('oauth-err');
  err.textContent = '';
  $('oauth-result').innerHTML = '';
  const name = $('oc-name').value.trim();
  const uris = $('oc-uris').value.split('\\n').map(s => s.trim()).filter(Boolean);
  const grants = $('oc-grants').value.split(',').map(s => s.trim()).filter(Boolean);
  const body = { client_name: name, redirect_uris: uris };
  if (grants.length) body.grant_types = grants;
  let r;
  try {
    r = await fetchApi('oauth-clients', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
  } catch (e) {
    err.textContent = 'API UNREACHABLE — GATEWAY TIDAK MERESPON';
    return;
  }
  const data = await r.json().catch(() => ({}));
  if (r.status === 401) { location.href = '/'; return; }
  if (!r.ok) {
    err.textContent = 'ERROR ' + r.status + ' — ' + (data.error_description || data.error || data.message || 'gagal');
    return;
  }
  $('oauth-result').innerHTML =
    '<div class="cred"><div class="k">CLIENT CREATED — SECRET SHOWN ONCE, SIMPAN SEKARANG</div>' +
    '<div class="row"><span class="lbl2">CLIENT ID</span><span>' + esc(data.client_id) + '</span></div>' +
    (data.client_secret
      ? '<div class="row"><span class="lbl2">SECRET</span><span class="secret">' + esc(data.client_secret) + '</span></div>'
      : '<div class="row"><span class="lbl2">SECRET</span><span>— (public client, PKCE only)</span></div>') +
    '<div class="row"><span class="lbl2">NAME</span><span>' + esc(data.client_name) + '</span></div>' +
    '</div>';
  $('oauth-form').reset();
  loadOAuth();
  loadOverview();
});

$('btn-refresh').addEventListener('click', refresh);
$('up-refresh').addEventListener('click', loadUpstreams);
$('sys-refresh').addEventListener('click', loadSystem);
$('tool-refresh').addEventListener('click', loadTools);
$('audit-refresh').addEventListener('click', loadAudit);
$('oauth-refresh').addEventListener('click', loadOAuth);
$('appr-refresh').addEventListener('click', loadApprovals);

async function refresh() {
  const jobs = [loadOverview(), loadUpstreams(), loadSystem(), loadTools(), loadAudit(), loadApprovals(), loadOAuth()];
  const results = await Promise.allSettled(jobs);
  const failed = results.filter(r => r.status === 'rejected');
  if (failed.length) console.warn('dashboard partial load failure', failed);
}
refresh();
setInterval(refresh, 30000);
</script>
</body>
</html>`;

// ---------------------------------------------------------------------------
// Route registration
// ---------------------------------------------------------------------------

export function registerDashboardRoutes(app: FastifyInstance, deps: DashboardDeps): void {
  const guard = sessionGuard(deps);
  const secure = deps.protocol === 'https' || (deps.publicUrl ?? '').startsWith('https://');
  void secure;

  deps.db.exec(SESSION_DDL);

  // Housekeeping: hapus session kedaluwarsa tiap 10 menit.
  const sweeper = setInterval(() => {
    try {
      pruneExpiredSessions(deps.db);
    } catch {
      // abaikan — tabel mungkin belum siap di db non-standar
    }
  }, 10 * 60 * 1000);
  sweeper.unref();
  app.addHook('onClose', async () => clearInterval(sweeper));

  app.get('/', async (request, reply) => {
    if (getSession(deps.db, request)) {
      const publicUrl = deps.publicUrl ?? '';
      reply.type('text/html; charset=utf-8');
      return reply.send(APP_HTML.replace('__PUBLIC_URL__', publicUrl || request.headers.host || ''));
    }
    reply.type('text/html; charset=utf-8');
    return reply.send(LOGIN_HTML.replace('__VERSION__', deps.version ?? '0.1.0'));
  });

  app.get('/login', async (request, reply) => {
    const q = request.query as Record<string, string | undefined>;
    // Sudah punya sesi -> langsung ke tujuan (next sudah tersanitasi).
    if (getSession(deps.db, request)) {
      return reply.redirect(sanitizeNextPath(q.next), 302);
    }
    reply.type('text/html; charset=utf-8');
    return reply.send(LOGIN_HTML.replace('__VERSION__', deps.version ?? '0.1.0'));
  });

  app.post('/login', async (request, reply) => {
    const body = (request.body ?? {}) as { token?: string; next?: string };
    const q = request.query as Record<string, string | undefined>;
    const token = typeof body.token === 'string' ? body.token.trim() : '';
    const client = token ? verifyAdminToken(deps.db, token) : null;
    if (!client) {
      return reply.code(401).send({ error: 'E_DASHBOARD_AUTH', message: 'Invalid admin token.' });
    }
    const sessionToken = createDashboardSession(deps.db, client.id, client.name);
    reply.header(
      'set-cookie',
      cookieHeader(deps, sessionToken, Math.floor(SESSION_TTL_MS / 1000))
    );
    // `next` diterima via body (JSON) maupun query; disanitasi ketat —
    // hanya path same-origin, fallback '/'.
    const next = sanitizeNextPath(body.next ?? q.next);
    return { ok: true, client: client.name, next };
  });

  app.post('/logout', async (_request, reply) => {
    const token = parseCookies(_request.headers.cookie)[COOKIE_NAME];
    if (token) deleteDashboardSession(deps.db, token);
    reply.header('set-cookie', cookieHeader(deps, '', 0));
    return reply.redirect('/');
  });

  const api = (path: string, fn: (req: FastifyRequest) => unknown) => {
    app.get(`/dashboard/api/${path}`, { preHandler: guard }, async (request) => fn(request));
  };

  api('overview', () => collectOverview(deps.db, deps));
  api('upstreams', () => collectUpstreams(deps.db));
  api('system', () => collectSystem());
  api('oauth-clients', () => collectOAuthClients(deps.db));
  api('audit', (request) => {
    const q = request.query as Record<string, string>;
    const limit = Math.min(200, Math.max(1, Number(q.limit) || 50));
    return collectAudit(deps.db, limit);
  });
  api('tools', (request) => {
    const q = request.query as Record<string, string>;
    const limit = Math.min(1000, Math.max(1, Number(q.limit) || 500));
    return collectTools(deps.db, q.q, limit);
  });

  // --- OAuth client management (admin) -------------------------------------
  // POST membuat client baru — reuse createOAuthClient() yang sama dengan
  // /register (RFC 7591). client_secret hanya dikembalikan SEKALI di response.

  app.post('/dashboard/api/oauth-clients', { preHandler: guard }, async (request, reply) => {
    const body = (request.body ?? {}) as Record<string, unknown>;
    // redirect_uris: array JSON, atau string multi-baris (satu URI per baris).
    let redirectUris: unknown = body.redirect_uris;
    if (typeof redirectUris === 'string') {
      redirectUris = redirectUris.split('\n').map((s) => s.trim()).filter(Boolean);
    }
    // grant_types: array, atau string comma-separated.
    let grantTypes: unknown = body.grant_types;
    if (typeof grantTypes === 'string') {
      grantTypes = grantTypes.split(',').map((s) => s.trim()).filter(Boolean);
    }
    const result = createOAuthClient(deps.db, {
      client_name: body.client_name,
      redirect_uris: redirectUris,
      grant_types: grantTypes,
      token_endpoint_auth_method: body.token_endpoint_auth_method,
    });
    if (!result.ok) {
      return reply.code(400).send({ error: result.error, error_description: result.error_description });
    }
    const { ok: _ok, ...payload } = result;
    return reply.code(201).send(payload);
  });

  // DELETE mencabut client: hapus row oauth_clients + semua oauth_tokens dan
  // oauth_codes terkait. Client dari env (OMNIGATE_OAUTH_CLIENTS) tidak ada di
  // tabel ini -> 404.
  app.delete('/dashboard/api/oauth-clients/:client_id', { preHandler: guard }, async (request, reply) => {
    const { client_id } = request.params as { client_id: string };
    const res = deps.db.prepare('DELETE FROM oauth_clients WHERE client_id = ?').run(client_id);
    if (res.changes === 0) {
      return reply.code(404).send({ error: 'E_NOT_FOUND', message: 'OAuth client tidak ditemukan.' });
    }
    deps.db.prepare('DELETE FROM oauth_tokens WHERE client_id = ?').run(client_id);
    deps.db.prepare('DELETE FROM oauth_codes WHERE client_id = ?').run(client_id);
    return { ok: true, client_id };
  });

  // --- Tier-2 approvals (schema v8) -----------------------------------------
  // Read/decide pending_approvals via GatewayCore — cermin endpoint
  // /admin/approvals* tetapi dijaga session cookie dashboard (bukan bearer).

  const approvalsUnavailable = (reply: FastifyReply) =>
    reply.code(503).send({
      error: 'E_APPROVALS_UNAVAILABLE',
      message: 'Gateway core tidak tersedia pada transport ini.',
    });

  app.get('/dashboard/api/approvals', { preHandler: guard }, async (request, reply) => {
    if (!deps.gateway) return approvalsUnavailable(reply);
    const q = request.query as Record<string, string>;
    try {
      return { approvals: deps.gateway.listTier2Approvals(q.status || undefined) };
    } catch (err) {
      return reply.code(400).send({ error: 'E_INVALID_APPROVAL_STATUS', message: (err as Error).message });
    }
  });

  const decideDashboardApproval = (decision: 'APPROVED' | 'REJECTED') =>
    async (request: FastifyRequest, reply: FastifyReply) => {
      if (!deps.gateway) return approvalsUnavailable(reply);
      const { id } = request.params as { id: string };
      const exists = deps.db.prepare('SELECT 1 FROM pending_approvals WHERE id = ?').get(id);
      if (!exists) {
        return reply.code(404).send({ error: 'E_APPROVAL_NOT_FOUND', message: `Approval '${id}' tidak ditemukan.` });
      }
      const session = getSession(deps.db, request);
      const ok = deps.gateway.decideTier2Approval(id, decision, session?.clientId ?? 'dashboard');
      if (!ok) {
        return reply.code(400).send({
          error: 'E_APPROVAL_NOT_PENDING',
          message: 'Approval sudah diputuskan atau kedaluwarsa.',
        });
      }
      return { ok: true, approval_id: id, status: decision };
    };

  app.post('/dashboard/api/approvals/:id/approve', { preHandler: guard }, decideDashboardApproval('APPROVED'));
  app.post('/dashboard/api/approvals/:id/reject', { preHandler: guard }, decideDashboardApproval('REJECTED'));
}
