/**
 * OmniGate HTTP Transport (Fastify)
 * ============================================================
 * SPEC (from docs/TECH_STACK_FINAL.md §transport & PRD_OMNIGATE_V2.md E4):
 *
 * - Bind: loopback ONLY (`127.0.0.1:8640`, `::1` optional). Never 0.0.0.0.
 * - Agent endpoints: `POST|GET|DELETE /mcp` (Streamable HTTP, meta-tools
 *   only — see src/mcp/server.ts) and legacy `GET /sse` + `POST /sse/messages`.
 * - Admin endpoints: `/admin/*` require a `client_tokens` row whose
 *   `permissions` includes `ADMIN`.
 * - OAuth 2.0 AS (`oauth.ts`): `/authorize` (admin consent + PKCE S256),
 *   `/token`, `/register` (DCR default OFF), `/.well-known/*` metadata.
 * - Dashboard SPA (`dashboard.ts`): `GET /`, `GET|POST /login`, `POST /logout`,
 *   `/dashboard/api/*` — session cookie `ogn_dash` (persist `dashboard_sessions`).
 * - Rate limiter in-memory (sliding window) pada `/register`, `/authorize`,
 *   `/token`, `/login` → 429 (default 30 req/menit/IP, overridable via deps).
 * - Auth: `Authorization: Bearer <token>`; token stored as SHA-256 hex in
 *   `client_tokens.token_hash` (atau `oauth_tokens` untuk access token OAuth).
 *   Permissions `AGENT` (default) or `ADMIN`.
 * - Anti-DNS-rebinding / Cross-Site Hijacking: every request must pass
 *   Host validation (Host must be a loopback authority) and, when an
 *   `Origin` header is present, it must be a loopback origin (or `null`).
 * - E4 Restart-Surviving MCP Sessions:
 *   Layer 1: unknown/expired/foreign `mcp-session-id` -> HTTP 404 JSON-RPC -32001;
 *   non-initialize without `mcp-session-id` -> HTTP 400.
 *   Layer 2: persists non-secret session metadata in SQLite `mcp_sessions`
 *   (bound to `client_id`) and transparently resurrects via public SDK API
 *   (single-flight per session ID) across daemon restarts.
 * ============================================================
 */

import Fastify, { FastifyInstance, FastifyRequest, FastifyReply } from 'fastify';
import crypto from 'node:crypto';
import { randomUUID } from 'node:crypto';
import { IncomingMessage, ServerResponse } from 'node:http';
import { Socket } from 'node:net';
import type { Server as HttpsServer, ServerOptions as HttpsServerOptions } from 'node:https';
import type Database from 'better-sqlite3';
import { StreamableHTTPServerTransport } from '@modelcontextprotocol/sdk/server/streamableHttp.js';
import { SSEServerTransport } from '@modelcontextprotocol/sdk/server/sse.js';
import type { Server } from '@modelcontextprotocol/sdk/server/index.js';
import type { GatewayCore } from '../core/gateway.js';
import type { ServerRuntime } from '../core/serverRuntime.js';
import type { ToolTier } from '../core/security.js';
import { registerOAuthRoutes, oauthProtectedResourceMetadataUrl } from './oauth.js';
import { registerDashboardRoutes } from './dashboard.js';

export const DEFAULT_HOST = '127.0.0.1';
export const DEFAULT_PORT = 8640;

export type Permission = 'AGENT' | 'ADMIN';

export interface AuthenticatedClient {
  id: string;
  clientName: string;
  permissions: Permission[];
}

declare module 'fastify' {
  interface FastifyRequest {
    omnigateClient?: AuthenticatedClient;
  }
}

export interface HttpTransportDeps {
  db: Database.Database;
  gateway: GatewayCore;
  /**
   * Factory that returns a fresh MCP `Server` instance for a new session.
   * The transport never reuses a connected Server across sessions.
   * Menerima client terautentikasi agar meta-tool manage_server bisa
   * menerapkan permission gate (AGENT vs ADMIN) dan audit attribution.
   * `sessionRef.current` diisi transport setelah session ID diketahui.
   */
  createMcpServer: (
    client?: AuthenticatedClient,
    sessionRef?: { current?: string }
  ) => Server;
  /** Runtime manager upstream — untuk admin endpoints /admin/servers CRUD. */
  serverRuntime?: ServerRuntime;
  host?: string;
  port?: number;
  /** Public origin for remote clients, e.g. https://mcp.example.com:8640. */
  publicUrl?: string;
  /** Extra exact hostnames allowed in the Host header (loopback is always allowed). */
  allowedHosts?: string[];
  /** Extra exact origins allowed in the Origin header (loopback is always allowed). */
  allowedOrigins?: string[];
  /** TLS options for direct HTTPS. Omit for plain HTTP (e.g. behind a TLS proxy). */
  tls?: HttpsServerOptions;
  /** Versi aplikasi untuk dashboard header. */
  version?: string;
  /**
   * Rate limiter ringan (in-memory sliding window) untuk endpoint publik:
   * /register, /authorize, /token, /login. Default 30 req/menit per IP.
   * Set max/windowMs kecil di test untuk memicu 429.
   */
  rateLimit?: { max?: number; windowMs?: number };
  /**
   * Override session idle TTL in ms (default 30 minutes). Exposed for tests.
   */
  sessionIdleTtlMs?: number;
}

// ---------------------------------------------------------------------------
// Host / Origin validation (anti-DNS-rebinding)
// ---------------------------------------------------------------------------

const LOOPBACK_HOSTNAMES = new Set(['127.0.0.1', 'localhost', '[::1]', '::1']);

function hostWithoutPort(hostHeader: string): string {
  // Strip port: handles "127.0.0.1:8640", "[::1]:8640", "localhost:8640"
  if (hostHeader.startsWith('[')) {
    const end = hostHeader.indexOf(']');
    return end === -1 ? hostHeader : hostHeader.slice(0, end + 1);
  }
  const idx = hostHeader.lastIndexOf(':');
  // Only strip if what follows the colon is numeric (a port)
  if (idx !== -1 && /^\d+$/.test(hostHeader.slice(idx + 1))) {
    return hostHeader.slice(0, idx);
  }
  return hostHeader;
}

export function isAllowedHost(hostHeader: string | undefined, allowedHosts: readonly string[] = []): boolean {
  if (!hostHeader) return false;
  const host = hostWithoutPort(hostHeader).toLowerCase();
  if (LOOPBACK_HOSTNAMES.has(host)) return true;
  return allowedHosts.some((allowed) => hostWithoutPort(allowed).toLowerCase() === host);
}

export function isAllowedOrigin(origin: string | undefined, allowedOrigins: readonly string[] = []): boolean {
  // Absent Origin = non-browser client (curl, MCP SDK) → allowed.
  if (origin === undefined) return true;
  // "null" origin (sandboxed iframe / redirect) → reject for safety.
  if (origin === 'null') return false;
  try {
    const url = new URL(origin);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return false;
    if (LOOPBACK_HOSTNAMES.has(url.hostname.toLowerCase())) return true;
    return allowedOrigins.includes(url.origin);
  } catch {
    return false;
  }
}

function publicUrlParts(publicUrl: string | undefined): { hosts: string[]; origins: string[] } {
  if (!publicUrl) return { hosts: [], origins: [] };
  try {
    const url = new URL(publicUrl);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return { hosts: [], origins: [] };
    return { hosts: [url.hostname], origins: [url.origin] };
  } catch {
    return { hosts: [], origins: [] };
  }
}

// ---------------------------------------------------------------------------
// Bearer token auth against client_tokens
// ---------------------------------------------------------------------------

function hashToken(token: string): string {
  return crypto.createHash('sha256').update(token, 'utf8').digest('hex');
}

function parsePermissions(raw: string): Permission[] {
  const permissions = raw
    .split(/[\s,]+/)
    .map((p) => p.trim().toUpperCase())
    .filter((p): p is Permission => p === 'AGENT' || p === 'ADMIN');
  return permissions.length ? permissions : ['AGENT'];
}

/**
 * Klien OAuth yang boleh mendapat permission ADMIN secara default:
 *  - redirect_uris mengarah ke Gemini / Google connected apps
 *    (gemini.google.com atau *.googleusercontent.com), atau
 *  - client_id terdaftar di env OMNIGATE_OAUTH_ADMIN_CLIENTS (untuk static
 *    client seperti ai-studio yang tidak punya baris oauth_clients).
 * Default pembuatan baris client_tokens; nilai tersimpan di DB tetap
 * menjadi source of truth (admin bisa downgrade manual per-klien).
 */
function isGeminiRedirectUri(uri: string): boolean {
  try {
    const host = new URL(uri).hostname.toLowerCase();
    return (
      host === 'gemini.google.com' ||
      host === 'googleusercontent.com' ||
      host.endsWith('.googleusercontent.com')
    );
  } catch {
    return false;
  }
}

function oauthDefaultPermissions(
  clientId: string,
  redirectUrisJson: string | null
): string {
  const adminIds = new Set(
    (process.env.OMNIGATE_OAUTH_ADMIN_CLIENTS ?? '')
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean)
  );
  if (adminIds.has(clientId)) return 'ADMIN AGENT';
  if (redirectUrisJson) {
    try {
      const uris = JSON.parse(redirectUrisJson) as unknown;
      if (
        Array.isArray(uris) &&
        uris.some((u) => typeof u === 'string' && isGeminiRedirectUri(u))
      ) {
        return 'ADMIN AGENT';
      }
    } catch {
      // redirect_uris malformed -> tetap AGENT (fail-closed)
    }
  }
  return 'AGENT';
}

/** Klien OAuth ('oauth:*') = admin terbatas: tidak boleh mengubah guardrail
 *  (client_grants), memutuskan approval destructive, atau mutasi upstream
 *  servers — itu hak admin token asli (omnigate-http-admin / dashboard session). */
function isOAuthClient(client: AuthenticatedClient): boolean {
  return client.id.startsWith('oauth:');
}

interface TokenRow {
  id: string;
  client_name: string;
  permissions: string;
}

export function authenticateRequest(
  db: Database.Database,
  authorizationHeader: string | undefined
): AuthenticatedClient | null {
  if (!authorizationHeader || !authorizationHeader.startsWith('Bearer ')) {
    return null;
  }
  const token = authorizationHeader.slice('Bearer '.length).trim();
  if (!token) return null;

  const row = db
    .prepare('SELECT id, client_name, permissions FROM client_tokens WHERE token_hash = ?')
    .get(hashToken(token)) as TokenRow | undefined;

  if (row) {
    db.prepare('UPDATE client_tokens SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?').run(row.id);

    return {
      id: row.id,
      clientName: row.client_name,
      permissions: parsePermissions(row.permissions),
    };
  }

  // OAuth 2.0 access tokens (authorization server endpoint /token).
  // Hanya hash SHA-256 + expiry yang disimpan; kind='access' saja.
  // redirect_uris di-join dari oauth_clients untuk menentukan permission
  // default (klien Gemini/Google -> ADMIN AGENT).
  const oauthRow = db
    .prepare(
      `SELECT ot.client_id, ot.client_name, oc.redirect_uris
       FROM oauth_tokens ot
       LEFT JOIN oauth_clients oc ON oc.client_id = ot.client_id
       WHERE ot.token_hash = ? AND ot.kind = 'access' AND ot.expires_at > ?`
    )
    .get(hashToken(token), Date.now()) as
    | { client_id: string; client_name: string | null; redirect_uris: string | null }
    | undefined;

  if (!oauthRow) return null;

  // audit_logs.client_id FK ke client_tokens — pastikan baris ada untuk
  // klien OAuth (token_hash dummy unik; auth tetap via oauth_tokens).
  const oauthClientId = `oauth:${oauthRow.client_id}`;
  const defaultPerms = oauthDefaultPermissions(oauthRow.client_id, oauthRow.redirect_uris);
  db.prepare(
    `INSERT OR IGNORE INTO client_tokens (id, client_name, token_hash, permissions)
     VALUES (?, ?, ?, ?)`
  ).run(oauthClientId, oauthRow.client_name || oauthRow.client_id, `oauth-internal:${oauthRow.client_id}`, defaultPerms);

  // Permission efektif = nilai tersimpan (bukan default) — baris lama yang
  // sudah dielevasi manual tetap dihormati, dan upgrade manual bertahan.
  const stored = db
    .prepare('SELECT permissions FROM client_tokens WHERE id = ?')
    .get(oauthClientId) as { permissions: string } | undefined;

  return {
    id: oauthClientId,
    clientName: oauthRow.client_name || oauthRow.client_id,
    permissions: stored ? parsePermissions(stored.permissions) : parsePermissions(defaultPerms),
  };
}

function requirePermission(allowed: readonly Permission[], wwwAuthenticate?: string) {
  return async (request: FastifyRequest, reply: FastifyReply) => {
    const client = request.omnigateClient;
    if (!client) {
      // RFC 6750 + MCP auth spec (2025-06-18): respons 401 pada resource
      // terproteksi WAJIB membawa challenge WWW-Authenticate agar klien
      // tahu kemana menemukan Authorization Server.
      if (wwwAuthenticate) reply.header('WWW-Authenticate', wwwAuthenticate);
      return reply.code(401).send({ error: 'E_UNAUTHORIZED', message: 'Missing or invalid bearer token.' });
    }
    if (!client.permissions.some((p) => allowed.includes(p))) {
      return reply.code(403).send({ error: 'E_FORBIDDEN', message: `Requires permission: ${allowed.join('|')}` });
    }
  };
}

// ---------------------------------------------------------------------------
// Synthetic Node HTTP pair for public-API MCP session resurrection (E4)
// ---------------------------------------------------------------------------

async function dispatchSyntheticMcpPost(
  transport: StreamableHTTPServerTransport,
  headers: Record<string, string>,
  parsedBody: unknown
): Promise<{ statusCode: number; bodyText: string }> {
  const socket = new Socket();
  const req = new IncomingMessage(socket);
  req.method = 'POST';
  req.url = '/mcp';
  req.headers = { ...headers };

  const res = new ServerResponse(req);
  const chunks: Buffer[] = [];
  let finished = false;
  let resolveDone!: () => void;
  const done = new Promise<void>((r) => {
    resolveDone = r;
  });

  const origWrite = res.write.bind(res);
  res.write = ((chunk: unknown, ...rest: unknown[]) => {
    if (chunk !== undefined && chunk !== null) {
      chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(String(chunk), 'utf8'));
    }
    return (origWrite as (...a: unknown[]) => boolean)(chunk, ...rest);
  }) as typeof res.write;

  const origEnd = res.end.bind(res);
  res.end = ((chunk?: unknown, ...rest: unknown[]) => {
    if (chunk !== undefined && chunk !== null && typeof chunk !== 'function') {
      chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(String(chunk), 'utf8'));
    }
    const r = (origEnd as (...a: unknown[]) => ServerResponse)(chunk, ...rest);
    if (!finished) {
      finished = true;
      resolveDone();
    }
    return r;
  }) as typeof res.end;

  await transport.handleRequest(req, res, parsedBody);
  await Promise.race([
    done,
    new Promise<void>((_, rej) =>
      setTimeout(() => rej(new Error('Synthetic MCP resurrection request timed out')), 5000)
    ),
  ]);
  socket.destroy();
  return {
    statusCode: res.statusCode,
    bodyText: Buffer.concat(chunks).toString('utf8'),
  };
}

function isInitializePayload(body: unknown): {
  isInit: boolean;
  protocolVersion: string;
  clientInfo: unknown;
  capabilities: unknown;
} {
  const msgs = Array.isArray(body) ? body : body && typeof body === 'object' ? [body] : [];
  for (const m of msgs) {
    if (m && typeof m === 'object' && (m as Record<string, unknown>).method === 'initialize') {
      const params = ((m as Record<string, unknown>).params ?? {}) as Record<string, unknown>;
      return {
        isInit: true,
        protocolVersion:
          typeof params.protocolVersion === 'string' && params.protocolVersion
            ? params.protocolVersion
            : '2025-03-26',
        clientInfo: params.clientInfo ?? null,
        capabilities: params.capabilities ?? {},
      };
    }
  }
  return {
    isInit: false,
    protocolVersion: '2025-03-26',
    clientInfo: null,
    capabilities: {},
  };
}

// ---------------------------------------------------------------------------
// Server builder
// ---------------------------------------------------------------------------

export function buildHttpTransportServer(deps: HttpTransportDeps): FastifyInstance {
  const { db, gateway, createMcpServer } = deps;
  const publicParts = publicUrlParts(deps.publicUrl);
  const allowedHosts = [...(deps.allowedHosts ?? []), ...publicParts.hosts];
  const allowedOrigins = [...(deps.allowedOrigins ?? []), ...publicParts.origins];
  const app = deps.tls
    ? (Fastify<HttpsServer>({ logger: false, bodyLimit: 4 * 1024 * 1024, https: deps.tls }) as unknown as FastifyInstance)
    : Fastify({ logger: false, bodyLimit: 4 * 1024 * 1024 });

  // Parser JSON toleran body kosong: klien MCP lazim mengirim
  // `DELETE /mcp` (dan POST notification) dengan content-type json tapi
  // body kosong — parser default Fastify menolak 400 sebelum handler.
  app.addContentTypeParser('application/json', { parseAs: 'string' }, (_req, body, done) => {
    const raw = typeof body === 'string' ? body : body.toString('utf8');
    if (!raw.trim()) {
      done(null, {});
      return;
    }
    try {
      done(null, JSON.parse(raw));
    } catch (err) {
      done(err as Error);
    }
  });

  // OAuth /token dan klien MCP lama mengirim application/x-www-form-urlencoded.
  app.addContentTypeParser('application/x-www-form-urlencoded', { parseAs: 'string' }, (_req, body, done) => {
    const raw = typeof body === 'string' ? body : body.toString('utf8');
    const params: Record<string, string> = {};
    for (const [k, v] of new URLSearchParams(raw)) {
      params[k] = v;
    }
    done(null, params);
  });

  // --- Rate limiter (in-memory sliding window per IP) ----------------------
  // Melindungi endpoint publik yang mahal/abusable: /register (DCR),
  // /authorize (consent+token), /token (grant processing), /login (tebak
  // token admin). Satu bucket shared per IP untuk keempat path.
  const RL_PATHS = new Set(['/register', '/authorize', '/token', '/login']);
  const rlMax = deps.rateLimit?.max ?? 30;
  const rlWindowMs = deps.rateLimit?.windowMs ?? 60_000;
  const rlBuckets = new Map<string, number[]>();

  const rateLimitAllow = (key: string): boolean => {
    const now = Date.now();
    const cutoff = now - rlWindowMs;
    let arr = rlBuckets.get(key);
    if (!arr) {
      arr = [];
      rlBuckets.set(key, arr);
    }
    while (arr.length > 0 && arr[0]! <= cutoff) arr.shift();
    if (arr.length >= rlMax) return false;
    arr.push(now);
    // Prune berkala saat map membengkak — cegah memory leak dari IP acak.
    if (rlBuckets.size > 10_000) {
      for (const [k, v] of rlBuckets) {
        while (v.length > 0 && v[0]! <= cutoff) v.shift();
        if (v.length === 0) rlBuckets.delete(k);
      }
    }
    return true;
  };

  // --- Global guards -------------------------------------------------------

  app.addHook('onRequest', async (request, reply) => {
    // Host validation — anti DNS rebinding. Applies to EVERY route.
    const host = request.headers.host;
    if (!isAllowedHost(host, allowedHosts)) {
      return reply.code(403).send({
        error: 'E_DNS_REBINDING',
        message: `Host '${host ?? ''}' is not an allowed authority.`,
      });
    }
    // Origin validation — anti cross-site hijacking from browsers.
    const origin = request.headers.origin;
    if (!isAllowedOrigin(origin, allowedOrigins)) {
      return reply.code(403).send({
        error: 'E_BAD_ORIGIN',
        message: `Origin '${origin}' is not an allowed origin.`,
      });
    }
    // Rate limit SETELAH guard host/origin — exact path match (tanpa query).
    const pathOnly = request.url.split('?')[0];
    if (RL_PATHS.has(pathOnly) && !rateLimitAllow(request.ip ?? 'unknown')) {
      reply.header('retry-after', String(Math.ceil(rlWindowMs / 1000)));
      return reply.code(429).send({ error: 'E_RATE_LIMITED', message: 'Too many requests.' });
    }
  });

  app.addHook('preHandler', async (request, _reply) => {
    request.omnigateClient =
      authenticateRequest(db, request.headers.authorization) ?? undefined;
  });

  // --- Health (unauthenticated, loopback only by bind anyway) --------------

  app.get('/health', async () => {
    let dbStatus: 'ok' | 'error' = 'ok';
    let schemaVersion = 0;
    try {
      schemaVersion = Number(db.pragma('user_version', { simple: true }) ?? 0);
    } catch {
      dbStatus = 'error';
    }
    let serversTotal = 0;
    let serversActive = 0;
    let serversDegraded = 0;
    try {
      const rows = db
        .prepare('SELECT status, COUNT(*) AS n FROM servers GROUP BY status')
        .all() as Array<{ status: string; n: number }>;
      for (const r of rows) {
        serversTotal += r.n;
        if (r.status === 'ACTIVE') serversActive = r.n;
        else if (r.status === 'DEGRADED') serversDegraded = r.n;
      }
    } catch {
      dbStatus = 'error';
    }
    return {
      status: 'ok',
      service: 'omnigate',
      port: deps.port ?? DEFAULT_PORT,
      db: dbStatus,
      schema_version: schemaVersion,
      version: deps.version ?? '0.1.0',
      uptime_seconds: Math.round(process.uptime()),
      mcp_sessions: mcpSessions.size + sseSessions.size,
      servers: { total: serversTotal, active: serversActive, degraded: serversDegraded },
    };
  });

  // --- OAuth 2.0 Authorization Server (RFC 6749/7591/7636) -------------------
  const oauthIssuer =
    deps.publicUrl ?? `http://${deps.host ?? DEFAULT_HOST}:${deps.port ?? DEFAULT_PORT}`;
  registerOAuthRoutes(app, { db, issuer: oauthIssuer });
  const bearerChallenge = `Bearer resource_metadata="${oauthProtectedResourceMetadataUrl(oauthIssuer)}"`;

  // --- Agent endpoints (E4: Restart-surviving Streamable HTTP sessions) ----

  // Ensure mcp_sessions DDL exists even if a test passed a raw DB without initDatabase()
  db.exec(`
    CREATE TABLE IF NOT EXISTS mcp_sessions (
      session_id TEXT PRIMARY KEY,
      client_id TEXT NOT NULL,
      protocol_version TEXT NOT NULL,
      client_info_json TEXT,
      capabilities_json TEXT,
      created_at INTEGER NOT NULL,
      last_seen_at INTEGER NOT NULL,
      resurrect_count INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_mcp_sessions_last_seen ON mcp_sessions(last_seen_at);
    CREATE INDEX IF NOT EXISTS idx_mcp_sessions_client ON mcp_sessions(client_id);
  `);

  const SESSION_IDLE_TTL_MS = deps.sessionIdleTtlMs ?? 30 * 60 * 1000; // 30 menit idle -> ditutup reaper
  const MAX_SESSIONS = 100;
  const MAX_PERSISTED_SESSIONS = 500;
  const DB_TOUCH_THROTTLE_MS = 10_000;

  interface McpSession {
    transport: StreamableHTTPServerTransport;
    server: Server;
    clientId: string;
    lastSeen: number;
    lastDbSync: number;
  }

  interface PersistedMcpSessionRow {
    session_id: string;
    client_id: string;
    protocol_version: string;
    client_info_json: string | null;
    capabilities_json: string | null;
    created_at: number;
    last_seen_at: number;
    resurrect_count: number;
  }

  const mcpSessions = new Map<string, McpSession>();
  const resurrectInFlight = new Map<string, Promise<McpSession | null>>();

  const persistNewSession = (
    sessionId: string,
    clientId: string,
    meta: { protocolVersion: string; clientInfo: unknown; capabilities: unknown }
  ) => {
    const now = Date.now();
    try {
      db.prepare(
        `INSERT INTO mcp_sessions (
           session_id, client_id, protocol_version, client_info_json,
           capabilities_json, created_at, last_seen_at, resurrect_count
         ) VALUES (?, ?, ?, ?, ?, ?, ?, 0)
         ON CONFLICT(session_id) DO UPDATE SET
           last_seen_at = excluded.last_seen_at`
      ).run(
        sessionId,
        clientId,
        meta.protocolVersion,
        meta.clientInfo !== null ? JSON.stringify(meta.clientInfo) : null,
        JSON.stringify(meta.capabilities ?? {}),
        now,
        now
      );
      // Enforce bounded store cap: evict oldest sessions beyond MAX_PERSISTED_SESSIONS
      db.prepare(
        `DELETE FROM mcp_sessions WHERE session_id IN (
           SELECT session_id FROM mcp_sessions
           ORDER BY last_seen_at DESC
           LIMIT -1 OFFSET ?
         )`
      ).run(MAX_PERSISTED_SESSIONS);
    } catch {
      // Persistence failure must not break live session initialization
    }
  };

  const deletePersistedSession = (sessionId: string) => {
    try {
      db.prepare('DELETE FROM mcp_sessions WHERE session_id = ?').run(sessionId);
    } catch {
      // abaikan
    }
  };

  const touchMcp = (id: string) => {
    const s = mcpSessions.get(id);
    if (!s) return;
    const now = Date.now();
    s.lastSeen = now;
    if (now - s.lastDbSync >= DB_TOUCH_THROTTLE_MS) {
      s.lastDbSync = now;
      try {
        db.prepare('UPDATE mcp_sessions SET last_seen_at = ? WHERE session_id = ?').run(now, id);
      } catch {
        // abaikan
      }
    }
  };

  const dropMcpSession = async (
    sessionId: string,
    options: { purgeStore?: boolean } = { purgeStore: true }
  ) => {
    const session = mcpSessions.get(sessionId);
    mcpSessions.delete(sessionId);
    if (options.purgeStore !== false) {
      deletePersistedSession(sessionId);
    }
    if (!session) return;
    try {
      await session.server.close();
    } catch {
      // abaikan
    }
  };

  // Idle reaper: tutup session yang tidak aktif > SESSION_IDLE_TTL_MS (memori + store).
  const sessionReaper = setInterval(() => {
    const cutoff = Date.now() - SESSION_IDLE_TTL_MS;
    for (const [id, s] of mcpSessions) {
      if (s.lastSeen < cutoff) void dropMcpSession(id, { purgeStore: true });
    }
    try {
      db.prepare('DELETE FROM mcp_sessions WHERE last_seen_at < ?').run(cutoff);
    } catch {
      // abaikan
    }
    for (const [id, s] of sseSessions) {
      if (s.lastSeen < cutoff) void dropSseSession(id);
    }
  }, 5 * 60 * 1000);
  sessionReaper.unref();

  // Shutdown (PM2 restart / SIGTERM): close in-memory transports/servers
  // WITHOUT deleting persisted `mcp_sessions` rows (FR-408 / H12).
  app.addHook('onClose', async () => {
    clearInterval(sessionReaper);
    await Promise.allSettled([
      ...[...mcpSessions.keys()].map((id) => dropMcpSession(id, { purgeStore: false })),
      ...[...sseSessions.keys()].map((id) => dropSseSession(id)),
    ]);
  });

  const writeRawJson = (
    reply: FastifyReply,
    statusCode: number,
    payload: Record<string, unknown>
  ) => {
    reply.raw.writeHead(statusCode, { 'content-type': 'application/json' });
    reply.raw.end(JSON.stringify(payload));
    return reply;
  };

  const writeSessionNotFound = (reply: FastifyReply) =>
    writeRawJson(reply, 404, {
      jsonrpc: '2.0',
      error: { code: -32001, message: 'Session not found' },
      id: null,
    });

  /**
   * Layer 2 (E4): Transparently resurrect a persisted Streamable HTTP session
   * after daemon restart using public SDK APIs (replay initialize + initialized).
   * Single-flight per sessionId; returns null on any failure (caller -> 404).
   */
  const resurrectSession = (
    sessionId: string,
    client: AuthenticatedClient
  ): Promise<McpSession | null> => {
    const existing = mcpSessions.get(sessionId);
    if (existing) {
      return Promise.resolve(existing.clientId === client.id ? existing : null);
    }
    const inflight = resurrectInFlight.get(sessionId);
    if (inflight) {
      return inflight.then((s) => (s && s.clientId === client.id ? s : null));
    }

    const task = (async (): Promise<McpSession | null> => {
      let row: PersistedMcpSessionRow | undefined;
      try {
        row = db
          .prepare('SELECT * FROM mcp_sessions WHERE session_id = ?')
          .get(sessionId) as PersistedMcpSessionRow | undefined;
      } catch {
        return null;
      }
      if (!row) return null;

      // Cross-identity check: never leak or touch another client's session
      if (row.client_id !== client.id) return null;

      // Idle TTL check: expired persisted session -> purge and return 404
      const now = Date.now();
      if (now - row.last_seen_at > SESSION_IDLE_TTL_MS) {
        deletePersistedSession(sessionId);
        return null;
      }

      if (mcpSessions.size >= MAX_SESSIONS) {
        return null;
      }

      let clientInfo: unknown = { name: 'omnigate-resurrected-client', version: '0.1.0' };
      let capabilities: unknown = {};
      try {
        if (row.client_info_json) clientInfo = JSON.parse(row.client_info_json);
      } catch {
        // fallback default clientInfo
      }
      try {
        if (row.capabilities_json) capabilities = JSON.parse(row.capabilities_json);
      } catch {
        // fallback empty capabilities
      }
      const protocolVersion = row.protocol_version || '2025-03-26';

      const sessionRef: { current?: string } = { current: sessionId };
      let server: Server | undefined;
      const transport = new StreamableHTTPServerTransport({
        sessionIdGenerator: () => sessionId,
        onsessioninitialized: (id) => {
          sessionRef.current = id;
        },
        onsessionclosed: (id) => {
          void dropMcpSession(id, { purgeStore: true });
        },
      });

      try {
        // Fresh server bound to LIVE authenticated client (permissions & grants re-evaluated per call)
        server = createMcpServer(client, sessionRef);
        await server.connect(transport);

        const synthHeaders = {
          accept: 'application/json, text/event-stream',
          'content-type': 'application/json',
          host: '127.0.0.1',
        };

        const initRes = await dispatchSyntheticMcpPost(transport, synthHeaders, {
          jsonrpc: '2.0',
          id: 'omnigate-resurrect-init',
          method: 'initialize',
          params: {
            protocolVersion,
            capabilities,
            clientInfo,
          },
        });
        if (initRes.statusCode !== 200 || transport.sessionId !== sessionId) {
          throw new Error(`Synthetic initialize failed (status=${initRes.statusCode})`);
        }

        const notifRes = await dispatchSyntheticMcpPost(
          transport,
          {
            ...synthHeaders,
            'mcp-session-id': sessionId,
            'mcp-protocol-version': protocolVersion,
          },
          {
            jsonrpc: '2.0',
            method: 'notifications/initialized',
          }
        );
        if (notifRes.statusCode !== 202 && notifRes.statusCode !== 200) {
          throw new Error(`Synthetic initialized notification failed (status=${notifRes.statusCode})`);
        }

        const ts = Date.now();
        const resurrected: McpSession = {
          transport,
          server,
          clientId: client.id,
          lastSeen: ts,
          lastDbSync: ts,
        };
        mcpSessions.set(sessionId, resurrected);

        try {
          db.prepare(
            `UPDATE mcp_sessions
             SET last_seen_at = ?, resurrect_count = resurrect_count + 1
             WHERE session_id = ?`
          ).run(ts, sessionId);
        } catch {
          // abaikan
        }

        return resurrected;
      } catch {
        try {
          await server?.close();
        } catch {
          // abaikan
        }
        try {
          await transport.close();
        } catch {
          // abaikan
        }
        return null;
      }
    })().finally(() => {
      resurrectInFlight.delete(sessionId);
    });

    resurrectInFlight.set(sessionId, task);
    return task;
  };

  const handleMcp = async (request: FastifyRequest, reply: FastifyReply) => {
    const client = request.omnigateClient;
    if (!client) {
      return writeRawJson(reply, 401, {
        error: 'E_UNAUTHORIZED',
        message: 'Missing or invalid bearer token.',
      });
    }

    const rawSessionHeader = request.headers['mcp-session-id'];
    const sessionId =
      typeof rawSessionHeader === 'string' && rawSessionHeader.trim().length > 0
        ? rawSessionHeader.trim()
        : undefined;

    let session = sessionId ? mcpSessions.get(sessionId) : undefined;

    if (session) {
      // Bound identity check on live in-memory session (FR-404)
      if (session.clientId !== client.id) {
        return writeSessionNotFound(reply);
      }
      touchMcp(sessionId!);
      await session.transport.handleRequest(request.raw, reply.raw, request.body);
      return reply;
    }

    if (sessionId) {
      // Header mcp-session-id supplied, not in memory: try Layer 2 resurrection
      if (mcpSessions.size >= MAX_SESSIONS) {
        return writeRawJson(reply, 503, {
          error: 'E_SESSION_LIMIT',
          message: 'Too many active MCP sessions.',
        });
      }
      const resurrected = await resurrectSession(sessionId, client);
      if (!resurrected) {
        // Layer 1 fallback: spec-compliant 404 Session not found (FR-401, FR-406)
        return writeSessionNotFound(reply);
      }
      touchMcp(sessionId);
      await resurrected.transport.handleRequest(request.raw, reply.raw, request.body);
      return reply;
    }

    // No mcp-session-id header: only POST initialize may create a new session (FR-401)
    const initMeta = isInitializePayload(request.body);
    if (request.method !== 'POST' || !initMeta.isInit) {
      return writeRawJson(reply, 400, {
        jsonrpc: '2.0',
        error: { code: -32000, message: 'Bad Request: Mcp-Session-Id header is required' },
        id: null,
      });
    }

    // Max-session cap: tolak inisiasi baru bila sudah penuh.
    if (mcpSessions.size >= MAX_SESSIONS) {
      return writeRawJson(reply, 503, {
        error: 'E_SESSION_LIMIT',
        message: 'Too many active MCP sessions.',
      });
    }

    const sessionRef: { current?: string } = {};
    let server: Server | undefined;
    const transport = new StreamableHTTPServerTransport({
      sessionIdGenerator: () => randomUUID(),
      onsessioninitialized: (id) => {
        sessionRef.current = id;
        const now = Date.now();
        if (server) {
          mcpSessions.set(id, {
            transport,
            server,
            clientId: client.id,
            lastSeen: now,
            lastDbSync: now,
          });
        }
        persistNewSession(id, client.id, initMeta);
      },
      onsessionclosed: (id) => {
        void dropMcpSession(id, { purgeStore: true });
      },
    });
    server = createMcpServer(client, sessionRef);
    await server.connect(transport);
    await transport.handleRequest(request.raw, reply.raw, request.body);
    // Request gagal sebelum session id terbentuk -> tutup transport & server yatim.
    if (!transport.sessionId) {
      mcpSessions.delete(sessionRef.current ?? '');
      try {
        await server.close();
      } catch {
        // abaikan
      }
      try {
        await transport.close();
      } catch {
        // abaikan
      }
    }
    return reply;
  };

  // Fastify needs raw req/res; hijack so Fastify doesn't try to send a reply.
  const rawHandler = (fn: (req: FastifyRequest, reply: FastifyReply) => Promise<unknown>) =>
    async (request: FastifyRequest, reply: FastifyReply) => {
      reply.hijack();
      await fn(request, reply);
    };

  app.route({ method: ['POST', 'GET', 'DELETE'], url: '/mcp',
    preHandler: requirePermission(['AGENT', 'ADMIN'], bearerChallenge),
    handler: rawHandler(handleMcp) });

  // Legacy SSE transport (spec keeps /sse for older clients).
  interface SseSession {
    transport: SSEServerTransport;
    server: Server;
    lastSeen: number;
  }
  const sseSessions = new Map<string, SseSession>();

  const dropSseSession = async (sessionId: string) => {
    const session = sseSessions.get(sessionId);
    if (!session) return;
    sseSessions.delete(sessionId);
    try {
      await session.transport.close();
    } catch {
      // abaikan
    }
    try {
      await session.server.close();
    } catch {
      // abaikan
    }
  };

  app.get('/sse', { preHandler: requirePermission(['AGENT', 'ADMIN'], bearerChallenge) }, async (request, reply) => {
    if (sseSessions.size >= MAX_SESSIONS) {
      return reply.code(503).send({ error: 'E_SESSION_LIMIT', message: 'Too many active SSE sessions.' });
    }
    reply.hijack();
    const sessionRef: { current?: string } = {};
    const transport = new SSEServerTransport('/sse/messages', reply.raw);
    sessionRef.current = transport.sessionId;
    const server = createMcpServer(request.omnigateClient, sessionRef);
    sseSessions.set(transport.sessionId, { transport, server, lastSeen: Date.now() });
    transport.onclose = () => {
      void dropSseSession(transport.sessionId);
    };
    await server.connect(transport);
  });

  app.post('/sse/messages', { preHandler: requirePermission(['AGENT', 'ADMIN'], bearerChallenge) }, async (request, reply) => {
    const sessionId = (request.query as Record<string, string>).sessionId;
    const session = sessionId ? sseSessions.get(sessionId) : undefined;
    if (!session) {
      return reply.code(404).send({ error: 'E_SESSION_NOT_FOUND' });
    }
    session.lastSeen = Date.now();
    await session.transport.handlePostMessage(request.raw, reply.raw, request.body);
    return reply;
  });

  // --- Admin endpoints (ADMIN permission only) -----------------------------

  const adminGuard = requirePermission(['ADMIN']);

  // H-FIX (FR-010): klien OAuth ('oauth:*') adalah admin terbatas —
  // mutasi upstream server dilarang untuk mencegah confused-deputy eksfiltrasi.
  const denyOAuthServerMutation = (request: FastifyRequest, reply: FastifyReply) => {
    const client = request.omnigateClient;
    if (client && isOAuthClient(client)) {
      return reply.code(403).send({
        error: 'E_PERMISSION_DENIED',
        message: 'OAuth clients cannot mutate upstream server configurations.',
      });
    }
    return null;
  };

  app.get('/admin/tools', { preHandler: adminGuard }, async (request) => {
    const q = request.query as Record<string, string>;
    const status = q.status;
    const rows = status
      ? db.prepare('SELECT * FROM tools WHERE status = ? ORDER BY updated_at DESC').all(status)
      : db.prepare('SELECT * FROM tools ORDER BY updated_at DESC LIMIT 500').all();
    return { tools: rows };
  });

  app.post('/admin/tools/:id/approve', { preHandler: adminGuard }, async (request, reply) => {
    const { id } = request.params as { id: string };
    const body = (request.body ?? {}) as { tier?: number };
    try {
      gateway.approveTool(id, body.tier !== undefined ? (body.tier as ToolTier) : undefined);
      return { ok: true, tool_id: id, status: 'ACTIVE' };
    } catch (err) {
      return reply.code(404).send({ error: 'E_TOOL_NOT_FOUND', message: (err as Error).message });
    }
  });

  app.post('/admin/tools/:id/reject', { preHandler: adminGuard }, async (request, reply) => {
    const { id } = request.params as { id: string };
    const res = db
      .prepare("UPDATE tools SET status = 'REJECTED', is_enabled = 0, pending_hash = NULL, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
      .run(id);
    if (res.changes === 0) {
      return reply.code(404).send({ error: 'E_TOOL_NOT_FOUND' });
    }
    gateway.reloadIndex();
    return { ok: true, tool_id: id, status: 'REJECTED' };
  });

  app.get('/admin/servers', { preHandler: adminGuard }, async () => {
    const rows = db.prepare('SELECT * FROM servers ORDER BY display_name').all();
    return { servers: rows };
  });

  app.post('/admin/servers/:id/enable', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthServerMutation(request, reply);
    if (denied) return denied;
    const { id } = request.params as { id: string };
    if (deps.serverRuntime) {
      try {
        return await deps.serverRuntime.enable(id);
      } catch (err) {
        return reply.code(404).send({ error: 'E_SERVER_ENABLE_FAILED', message: (err as Error).message });
      }
    }
    const res = db
      .prepare("UPDATE servers SET status = 'ACTIVE', updated_at = CURRENT_TIMESTAMP WHERE id = ?")
      .run(id);
    if (res.changes === 0) {
      return reply.code(404).send({ error: 'E_SERVER_NOT_FOUND' });
    }
    return { ok: true, server_id: id, status: 'ACTIVE' };
  });

  app.post('/admin/servers/:id/disable', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthServerMutation(request, reply);
    if (denied) return denied;
    const { id } = request.params as { id: string };
    if (deps.serverRuntime) {
      try {
        return await deps.serverRuntime.disable(id);
      } catch (err) {
        return reply.code(404).send({ error: 'E_SERVER_DISABLE_FAILED', message: (err as Error).message });
      }
    }
    const res = db
      .prepare("UPDATE servers SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE id = ?")
      .run(id);
    if (res.changes === 0) {
      return reply.code(404).send({ error: 'E_SERVER_NOT_FOUND' });
    }
    return { ok: true, server_id: id, status: 'DISABLED' };
  });

  // --- Server CRUD (runtime-managed; persist ke ~/.omnigate/servers.yaml) --

  const requireRuntime = (reply: FastifyReply) => {
    if (!deps.serverRuntime) {
      reply.code(503).send({ error: 'E_SERVER_MGMT_UNAVAILABLE', message: 'Server runtime is not enabled on this transport.' });
      return null;
    }
    return deps.serverRuntime;
  };

  app.post('/admin/servers', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthServerMutation(request, reply);
    if (denied) return denied;
    const runtime = requireRuntime(reply);
    if (!runtime) return reply;
    const body = (request.body ?? {}) as Record<string, unknown>;
    try {
      return await runtime.add(body);
    } catch (err) {
      return reply.code(400).send({ error: 'E_SERVER_ADD_FAILED', message: (err as Error).message });
    }
  });

  app.patch('/admin/servers/:id', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthServerMutation(request, reply);
    if (denied) return denied;
    const runtime = requireRuntime(reply);
    if (!runtime) return reply;
    const { id } = request.params as { id: string };
    const body = (request.body ?? {}) as Record<string, unknown>;
    try {
      return await runtime.update(id, body);
    } catch (err) {
      const msg = (err as Error).message;
      return reply.code(msg.includes('NOT_FOUND') ? 404 : 400).send({ error: 'E_SERVER_UPDATE_FAILED', message: msg });
    }
  });

  app.delete('/admin/servers/:id', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthServerMutation(request, reply);
    if (denied) return denied;
    const runtime = requireRuntime(reply);
    if (!runtime) return reply;
    const { id } = request.params as { id: string };
    try {
      return await runtime.remove(id);
    } catch (err) {
      return reply.code(400).send({ error: 'E_SERVER_REMOVE_FAILED', message: (err as Error).message });
    }
  });

  app.get('/admin/servers/history', { preHandler: adminGuard }, async (request, reply) => {
    const runtime = requireRuntime(reply);
    if (!runtime) return reply;
    return { history: runtime.history() };
  });

  app.post('/admin/servers/rollback', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthServerMutation(request, reply);
    if (denied) return denied;
    const runtime = requireRuntime(reply);
    if (!runtime) return reply;
    const body = (request.body ?? {}) as { snapshot?: string };
    if (!body.snapshot) {
      return reply.code(400).send({ error: 'E_SNAPSHOT_REQUIRED', message: 'Body wajib { "snapshot": "<file>.yaml" }.' });
    }
    try {
      return await runtime.rollback(body.snapshot);
    } catch (err) {
      return reply.code(400).send({ error: 'E_ROLLBACK_FAILED', message: (err as Error).message });
    }
  });

  // --- Tier-2 approvals & client grants (schema v8) -------------------------

  app.get('/admin/approvals', { preHandler: adminGuard }, async (request, reply) => {
    const q = request.query as Record<string, string>;
    try {
      return { approvals: gateway.listTier2Approvals(q.status || undefined) };
    } catch (err) {
      return reply.code(400).send({ error: 'E_INVALID_APPROVAL_STATUS', message: (err as Error).message });
    }
  });

  const decideApproval = (decision: 'APPROVED' | 'REJECTED') =>
    async (request: FastifyRequest, reply: FastifyReply) => {
      const { id } = request.params as { id: string };
      const client = request.omnigateClient!;
      // Klien OAuth = admin terbatas: approval destructive hanya boleh
      // diputuskan admin token asli — mencegah self-approval eskalasi.
      if (isOAuthClient(client)) {
        return reply.code(403).send({
          error: 'E_PERMISSION_DENIED',
          message: 'OAuth clients cannot decide destructive approvals.',
        });
      }
      const exists = db.prepare('SELECT 1 FROM pending_approvals WHERE id = ?').get(id);
      if (!exists) {
        return reply.code(404).send({ error: 'E_APPROVAL_NOT_FOUND', message: `Approval '${id}' tidak ditemukan.` });
      }
      const ok = gateway.decideTier2Approval(id, decision, client.id);
      if (!ok) {
        return reply.code(400).send({
          error: 'E_APPROVAL_NOT_PENDING',
          message: 'Approval sudah diputuskan atau kedaluwarsa.',
        });
      }
      return { ok: true, approval_id: id, status: decision };
    };

  app.post('/admin/approvals/:id/approve', { preHandler: adminGuard }, decideApproval('APPROVED'));
  app.post('/admin/approvals/:id/reject', { preHandler: adminGuard }, decideApproval('REJECTED'));

  app.get('/admin/grants', { preHandler: adminGuard }, async (request) => {
    const q = request.query as Record<string, string>;
    return { grants: gateway.listClientGrants(q.client_id || undefined) };
  });

  // Mutasi client_grants = guardrail itu sendiri: klien OAuth (admin
  // terbatas) tidak boleh mengubahnya — kalau tidak mereka bisa
  // menonaktifkan pembatasan tier-nya sendiri (self-elevation).
  const denyOAuthGrantMutation = (request: FastifyRequest, reply: FastifyReply) => {
    const client = request.omnigateClient;
    if (client && isOAuthClient(client)) {
      return reply.code(403).send({
        error: 'E_PERMISSION_DENIED',
        message: 'OAuth clients cannot modify client_grants.',
      });
    }
    return null;
  };

  app.post('/admin/grants', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthGrantMutation(request, reply);
    if (denied) return denied;
    const body = (request.body ?? {}) as {
      client_id?: string;
      server_pattern?: string;
      max_tier?: number;
    };
    if (!body.client_id || !body.server_pattern || body.max_tier === undefined) {
      return reply.code(400).send({
        error: 'E_INVALID_GRANT',
        message: 'Body wajib { client_id, server_pattern, max_tier }.',
      });
    }
    try {
      gateway.upsertClientGrant(body.client_id, body.server_pattern, body.max_tier);
    } catch (err) {
      return reply.code(400).send({ error: 'E_INVALID_GRANT', message: (err as Error).message });
    }
    return {
      ok: true,
      client_id: body.client_id,
      server_pattern: body.server_pattern,
      max_tier: body.max_tier,
    };
  });

  // client_grants di-key (client_id, server_pattern) — `:id` di route ini
  // adalah PK row `client_grants.id` yang diekspos listClientGrants().
  app.delete('/admin/grants/:id', { preHandler: adminGuard }, async (request, reply) => {
    const denied = denyOAuthGrantMutation(request, reply);
    if (denied) return denied;
    const { id } = request.params as { id: string };
    const row = db
      .prepare('SELECT client_id, server_pattern FROM client_grants WHERE id = ?')
      .get(id) as { client_id: string; server_pattern: string } | undefined;
    if (!row) {
      return reply.code(404).send({ error: 'E_GRANT_NOT_FOUND', message: `Grant '${id}' tidak ditemukan.` });
    }
    gateway.removeClientGrant(row.client_id, row.server_pattern);
    return { ok: true, grant_id: id };
  });

  // --- Dashboard web UI (GET / + /login + /dashboard/api/*, session admin) --

  registerDashboardRoutes(app, {
    db,
    version: deps.version,
    publicUrl: deps.publicUrl,
    protocol: deps.tls ? 'https' : 'http',
    gateway,
    // Hitungan live sesi MCP aktif (Streamable HTTP + legacy SSE) untuk
    // counter `mcp_sessions` di dashboard overview.
    mcpSessionCount: () => mcpSessions.size + sseSessions.size,
  });

  return app;
}

export interface RunningTransport {
  app: FastifyInstance;
  host: string;
  port: number;
  protocol: 'http' | 'https';
  publicUrl?: string;
  close: () => Promise<void>;
}

export async function startHttpTransport(
  deps: HttpTransportDeps & { port?: number }
): Promise<RunningTransport> {
  const port = deps.port ?? DEFAULT_PORT;
  const host = deps.host ?? DEFAULT_HOST;
  const app = buildHttpTransportServer(deps);
  await app.listen({ host, port });
  return {
    app,
    host,
    port,
    protocol: deps.tls ? 'https' : 'http',
    publicUrl: deps.publicUrl,
    close: () => app.close(),
  };
}
