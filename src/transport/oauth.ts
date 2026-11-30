/**
 * OmniGate OAuth 2.0 Authorization Server (RFC 6749 / 7636 / 7591)
 * ==================================================================
 * Endpoint:
 *  - GET  /.well-known/oauth-authorization-server
 *  - GET  /.well-known/openid-configuration   (alias metadata)
 *  - GET  /.well-known/oauth-protected-resource[/mcp]  (RFC 9728)
 *  - POST /register                            (Dynamic Client Registration —
 *                                               DEFAULT OFF; aktif hanya via
 *                                               OMNIGATE_OAUTH_DCR=true,
 *                                               opsional token/session admin)
 *  - GET  /authorize                           (wajib sesi dashboard admin ->
 *                                               consent page + CSRF token;
 *                                               PKCE S256 wajib)
 *  - POST /authorize                           (consent decision approve/deny)
 *  - POST /token                               (authorization_code,
 *                                               client_credentials,
 *                                               refresh_token)
 *
 * Access token OAuth disimpan sebagai hash SHA-256 di tabel `oauth_tokens`
 * (kind='access', expires_at) dan diverifikasi oleh `authenticateRequest`
 * di http.ts — token plaintext tidak pernah ditulis ke log/DB.
 *
 * KEAMANAN (P0-2):
 *  - DCR default nonaktif (fail-closed).
 *  - /authorize tidak lagi auto-approve: butuh consent eksplisit admin
 *    (sesi dashboard) + token CSRF sekali-pakai.
 *  - PKCE wajib code_challenge + S256 ('plain' ditolak).
 *  - redirect_uri http: hanya loopback; static env client opsional dibatasi
 *    prefix via OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES.
 * ==================================================================
 */

import crypto from 'node:crypto';
import type { FastifyInstance, FastifyRequest, FastifyReply } from 'fastify';
import type Database from 'better-sqlite3';
import { getDashboardSession } from './dashboard.js';

export interface OAuthRouteDeps {
  db: Database.Database;
  /** Issuer publik, mis. https://aimcp.biezz.my.id (tanpa trailing slash). */
  issuer: string;
}

const ACCESS_TOKEN_TTL_MS = 60 * 60 * 1000; // 3600s
const REFRESH_TOKEN_TTL_MS = 30 * 24 * 60 * 60 * 1000; // 30 hari
const AUTH_CODE_TTL_MS = 5 * 60 * 1000; // 5 menit

function sha256Hex(input: string): string {
  return crypto.createHash('sha256').update(input, 'utf8').digest('hex');
}

function randomToken(prefix: string): string {
  return `${prefix}${crypto.randomBytes(32).toString('base64url')}`;
}

function pkceS256(verifier: string): string {
  return crypto.createHash('sha256').update(verifier, 'utf8').digest('base64url');
}

function timingSafeEqualStr(a: string, b: string): boolean {
  const ba = Buffer.from(a, 'utf8');
  const bb = Buffer.from(b, 'utf8');
  if (ba.length !== bb.length) return false;
  return crypto.timingSafeEqual(ba, bb);
}

// ---------------------------------------------------------------------------
// redirect_uri hardening
// ---------------------------------------------------------------------------

/**
 * Skema http: hanya boleh ke loopback (localhost / 127.0.0.1 / ::1 /
 * *.localhost). https: dan custom scheme (app://, dst) tetap diizinkan —
 * validasi skema formal tetap dilakukan pemanggil.
 */
export function isAllowedRedirectUri(uri: string): boolean {
  let u: URL;
  try {
    u = new URL(uri);
  } catch {
    return false;
  }
  if (u.protocol !== 'http:') return true;
  const h = u.hostname.toLowerCase();
  return (
    h === 'localhost' ||
    h === '127.0.0.1' ||
    h === '[::1]' ||
    h === '::1' ||
    h.endsWith('.localhost')
  );
}

/**
 * Prefix redirect_uri yang diizinkan untuk static env client
 * (OMNIGATE_OAUTH_CLIENTS). Dibaca tiap request agar perubahan env di
 * test/runtime langsung efektif. Kosong = tanpa batas prefix tambahan
 * (http non-loopback tetap ditolak isAllowedRedirectUri).
 */
function staticRedirectPrefixes(): string[] {
  return (process.env.OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES ?? '')
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
}

// ---------------------------------------------------------------------------
// Client registry: tabel oauth_clients + static clients dari env
// OMNIGATE_OAUTH_CLIENTS="id:secret,id2:secret2"
// ---------------------------------------------------------------------------

interface OAuthClient {
  clientId: string;
  clientName: string;
  /** sha256 hex dari secret; null = public client (PKCE only). */
  secretHash: string | null;
  /** null = terima redirect_uri apa pun (hanya untuk static env client). */
  redirectUris: string[] | null;
  grantTypes: string[];
  tokenEndpointAuthMethod: string;
}

interface OAuthClientRow {
  client_id: string;
  client_secret_hash: string | null;
  client_name: string | null;
  redirect_uris: string;
  grant_types: string | null;
  token_endpoint_auth_method: string | null;
}

function parseStaticClients(): Map<string, { secret: string; name: string }> {
  const map = new Map<string, { secret: string; name: string }>();
  const raw = process.env.OMNIGATE_OAUTH_CLIENTS ?? '';
  for (const entry of raw.split(',')) {
    const trimmed = entry.trim();
    if (!trimmed) continue;
    const idx = trimmed.indexOf(':');
    if (idx <= 0) continue;
    const id = trimmed.slice(0, idx).trim();
    const secret = trimmed.slice(idx + 1).trim();
    if (id && secret) map.set(id, { secret, name: `env:${id}` });
  }
  return map;
}

function lookupClient(db: Database.Database, staticClients: Map<string, { secret: string; name: string }>, clientId: string): OAuthClient | null {
  const staticClient = staticClients.get(clientId);
  if (staticClient) {
    return {
      clientId,
      clientName: staticClient.name,
      secretHash: sha256Hex(staticClient.secret),
      redirectUris: null, // static client: operator-managed, redirect_uri fleksibel
      grantTypes: ['authorization_code', 'client_credentials', 'refresh_token'],
      tokenEndpointAuthMethod: 'client_secret_post',
    };
  }
  const row = db
    .prepare('SELECT * FROM oauth_clients WHERE client_id = ?')
    .get(clientId) as OAuthClientRow | undefined;
  if (!row) return null;
  let redirectUris: string[] = [];
  try {
    const parsed = JSON.parse(row.redirect_uris || '[]');
    redirectUris = Array.isArray(parsed) ? parsed.filter((u): u is string => typeof u === 'string') : [];
  } catch {
    redirectUris = [];
  }
  return {
    clientId: row.client_id,
    clientName: row.client_name || row.client_id,
    secretHash: row.client_secret_hash,
    redirectUris,
    grantTypes: (row.grant_types || 'authorization_code,client_credentials,refresh_token')
      .split(',')
      .map((g) => g.trim())
      .filter(Boolean),
    tokenEndpointAuthMethod: row.token_endpoint_auth_method || 'client_secret_post',
  };
}

function verifyClientSecret(client: OAuthClient, secret: string | undefined): boolean {
  if (!client.secretHash) return true; // public client
  if (!secret) return false;
  return timingSafeEqualStr(sha256Hex(secret), client.secretHash);
}

// ---------------------------------------------------------------------------
// Client authentication untuk /token: client_secret_basic | client_secret_post
// ---------------------------------------------------------------------------

function extractClientAuth(
  request: FastifyRequest
): { clientId?: string; clientSecret?: string } {
  const auth = request.headers.authorization;
  if (auth && auth.startsWith('Basic ')) {
    try {
      const decoded = Buffer.from(auth.slice('Basic '.length), 'base64').toString('utf8');
      const idx = decoded.indexOf(':');
      if (idx > 0) {
        return {
          clientId: decodeURIComponent(decoded.slice(0, idx)),
          clientSecret: decodeURIComponent(decoded.slice(idx + 1)),
        };
      }
    } catch {
      // fallthrough ke body
    }
  }
  const body = (request.body ?? {}) as Record<string, unknown>;
  const pick = (v: unknown) => (typeof v === 'string' ? v : undefined);
  return { clientId: pick(body.client_id), clientSecret: pick(body.client_secret) };
}

function oauthError(
  reply: FastifyReply,
  status: number,
  error: string,
  description?: string
) {
  return reply.code(status).send({ error, error_description: description });
}

// ---------------------------------------------------------------------------
// Client creation — dipakai bersama oleh POST /register (RFC 7591) dan
// POST /dashboard/api/oauth-clients (admin dashboard). Satu sumber kebenaran
// untuk validasi redirect_uris + INSERT ke tabel oauth_clients.
// ---------------------------------------------------------------------------

export interface CreateOAuthClientInput {
  client_name?: unknown;
  redirect_uris?: unknown;
  grant_types?: unknown;
  token_endpoint_auth_method?: unknown;
}

export type CreateOAuthClientResult =
  | {
      ok: true;
      client_id: string;
      /** Hanya ada sekali saat pembuatan — DB hanya menyimpan hash-nya. */
      client_secret?: string;
      client_name: string;
      redirect_uris: string[];
      grant_types: string[];
      token_endpoint_auth_method: string;
    }
  | { ok: false; error: string; error_description: string };

export function createOAuthClient(
  db: Database.Database,
  input: CreateOAuthClientInput
): CreateOAuthClientResult {
  const redirectUris = Array.isArray(input.redirect_uris)
    ? input.redirect_uris.filter((u): u is string => typeof u === 'string')
    : [];
  if (redirectUris.length === 0) {
    return {
      ok: false,
      error: 'invalid_redirect_uri',
      error_description: 'redirect_uris must be a non-empty array of URIs.',
    };
  }
  for (const uri of redirectUris) {
    try {
      const u = new URL(uri);
      if (u.protocol !== 'https:' && u.protocol !== 'http:' && !u.protocol.match(/^[a-z][a-z0-9+.-]*:$/)) {
        return {
          ok: false,
          error: 'invalid_redirect_uri',
          error_description: `Unsupported redirect_uri scheme: ${uri}`,
        };
      }
    } catch {
      return {
        ok: false,
        error: 'invalid_redirect_uri',
        error_description: `Malformed redirect_uri: ${uri}`,
      };
    }
    // http: non-loopback dilarang — mencegah token/code bocor ke host
    // arbitrary via cleartext redirect.
    if (!isAllowedRedirectUri(uri)) {
      return {
        ok: false,
        error: 'invalid_redirect_uri',
        error_description: `redirect_uri http: hanya diizinkan untuk loopback: ${uri}`,
      };
    }
  }

  const clientId = `oc_${crypto.randomBytes(16).toString('base64url')}`;
  const clientSecret = `ocs_${crypto.randomBytes(24).toString('base64url')}`;
  const clientName =
    typeof input.client_name === 'string' && input.client_name.trim()
      ? input.client_name.trim().slice(0, 200)
      : clientId;
  const authMethod =
    input.token_endpoint_auth_method === 'none' || input.token_endpoint_auth_method === 'client_secret_basic'
      ? input.token_endpoint_auth_method
      : 'client_secret_post';
  const grantTypes = Array.isArray(input.grant_types)
    ? input.grant_types.filter((g): g is string => typeof g === 'string')
    : ['authorization_code', 'client_credentials', 'refresh_token'];

  db.prepare(
    `INSERT INTO oauth_clients
       (client_id, client_secret_hash, client_name, redirect_uris, grant_types, token_endpoint_auth_method)
     VALUES (?, ?, ?, ?, ?, ?)`
  ).run(
    clientId,
    authMethod === 'none' ? null : sha256Hex(clientSecret),
    clientName,
    JSON.stringify(redirectUris),
    grantTypes.join(','),
    authMethod
  );

  return {
    ok: true,
    client_id: clientId,
    client_secret: authMethod === 'none' ? undefined : clientSecret,
    client_name: clientName,
    redirect_uris: redirectUris,
    grant_types: grantTypes,
    token_endpoint_auth_method: authMethod,
  };
}

// ---------------------------------------------------------------------------
// Protected Resource Metadata (RFC 9728 — MCP authorization spec 2025-06-18)
// Resource yang diproteksi adalah endpoint MCP (`<issuer>/mcp`); klien ketat-
// spec menemukan metadata ini lewat header WWW-Authenticate `resource_metadata`.
// ---------------------------------------------------------------------------

export function oauthProtectedResourceMetadataUrl(issuer: string): string {
  return `${issuer.replace(/\/+$/, '')}/.well-known/oauth-protected-resource/mcp`;
}

export function oauthProtectedResourceMetadata(issuer: string) {
  const base = issuer.replace(/\/+$/, '');
  return {
    resource: `${base}/mcp`,
    authorization_servers: [base],
    bearer_methods_supported: ['header'],
    scopes_supported: ['agent'],
  };
}

// ---------------------------------------------------------------------------
// Route registration
// ---------------------------------------------------------------------------

export function registerOAuthRoutes(app: FastifyInstance, deps: OAuthRouteDeps): void {
  const { db, issuer } = deps;
  const base = issuer.replace(/\/+$/, '');
  const staticClients = parseStaticClients();

  const metadata = {
    issuer: base,
    authorization_endpoint: `${base}/authorize`,
    token_endpoint: `${base}/token`,
    registration_endpoint: `${base}/register`,
    response_types_supported: ['code'],
    grant_types_supported: ['authorization_code', 'client_credentials', 'refresh_token'],
    code_challenge_methods_supported: ['S256'],
    token_endpoint_auth_methods_supported: ['client_secret_post', 'client_secret_basic', 'none'],
    scopes_supported: ['agent'],
    token_endpoint_auth_signing_alg_values_supported: ['none'],
  };

  const wellKnown = async () => metadata;
  app.get('/.well-known/oauth-authorization-server', wellKnown);
  app.get('/.well-known/openid-configuration', wellKnown);

  // RFC 9728: varian root untuk klien yang lookup tanpa path, dan varian
  // path-based `.../oauth-protected-resource/mcp` sesuai resource `/mcp`.
  const protectedResource = oauthProtectedResourceMetadata(base);
  app.get('/.well-known/oauth-protected-resource', async () => protectedResource);
  app.get('/.well-known/oauth-protected-resource/mcp', async () => protectedResource);

  // --- Dynamic Client Registration (RFC 7591) ------------------------------
  // DEFAULT OFF (fail-closed): hanya aktif bila OMNIGATE_OAUTH_DCR=true.
  // Bila OMNIGATE_OAUTH_DCR_TOKEN diset, wajib Authorization: Bearer <token>
  // (perbandingan timing-safe via hash) ATAU sesi dashboard admin valid.

  app.post('/register', async (request, reply) => {
    if (process.env.OMNIGATE_OAUTH_DCR !== 'true') {
      return oauthError(reply, 403, 'registration_disabled', 'Dynamic client registration is disabled.');
    }
    const dcrToken = process.env.OMNIGATE_OAUTH_DCR_TOKEN;
    if (dcrToken) {
      const auth = request.headers.authorization;
      const bearer = auth?.startsWith('Bearer ') ? auth.slice('Bearer '.length).trim() : undefined;
      const bearerOk =
        !!bearer && timingSafeEqualStr(sha256Hex(bearer), sha256Hex(dcrToken));
      const sessionOk = getDashboardSession(db, request) !== null;
      if (!bearerOk && !sessionOk) {
        return oauthError(
          reply,
          401,
          'invalid_client',
          'DCR requires a valid Bearer token or an admin dashboard session.'
        );
      }
    }
    const result = createOAuthClient(db, (request.body ?? {}) as Record<string, unknown>);
    if (!result.ok) {
      return oauthError(reply, 400, result.error, result.error_description);
    }
    return reply.code(201).send({
      client_id: result.client_id,
      client_secret: result.client_secret,
      client_id_issued_at: Math.floor(Date.now() / 1000),
      client_secret_expires_at: 0,
      client_name: result.client_name,
      redirect_uris: result.redirect_uris,
      grant_types: result.grant_types,
      token_endpoint_auth_method: result.token_endpoint_auth_method,
      response_types: ['code'],
    });
  });

  // --- Authorization endpoint (consent admin + CSRF + PKCE S256) -------------
  //
  // GET  /authorize -> validasi request OAuth standar DULU (client,
  //   redirect_uri, response_type, PKCE), baru consent gate: wajib sesi
  //   dashboard admin; tanpa sesi -> 302 ke /login?next=<authorize url>.
  //   Dengan sesi -> render consent HTML berisi token CSRF sekali-pakai.
  // POST /authorize -> validasi ulang params + CSRF token (terikat
  //   clientId + fingerprint params authorize), lalu decision
  //   approve (terbitkan code) atau deny (error=access_denied).

  interface AuthorizeParams {
    clientId: string;
    client: OAuthClient;
    redirectUri: string;
    responseType: string;
    state?: string;
    scope?: string;
    codeChallenge: string;
    codeChallengeMethod: 'S256';
  }

  type AuthorizeValidation =
    | { ok: true; params: AuthorizeParams }
    | { ok: false; error: string; description: string };

  const pickStr = (v: unknown): string | undefined =>
    typeof v === 'string' && v.length > 0 ? v : undefined;

  function validateAuthorizeParams(
    q: Record<string, unknown>
  ): AuthorizeValidation {
    const clientId = pickStr(q.client_id);
    const redirectUri = pickStr(q.redirect_uri);
    const responseType = pickStr(q.response_type);
    const state = pickStr(q.state);
    const scope = pickStr(q.scope);
    const codeChallenge = pickStr(q.code_challenge);
    const codeChallengeMethod = pickStr(q.code_challenge_method) ?? 'S256';

    if (!clientId) {
      return { ok: false, error: 'invalid_request', description: 'client_id is required.' };
    }
    const client = lookupClient(db, staticClients, clientId);
    if (!client) {
      return { ok: false, error: 'invalid_client', description: 'Unknown client_id.' };
    }
    if (responseType !== 'code') {
      return { ok: false, error: 'unsupported_response_type', description: 'Only response_type=code is supported.' };
    }
    if (!redirectUri) {
      return { ok: false, error: 'invalid_request', description: 'redirect_uri is required.' };
    }
    // http: non-loopback selalu ditolak, untuk semua jenis client.
    if (!isAllowedRedirectUri(redirectUri)) {
      return {
        ok: false,
        error: 'invalid_request',
        description: 'redirect_uri http: hanya diizinkan untuk loopback.',
      };
    }
    // redirect_uri harus exact-match salah satu URI terdaftar (RFC 6749 §3.1.2).
    if (client.redirectUris !== null && !client.redirectUris.includes(redirectUri)) {
      return { ok: false, error: 'invalid_request', description: 'redirect_uri is not registered for this client.' };
    }
    // Static env client (redirectUris=null): bila prefix allowlist diset,
    // redirect_uri wajib diawali salah satu prefix.
    if (client.redirectUris === null) {
      const prefixes = staticRedirectPrefixes();
      if (prefixes.length > 0 && !prefixes.some((p) => redirectUri.startsWith(p))) {
        return {
          ok: false,
          error: 'invalid_request',
          description: 'redirect_uri tidak cocok dengan OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES.',
        };
      }
    }
    // PKCE: S256 wajib; 'plain' dan method lain ditolak.
    if (codeChallengeMethod !== 'S256') {
      return { ok: false, error: 'invalid_request', description: 'code_challenge_method must be S256.' };
    }
    if (!codeChallenge || !/^[A-Za-z0-9\-._~]{43,128}$/.test(codeChallenge)) {
      return {
        ok: false,
        error: 'invalid_request',
        description: 'code_challenge (PKCE S256, 43-128 char base64url) is required.',
      };
    }

    return {
      ok: true,
      params: {
        clientId,
        client,
        redirectUri,
        responseType,
        state,
        scope,
        codeChallenge,
        codeChallengeMethod: 'S256',
      },
    };
  }

  /** Fingerprint params authorize — token CSRF terikat ke request persis ini. */
  function authorizeFingerprint(p: AuthorizeParams): string {
    return sha256Hex(
      JSON.stringify([
        p.clientId,
        p.redirectUri,
        p.responseType,
        p.state ?? '',
        p.scope ?? '',
        p.codeChallenge,
        p.codeChallengeMethod,
      ])
    );
  }

  // CSRF consent tokens: sekali pakai, TTL 5 menit, terikat clientId+fingerprint.
  const CONSENT_TTL_MS = 5 * 60 * 1000;
  const consentTokens = new Map<
    string,
    { clientId: string; expiresAt: number; fingerprint: string }
  >();

  function pruneConsentTokens(): void {
    const now = Date.now();
    for (const [k, v] of consentTokens) {
      if (v.expiresAt <= now) consentTokens.delete(k);
    }
    if (consentTokens.size > 10_000) consentTokens.clear();
  }

  function htmlEscape(s: string): string {
    return s
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function consentHtml(p: AuthorizeParams, csrf: string): string {
    const hidden: Array<[string, string]> = [
      ['client_id', p.clientId],
      ['redirect_uri', p.redirectUri],
      ['response_type', p.responseType],
      ['state', p.state ?? ''],
      ['scope', p.scope ?? ''],
      ['code_challenge', p.codeChallenge],
      ['code_challenge_method', p.codeChallengeMethod],
      ['csrf', csrf],
    ];
    const fields = hidden
      .map(([k, v]) => `<input type="hidden" name="${k}" value="${htmlEscape(v)}">`)
      .join('\n');
    return `<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>OMNIGATE // AUTHORIZE</title>
<style>body{font-family:monospace;background:#111;color:#f3f0e6;display:grid;place-items:center;min-height:100vh;margin:0}
.card{border:2px solid #f3f0e6;padding:32px;max-width:560px;background:#1c1c1b}
h1{font-size:20px;letter-spacing:.1em;text-transform:uppercase;margin:0 0 16px}
dl{display:grid;grid-template-columns:auto 1fr;gap:6px 16px;font-size:13px}
dt{opacity:.6}dd{word-break:break-all;margin:0}
.actions{display:flex;gap:12px;margin-top:24px}
button{font-family:monospace;font-size:13px;font-weight:bold;letter-spacing:.1em;text-transform:uppercase;padding:12px 20px;cursor:pointer;border:2px solid #f3f0e6}
.approve{background:#f4f03a;color:#111}.deny{background:transparent;color:#f3f0e6}</style></head>
<body><main class="card">
<h1>Authorize application</h1>
<p>An application requests access to your OmniGate MCP server:</p>
<dl>
<dt>Client</dt><dd>${htmlEscape(p.client.clientName)} (<code>${htmlEscape(p.clientId)}</code>)</dd>
<dt>Redirect</dt><dd>${htmlEscape(p.redirectUri)}</dd>
<dt>Scope</dt><dd>${htmlEscape(p.scope ?? 'agent')}</dd>
</dl>
<form method="POST" action="/authorize">
${fields}
<div class="actions">
<button type="submit" name="decision" value="approve" class="approve">Approve</button>
<button type="submit" name="decision" value="deny" class="deny">Deny</button>
</div></form>
</main></body></html>`;
  }

  function issueAuthCode(p: AuthorizeParams): string {
    const code = randomToken('oac_');
    db.prepare(
      `INSERT INTO oauth_codes
         (code, client_id, redirect_uri, code_challenge, code_challenge_method, scope, expires_at)
       VALUES (?, ?, ?, ?, ?, ?, ?)`
    ).run(
      code,
      p.clientId,
      p.redirectUri,
      p.codeChallenge,
      'S256',
      p.scope ?? null,
      Date.now() + AUTH_CODE_TTL_MS
    );
    return code;
  }

  app.get('/authorize', async (request, reply) => {
    const q = request.query as Record<string, unknown>;
    const validation = validateAuthorizeParams(q);
    if (!validation.ok) {
      return oauthError(reply, 400, validation.error, validation.description);
    }
    const params = validation.params;

    // Consent gate: wajib sesi dashboard admin.
    if (!getDashboardSession(db, request)) {
      return reply.redirect(
        `/login?next=${encodeURIComponent(request.url)}`,
        302
      );
    }

    pruneConsentTokens();
    const csrf = crypto.randomBytes(32).toString('base64url');
    consentTokens.set(csrf, {
      clientId: params.clientId,
      expiresAt: Date.now() + CONSENT_TTL_MS,
      fingerprint: authorizeFingerprint(params),
    });

    return reply.type('text/html; charset=utf-8').send(consentHtml(params, csrf));
  });

  app.post('/authorize', async (request, reply) => {
    const body = (request.body ?? {}) as Record<string, unknown>;

    // Validasi ulang params OAuth (defense in depth — jangan percaya GET).
    const validation = validateAuthorizeParams(body);
    if (!validation.ok) {
      return oauthError(reply, 400, validation.error, validation.description);
    }
    const params = validation.params;

    // CSRF consent token: wajib ada, belum expired, clientId + fingerprint
    // cocok, dan sekali pakai (dihapus saat dipresentasikan).
    const csrf = pickStr(body.csrf);
    const record = csrf ? consentTokens.get(csrf) : undefined;
    if (csrf) consentTokens.delete(csrf);
    const csrfOk =
      !!record &&
      record.expiresAt > Date.now() &&
      record.clientId === params.clientId &&
      timingSafeEqualStr(record.fingerprint, authorizeFingerprint(params));
    if (!csrfOk) {
      return oauthError(
        reply,
        400,
        'invalid_request',
        'Invalid or expired consent token.'
      );
    }

    const decision = pickStr(body.decision);
    const target = new URL(params.redirectUri);
    if (decision !== 'approve') {
      // Deny (atau decision tidak dikenal -> fail-closed ke deny).
      target.searchParams.set('error', 'access_denied');
      if (params.state !== undefined) target.searchParams.set('state', params.state);
      return reply.redirect(target.toString(), 302);
    }

    const code = issueAuthCode(params);
    target.searchParams.set('code', code);
    if (params.state !== undefined) target.searchParams.set('state', params.state);
    return reply.redirect(target.toString(), 302);
  });

  // --- Token endpoint --------------------------------------------------------

  const issueTokenPair = (client: OAuthClient, scope: string | null) => {
    const accessToken = randomToken('oat_');
    const refreshToken = randomToken('ort_');
    const now = Date.now();
    db.prepare(
      `INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, scope, expires_at)
       VALUES (?, ?, ?, 'access', ?, ?, ?)`
    ).run(
      `oauth-at-${crypto.randomUUID()}`,
      client.clientId,
      client.clientName,
      sha256Hex(accessToken),
      scope,
      now + ACCESS_TOKEN_TTL_MS
    );
    db.prepare(
      `INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, scope, expires_at)
       VALUES (?, ?, ?, 'refresh', ?, ?, ?)`
    ).run(
      `oauth-rt-${crypto.randomUUID()}`,
      client.clientId,
      client.clientName,
      sha256Hex(refreshToken),
      scope,
      now + REFRESH_TOKEN_TTL_MS
    );
    return {
      access_token: accessToken,
      token_type: 'Bearer',
      expires_in: Math.floor(ACCESS_TOKEN_TTL_MS / 1000),
      refresh_token: refreshToken,
      scope: scope ?? undefined,
    };
  };

  app.post('/token', async (request, reply) => {
    const body = (request.body ?? {}) as Record<string, unknown>;
    const pick = (v: unknown) => (typeof v === 'string' ? v : undefined);
    const grantType = pick(body.grant_type);
    const scope = pick(body.scope) ?? null;

    // Housekeeping ringan: buang code/token kedaluwarsa.
    const now = Date.now();
    db.prepare('DELETE FROM oauth_codes WHERE expires_at < ?').run(now);
    db.prepare("DELETE FROM oauth_tokens WHERE expires_at < ?").run(now);

    if (!grantType) {
      return oauthError(reply, 400, 'invalid_request', 'grant_type is required.');
    }

    // ------------------------------------------------------------------
    // grant_type=authorization_code
    // ------------------------------------------------------------------
    if (grantType === 'authorization_code') {
      const code = pick(body.code);
      const redirectUri = pick(body.redirect_uri);
      const codeVerifier = pick(body.code_verifier);
      if (!code) {
        return oauthError(reply, 400, 'invalid_request', 'code is required.');
      }

      // Autentikasi client (bila client punya secret) dilakukan setelah code
      // di-resolve agar client_id dari code yang otoritatif.
      const row = db
        .prepare('SELECT * FROM oauth_codes WHERE code = ?')
        .get(code) as
        | {
            client_id: string;
            redirect_uri: string;
            code_challenge: string | null;
            code_challenge_method: string | null;
            scope: string | null;
            expires_at: number;
            used: number;
          }
        | undefined;

      if (!row || row.used || row.expires_at < now) {
        return oauthError(reply, 400, 'invalid_grant', 'Authorization code is invalid, expired, or already used.');
      }

      const client = lookupClient(db, staticClients, row.client_id);
      if (!client) {
        return oauthError(reply, 400, 'invalid_client', 'Client no longer exists.');
      }

      const auth = extractClientAuth(request);
      const authClientId = auth.clientId ?? pick(body.client_id);
      if (authClientId && authClientId !== client.clientId) {
        return oauthError(reply, 401, 'invalid_client', 'client_id does not match the authorization code.');
      }
      // Bila client memiliki secret, wajib auth valid (RFC 6749 §4.1.3).
      // Public client (secretHash=null) -> cukup PKCE.
      if (client.secretHash) {
        const secret = auth.clientSecret ?? pick(body.client_secret);
        if (!verifyClientSecret(client, secret)) {
          return oauthError(reply, 401, 'invalid_client', 'Client authentication failed.');
        }
      }

      if (redirectUri && redirectUri !== row.redirect_uri) {
        return oauthError(reply, 400, 'invalid_grant', 'redirect_uri does not match the authorization request.');
      }

      // PKCE verification (bila code_challenge ada saat authorize).
      if (row.code_challenge) {
        if (!codeVerifier) {
          return oauthError(reply, 400, 'invalid_grant', 'code_verifier is required (PKCE).');
        }
        const computed =
          row.code_challenge_method === 'S256' ? pkceS256(codeVerifier) : codeVerifier;
        if (!timingSafeEqualStr(computed, row.code_challenge)) {
          return oauthError(reply, 400, 'invalid_grant', 'PKCE verification failed.');
        }
      }

      // Tandai code terpakai secara atomik — single-use dijamin.
      const consume = db
        .prepare('UPDATE oauth_codes SET used = 1 WHERE code = ? AND used = 0')
        .run(code);
      if (consume.changes === 0) {
        return oauthError(reply, 400, 'invalid_grant', 'Authorization code already used.');
      }

      return reply.send(issueTokenPair(client, row.scope ?? scope));
    }

    // ------------------------------------------------------------------
    // grant_type=client_credentials
    // ------------------------------------------------------------------
    if (grantType === 'client_credentials') {
      const auth = extractClientAuth(request);
      const clientId = auth.clientId ?? pick(body.client_id);
      if (!clientId) {
        return oauthError(reply, 401, 'invalid_client', 'client_id is required.');
      }
      const client = lookupClient(db, staticClients, clientId);
      if (!client) {
        return oauthError(reply, 401, 'invalid_client', 'Unknown client_id.');
      }
      if (!client.secretHash) {
        return oauthError(reply, 401, 'invalid_client', 'Public clients cannot use client_credentials.');
      }
      const secret = auth.clientSecret ?? pick(body.client_secret);
      if (!verifyClientSecret(client, secret)) {
        return oauthError(reply, 401, 'invalid_client', 'Client authentication failed.');
      }
      if (!client.grantTypes.includes('client_credentials')) {
        return oauthError(reply, 400, 'unauthorized_client', 'client_credentials grant not allowed for this client.');
      }
      // client_credentials: access token saja, tanpa refresh token.
      const accessToken = randomToken('oat_');
      db.prepare(
        `INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, scope, expires_at)
         VALUES (?, ?, ?, 'access', ?, ?, ?)`
      ).run(
        `oauth-at-${crypto.randomUUID()}`,
        client.clientId,
        client.clientName,
        sha256Hex(accessToken),
        scope,
        now + ACCESS_TOKEN_TTL_MS
      );
      return reply.send({
        access_token: accessToken,
        token_type: 'Bearer',
        expires_in: Math.floor(ACCESS_TOKEN_TTL_MS / 1000),
        scope: scope ?? undefined,
      });
    }

    // ------------------------------------------------------------------
    // grant_type=refresh_token
    // ------------------------------------------------------------------
    if (grantType === 'refresh_token') {
      const refreshToken = pick(body.refresh_token);
      if (!refreshToken) {
        return oauthError(reply, 400, 'invalid_request', 'refresh_token is required.');
      }
      const row = db
        .prepare("SELECT * FROM oauth_tokens WHERE token_hash = ? AND kind = 'refresh'")
        .get(sha256Hex(refreshToken)) as
        | { client_id: string; scope: string | null; expires_at: number }
        | undefined;
      if (!row || row.expires_at < now) {
        return oauthError(reply, 400, 'invalid_grant', 'Refresh token is invalid or expired.');
      }
      const client = lookupClient(db, staticClients, row.client_id);
      if (!client) {
        return oauthError(reply, 401, 'invalid_client', 'Client no longer exists.');
      }
      const auth = extractClientAuth(request);
      const authClientId = auth.clientId ?? pick(body.client_id);
      if (authClientId && authClientId !== client.clientId) {
        return oauthError(reply, 401, 'invalid_client', 'client_id does not match the refresh token.');
      }
      if (client.secretHash) {
        const secret = auth.clientSecret ?? pick(body.client_secret);
        if (!verifyClientSecret(client, secret)) {
          return oauthError(reply, 401, 'invalid_client', 'Client authentication failed.');
        }
      }
      // Rotasi: refresh token lama dihapus, terbitkan pasangan baru.
      db.prepare('DELETE FROM oauth_tokens WHERE token_hash = ?').run(sha256Hex(refreshToken));
      return reply.send(issueTokenPair(client, row.scope ?? scope));
    }

    return oauthError(reply, 400, 'unsupported_grant_type', `Unsupported grant_type: ${grantType}`);
  });
}
