/**
 * OmniGate HTTP Transport (Fastify) — Skeleton
 * ============================================================
 * SPEC (from docs/TECH_STACK_FINAL.md §transport):
 *
 * - Bind: loopback ONLY (`127.0.0.1:8640`, `::1` optional). Never 0.0.0.0.
 * - Agent endpoints: `POST|GET|DELETE /mcp` (Streamable HTTP, meta-tools
 *   only — see src/mcp/server.ts) and legacy `GET /sse` + `POST /sse/messages`.
 * - Admin endpoints: `/admin/*` require a `client_tokens` row whose
 *   `permissions` includes `ADMIN`.
 * - Auth: `Authorization: Bearer <token>`; token stored as SHA-256 hex in
 *   `client_tokens.token_hash`. Permissions `AGENT` (default) or `ADMIN`.
 * - Anti-DNS-rebinding / Cross-Site Hijacking: every request must pass
 *   Host validation (Host must be a loopback authority) and, when an
 *   `Origin` header is present, it must be a loopback origin (or `null`).
 *
 * STATUS: skeleton — session lifecycle for StreamableHTTP/SSE transports is
 * minimal (per-session transport map, no idle reaper yet). Admin endpoints
 * are functional against better-sqlite3 directly.
 * ============================================================
 */

import Fastify, { FastifyInstance, FastifyRequest, FastifyReply } from 'fastify';
import crypto from 'node:crypto';
import { randomUUID } from 'node:crypto';
import type Database from 'better-sqlite3';
import { StreamableHTTPServerTransport } from '@modelcontextprotocol/sdk/server/streamableHttp.js';
import { SSEServerTransport } from '@modelcontextprotocol/sdk/server/sse.js';
import type { Server } from '@modelcontextprotocol/sdk/server/index.js';
import type { GatewayCore } from '../core/gateway.js';
import type { ToolTier } from '../core/security.js';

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
   */
  createMcpServer: () => Server;
  host?: string;
  port?: number;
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

export function isAllowedHost(hostHeader: string | undefined): boolean {
  if (!hostHeader) return false;
  return LOOPBACK_HOSTNAMES.has(hostWithoutPort(hostHeader).toLowerCase());
}

export function isAllowedOrigin(origin: string | undefined): boolean {
  // Absent Origin = non-browser client (curl, MCP SDK) → allowed.
  if (origin === undefined) return true;
  // "null" origin (sandboxed iframe / redirect) → reject for safety? Spec:
  // treat as suspicious for state-changing endpoints; we reject outright
  // because loopback services gain nothing from opaque origins.
  if (origin === 'null') return false;
  try {
    const url = new URL(origin);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return false;
    return LOOPBACK_HOSTNAMES.has(url.hostname.toLowerCase());
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------------------
// Bearer token auth against client_tokens
// ---------------------------------------------------------------------------

function hashToken(token: string): string {
  return crypto.createHash('sha256').update(token, 'utf8').digest('hex');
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

  if (!row) return null;

  db.prepare('UPDATE client_tokens SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?').run(row.id);

  const permissions = row.permissions
    .split(/[\s,]+/)
    .map((p) => p.trim().toUpperCase())
    .filter((p): p is Permission => p === 'AGENT' || p === 'ADMIN');

  return {
    id: row.id,
    clientName: row.client_name,
    permissions: permissions.length ? permissions : ['AGENT'],
  };
}

function requirePermission(...allowed: Permission[]) {
  return async (request: FastifyRequest, reply: FastifyReply) => {
    const client = request.omnigateClient;
    if (!client) {
      return reply.code(401).send({ error: 'E_UNAUTHORIZED', message: 'Missing or invalid bearer token.' });
    }
    if (!client.permissions.some((p) => allowed.includes(p))) {
      return reply.code(403).send({ error: 'E_FORBIDDEN', message: `Requires permission: ${allowed.join('|')}` });
    }
  };
}

// ---------------------------------------------------------------------------
// Server builder
// ---------------------------------------------------------------------------

export function buildHttpTransportServer(deps: HttpTransportDeps): FastifyInstance {
  const { db, gateway, createMcpServer } = deps;
  const app = Fastify({ logger: false, bodyLimit: 4 * 1024 * 1024 });

  // --- Global guards -------------------------------------------------------

  app.addHook('onRequest', async (request, reply) => {
    // Host validation — anti DNS rebinding. Applies to EVERY route.
    const host = request.headers.host;
    if (!isAllowedHost(host)) {
      return reply.code(403).send({
        error: 'E_DNS_REBINDING',
        message: `Host '${host ?? ''}' is not a loopback authority.`,
      });
    }
    // Origin validation — anti cross-site hijacking from browsers.
    const origin = request.headers.origin;
    if (!isAllowedOrigin(origin)) {
      return reply.code(403).send({
        error: 'E_BAD_ORIGIN',
        message: `Origin '${origin}' is not a loopback origin.`,
      });
    }
  });

  app.addHook('preHandler', async (request, reply) => {
    request.omnigateClient =
      authenticateRequest(db, request.headers.authorization) ?? undefined;
  });

  // --- Health (unauthenticated, loopback only by bind anyway) --------------

  app.get('/health', async () => ({ status: 'ok', service: 'omnigate', port: deps.port ?? DEFAULT_PORT }));

  // --- Agent endpoints -----------------------------------------------------

  // Streamable HTTP session map: sessionId -> { transport, server }
  // TODO(skeleton): idle-session reaper, max-session cap, transport cleanup on DELETE.
  const mcpSessions = new Map<
    string,
    { transport: StreamableHTTPServerTransport; server: Server }
  >();

  const handleMcp = async (request: FastifyRequest, reply: FastifyReply) => {
    const sessionId = request.headers['mcp-session-id'] as string | undefined;
    let session = sessionId ? mcpSessions.get(sessionId) : undefined;

    if (!session) {
      const transport = new StreamableHTTPServerTransport({
        sessionIdGenerator: () => randomUUID(),
        onsessioninitialized: (id) => {
          mcpSessions.set(id, { transport, server });
        },
      });
      const server = createMcpServer();
      await server.connect(transport);
      session = { transport, server };
      // Stateless-ish fallback for requests without session header: handled
      // below via transport.handleRequest which manages its own lifecycle.
      const handled = await transport.handleRequest(request.raw, reply.raw, request.body);
      void handled;
      return reply;
    }

    await session.transport.handleRequest(request.raw, reply.raw, request.body);
    return reply;
  };

  // Fastify needs raw req/res; hijack so Fastify doesn't try to send a reply.
  const rawHandler = (fn: (req: FastifyRequest, reply: FastifyReply) => Promise<unknown>) =>
    async (request: FastifyRequest, reply: FastifyReply) => {
      reply.hijack();
      await fn(request, reply);
    };

  app.route({ method: ['POST', 'GET', 'DELETE'], url: '/mcp',
    preHandler: requirePermission('AGENT', 'ADMIN'),
    handler: rawHandler(handleMcp) });

  // Legacy SSE transport (spec keeps /sse for older clients).
  const sseSessions = new Map<string, { transport: SSEServerTransport; server: Server }>();

  app.get('/sse', { preHandler: requirePermission('AGENT', 'ADMIN') }, async (request, reply) => {
    reply.hijack();
    const server = createMcpServer();
    const transport = new SSEServerTransport('/sse/messages', reply.raw);
    sseSessions.set(transport.sessionId, { transport, server });
    await server.connect(transport);
  });

  app.post('/sse/messages', { preHandler: requirePermission('AGENT', 'ADMIN') }, async (request, reply) => {
    const sessionId = (request.query as Record<string, string>).sessionId;
    const session = sessionId ? sseSessions.get(sessionId) : undefined;
    if (!session) {
      return reply.code(404).send({ error: 'E_SESSION_NOT_FOUND' });
    }
    await session.transport.handlePostMessage(request.raw, reply.raw, request.body);
    return reply;
  });

  // --- Admin endpoints (ADMIN permission only) -----------------------------

  const adminGuard = requirePermission('ADMIN');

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

  const setServerStatus = (status: 'ACTIVE' | 'DISABLED') =>
    async (request: FastifyRequest, reply: FastifyReply) => {
      const { id } = request.params as { id: string };
      const res = db
        .prepare('UPDATE servers SET status = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?')
        .run(status, id);
      if (res.changes === 0) {
        return reply.code(404).send({ error: 'E_SERVER_NOT_FOUND' });
      }
      return { ok: true, server_id: id, status };
    };

  app.post('/admin/servers/:id/enable', { preHandler: adminGuard }, setServerStatus('ACTIVE'));
  app.post('/admin/servers/:id/disable', { preHandler: adminGuard }, setServerStatus('DISABLED'));

  return app;
}

export interface RunningTransport {
  app: FastifyInstance;
  port: number;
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
    port,
    close: () => app.close(),
  };
}
