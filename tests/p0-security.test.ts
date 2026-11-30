import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type Database from 'better-sqlite3';
import type { FastifyInstance } from 'fastify';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { createOmniGateMcpServer } from '../src/mcp/server.js';
import { buildHttpTransportServer, type HttpTransportDeps } from '../src/transport/http.js';
import { createOAuthClient, isAllowedRedirectUri } from '../src/transport/oauth.js';
import { createServerOpsExecutor } from '../src/ops/serverOps.js';

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function withEnv(vars: Record<string, string | undefined>, fn: () => void | Promise<void>) {
  const saved: Record<string, string | undefined> = {};
  for (const k of Object.keys(vars)) {
    saved[k] = process.env[k];
    if (vars[k] === undefined) delete process.env[k];
    else process.env[k] = vars[k];
  }
  return Promise.resolve()
    .then(fn)
    .finally(() => {
      for (const [k, v] of Object.entries(saved)) {
        if (v === undefined) delete process.env[k];
        else process.env[k] = v;
      }
    });
}

function sha256(s: string): string {
  return crypto.createHash('sha256').update(s, 'utf8').digest('hex');
}

const ADMIN_TOKEN = 'p0-admin-token-0123456789';
const DASH_COOKIE = 'ogn_dash=dash-session-token-abc';
const DASH_TOKEN = 'dash-session-token-abc';

function seedDb() {
  const db = initDatabase({ inMemory: true });
  db.prepare(
    "INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES ('adm', 'admin-cli', ?, 'ADMIN')"
  ).run(sha256(ADMIN_TOKEN));
  return db;
}

function makeApp(overrides: Partial<HttpTransportDeps> = {}) {
  const db = seedDb();
  const gateway = new GatewayCore(db);
  const app = buildHttpTransportServer({
    db,
    gateway,
    createMcpServer: () =>
      createOmniGateMcpServer(gateway, async () => JSON.stringify({ ok: true })),
    ...overrides,
  });
  return { app, db, gateway };
}

/** Insert sesi dashboard langsung (token disimpan sebagai hash SHA-256). */
function seedDashboardSession(db: Database.Database, token: string = DASH_TOKEN) {
  db.prepare(
    'INSERT INTO dashboard_sessions (token_hash, client_id, client_name, expires_at) VALUES (?, ?, ?, ?)'
  ).run(sha256(token), 'adm', 'admin-cli', Date.now() + 3_600_000);
}

const CHALLENGE = 'A'.repeat(43); // valid base64url 43 char untuk PKCE S256
const REDIRECT = 'https://app.example.com/cb';

function makeDbClient(db: Database.Database, redirectUris: string[] = [REDIRECT]) {
  const res = createOAuthClient(db, {
    client_name: 'p0-test-client',
    redirect_uris: redirectUris,
  });
  assert.equal(res.ok, true);
  return res as Extract<typeof res, { ok: true }>;
}

function authorizeQuery(clientId: string, redirectUri: string, extra = ''): string {
  const p = new URLSearchParams({
    client_id: clientId,
    redirect_uri: redirectUri,
    response_type: 'code',
    scope: 'agent',
    state: 'state-123',
    code_challenge: CHALLENGE,
    code_challenge_method: 'S256',
  });
  return `/authorize?${p.toString()}${extra}`;
}

function consentPostFields(overrides: Record<string, string> = {}) {
  return {
    client_id: '',
    redirect_uri: REDIRECT,
    response_type: 'code',
    scope: 'agent',
    state: 'state-123',
    code_challenge: CHALLENGE,
    code_challenge_method: 'S256',
    csrf: '',
    decision: 'approve',
    ...overrides,
  };
}

async function getConsent(app: FastifyInstance, url: string, cookie: string) {
  const res = await app.inject({ method: 'GET', url, headers: { cookie } });
  assert.equal(res.statusCode, 200, `consent page expected 200, got ${res.statusCode}: ${res.body.slice(0, 200)}`);
  const m = res.body.match(/name="csrf" value="([^"]+)"/);
  assert.ok(m, 'consent HTML harus berisi hidden csrf token');
  return m![1]!;
}

async function postAuthorize(app: FastifyInstance, fields: Record<string, string>, cookie?: string) {
  return app.inject({
    method: 'POST',
    url: '/authorize',
    headers: {
      'content-type': 'application/x-www-form-urlencoded',
      ...(cookie ? { cookie } : {}),
    },
    payload: new URLSearchParams(fields).toString(),
  });
}

// ---------------------------------------------------------------------------
// 1. DCR /register — default OFF + token gate
// ---------------------------------------------------------------------------

test('P0-2 /register: DCR default nonaktif -> 403 registration_disabled', () =>
  withEnv(
    { OMNIGATE_OAUTH_DCR: undefined, OMNIGATE_OAUTH_DCR_TOKEN: undefined },
    async () => {
      const { app } = makeApp();
      const payload = { client_name: 'x', redirect_uris: ['https://ok.example.com/cb'] };
      const res = await app.inject({
        method: 'POST',
        url: '/register',
        headers: { 'content-type': 'application/json' },
        payload,
      });
      assert.equal(res.statusCode, 403);
      assert.equal(JSON.parse(res.body).error, 'registration_disabled');

      // nilai non-'true' juga menolak
      process.env.OMNIGATE_OAUTH_DCR = 'false';
      const res2 = await app.inject({
        method: 'POST',
        url: '/register',
        headers: { 'content-type': 'application/json' },
        payload,
      });
      assert.equal(res2.statusCode, 403);
    }
  ));

test('P0-2 /register: DCR=true tanpa token -> 201; dengan DCR_TOKEN wajib bearer/session', () =>
  withEnv(
    { OMNIGATE_OAUTH_DCR: 'true', OMNIGATE_OAUTH_DCR_TOKEN: undefined },
    async () => {
      const { app } = makeApp();
      const res = await app.inject({
        method: 'POST',
        url: '/register',
        headers: { 'content-type': 'application/json' },
        payload: { client_name: 'open', redirect_uris: ['https://ok.example.com/cb'] },
      });
      assert.equal(res.statusCode, 201);
      assert.ok(JSON.parse(res.body).client_id.startsWith('oc_'));
    }
  ).then(() =>
    withEnv(
      { OMNIGATE_OAUTH_DCR: 'true', OMNIGATE_OAUTH_DCR_TOKEN: 'dcr-secret' },
      async () => {
        const { app, db } = makeApp();
        seedDashboardSession(db);
        const payload = { client_name: 'gated', redirect_uris: ['https://ok.example.com/cb'] };
        const post = (headers: Record<string, string> = {}) =>
          app.inject({
            method: 'POST',
            url: '/register',
            headers: { 'content-type': 'application/json', ...headers },
            payload,
          });

        // tanpa kredensial -> 401
        assert.equal((await post()).statusCode, 401);
        // bearer salah -> 401
        assert.equal((await post({ authorization: 'Bearer wrong' })).statusCode, 401);
        // bearer benar -> 201
        const ok = await post({ authorization: 'Bearer dcr-secret' });
        assert.equal(ok.statusCode, 201);
        // sesi dashboard admin -> 201
        const viaSession = await post({ cookie: DASH_COOKIE });
        assert.equal(viaSession.statusCode, 201);
      }
    )
  ));

// ---------------------------------------------------------------------------
// 2. GET /authorize — consent gate + CSRF + PKCE
// ---------------------------------------------------------------------------

test('P0-2 GET /authorize tanpa sesi dashboard -> 302 ke /login?next=', () =>
  withEnv({ OMNIGATE_OAUTH_CLIENTS: undefined }, async () => {
    const { app, db } = makeApp();
    const client = makeDbClient(db);
    const res = await app.inject({
      method: 'GET',
      url: authorizeQuery(client.client_id, REDIRECT),
    });
    assert.equal(res.statusCode, 302);
    const loc = res.headers.location as string;
    assert.ok(loc.startsWith('/login?next='), `expected login redirect, got ${loc}`);
    const next = decodeURIComponent(loc.slice('/login?next='.length));
    assert.ok(next.startsWith('/authorize?'), `next harus URL authorize, got ${next}`);
    assert.ok(next.includes(`client_id=${client.client_id}`));
  }));

test('P0-2 /authorize consent flow: approve -> code, deny -> access_denied, csrf sekali pakai', () =>
  withEnv({ OMNIGATE_OAUTH_CLIENTS: undefined }, async () => {
    const { app, db } = makeApp();
    seedDashboardSession(db);
    const client = makeDbClient(db);
    const aq = authorizeQuery(client.client_id, REDIRECT);

    // GET dengan sesi -> consent page + csrf
    const csrf = await getConsent(app, aq, DASH_COOKIE);

    // POST csrf salah -> 400
    const bad = await postAuthorize(
      app,
      consentPostFields({ client_id: client.client_id, csrf: 'bogus-token' }),
      DASH_COOKIE
    );
    assert.equal(bad.statusCode, 400);
    assert.equal(JSON.parse(bad.body).error, 'invalid_request');

    // POST approve dengan csrf valid -> 302 + code=oac_
    const ok = await postAuthorize(
      app,
      consentPostFields({ client_id: client.client_id, csrf }),
      DASH_COOKIE
    );
    assert.equal(ok.statusCode, 302);
    const loc = ok.headers.location as string;
    assert.ok(loc.startsWith(`${REDIRECT}?`), `redirect ke redirect_uri, got ${loc}`);
    assert.ok(loc.includes('code=oac_'), `harus ada code=oac_, got ${loc}`);
    assert.ok(loc.includes('state=state-123'));

    // code tersimpan dengan PKCE S256
    const codeRow = db
      .prepare('SELECT code_challenge_method, code_challenge FROM oauth_codes WHERE client_id = ?')
      .get(client.client_id) as { code_challenge_method: string; code_challenge: string } | undefined;
    assert.equal(codeRow?.code_challenge_method, 'S256');
    assert.equal(codeRow?.code_challenge, CHALLENGE);

    // csrf sekali pakai: POST ulang dengan token sama -> 400
    const reuse = await postAuthorize(
      app,
      consentPostFields({ client_id: client.client_id, csrf }),
      DASH_COOKIE
    );
    assert.equal(reuse.statusCode, 400);

    // deny: GET baru untuk csrf baru -> 302 error=access_denied tanpa code
    const csrf2 = await getConsent(app, aq, DASH_COOKIE);
    const deny = await postAuthorize(
      app,
      consentPostFields({ client_id: client.client_id, csrf: csrf2, decision: 'deny' }),
      DASH_COOKIE
    );
    assert.equal(deny.statusCode, 302);
    const dloc = deny.headers.location as string;
    assert.ok(dloc.startsWith(`${REDIRECT}?`));
    assert.ok(dloc.includes('error=access_denied'));
    assert.ok(dloc.includes('state=state-123'));
    assert.ok(!dloc.includes('code='), 'deny tidak boleh menerbitkan code');

    // fingerprint terikat params: csrf dari authorize A tidak berlaku untuk B
    const client2 = makeDbClient(db, ['https://other.example.com/cb']);
    const csrf3 = await getConsent(app, authorizeQuery(client.client_id, REDIRECT), DASH_COOKIE);
    const mismatched = await postAuthorize(
      app,
      consentPostFields({
        client_id: client2.client_id,
        redirect_uri: 'https://other.example.com/cb',
        csrf: csrf3,
      }),
      DASH_COOKIE
    );
    assert.equal(mismatched.statusCode, 400, 'csrf lintas client/params harus ditolak');
  }));

test('P0-2 /authorize PKCE: plain ditolak, code_challenge wajib', () =>
  withEnv({ OMNIGATE_OAUTH_CLIENTS: undefined }, async () => {
    const { app, db } = makeApp();
    seedDashboardSession(db);
    const client = makeDbClient(db);

    // method=plain -> 400
    const p = new URLSearchParams({
      client_id: client.client_id,
      redirect_uri: REDIRECT,
      response_type: 'code',
      code_challenge: CHALLENGE,
      code_challenge_method: 'plain',
    });
    const plain = await app.inject({
      method: 'GET',
      url: `/authorize?${p.toString()}`,
      headers: { cookie: DASH_COOKIE },
    });
    assert.equal(plain.statusCode, 400);

    // tanpa code_challenge -> 400
    const p2 = new URLSearchParams({
      client_id: client.client_id,
      redirect_uri: REDIRECT,
      response_type: 'code',
    });
    const noChallenge = await app.inject({
      method: 'GET',
      url: `/authorize?${p2.toString()}`,
      headers: { cookie: DASH_COOKIE },
    });
    assert.equal(noChallenge.statusCode, 400);

    // method tidak dikenal -> 400
    const p3 = new URLSearchParams({
      client_id: client.client_id,
      redirect_uri: REDIRECT,
      response_type: 'code',
      code_challenge: CHALLENGE,
      code_challenge_method: 'bogus',
    });
    const bogus = await app.inject({
      method: 'GET',
      url: `/authorize?${p3.toString()}`,
      headers: { cookie: DASH_COOKIE },
    });
    assert.equal(bogus.statusCode, 400);
  }));

// ---------------------------------------------------------------------------
// 3. redirect_uri hardening
// ---------------------------------------------------------------------------

test('P0-2 createOAuthClient: http non-loopback ditolak, loopback/https boleh', () => {
  const db = initDatabase({ inMemory: true });
  const evil = createOAuthClient(db, { redirect_uris: ['http://evil.com/cb'] });
  assert.equal(evil.ok, false);
  if (!evil.ok) assert.equal(evil.error, 'invalid_redirect_uri');

  const httpsOk = createOAuthClient(db, { redirect_uris: ['https://ok.example.com/cb'] });
  assert.equal(httpsOk.ok, true);

  const loopback = createOAuthClient(db, { redirect_uris: ['http://localhost:3000/cb'] });
  assert.equal(loopback.ok, true);
  const loopbackIp = createOAuthClient(db, { redirect_uris: ['http://127.0.0.1:8080/cb'] });
  assert.equal(loopbackIp.ok, true);

  assert.equal(isAllowedRedirectUri('http://evil.com/cb'), false);
  assert.equal(isAllowedRedirectUri('http://localhost.evil.com/cb'), false);
  assert.equal(isAllowedRedirectUri('http://app.localhost/cb'), true);
  assert.equal(isAllowedRedirectUri('https://anything.example.com/cb'), true);
});

test('P0-2 static env client: OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES membatasi redirect_uri', () =>
  withEnv(
    {
      OMNIGATE_OAUTH_CLIENTS: 'cli-static:cli-secret',
      OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES: 'https://app.example.com/',
    },
    async () => {
      const { app, db } = makeApp();
      seedDashboardSession(db);

      // di luar prefix -> 400 (sebelum consent)
      const evil = await app.inject({
        method: 'GET',
        url: authorizeQuery('cli-static', 'https://evil.com/cb'),
      });
      assert.equal(evil.statusCode, 400);

      // http non-loopback tetap ditolak walau prefix https
      const httpBad = await app.inject({
        method: 'GET',
        url: authorizeQuery('cli-static', 'http://app.example.com/cb'),
      });
      assert.equal(httpBad.statusCode, 400);

      // di dalam prefix + sesi -> consent 200
      const ok = await app.inject({
        method: 'GET',
        url: authorizeQuery('cli-static', 'https://app.example.com/cb'),
        headers: { cookie: DASH_COOKIE },
      });
      assert.equal(ok.statusCode, 200);
      assert.match(ok.body, /name="csrf"/);
    }
  ));

// ---------------------------------------------------------------------------
// 4. server-ops fail-closed (regresi level executor)
// ---------------------------------------------------------------------------

test('P0-2 server-ops: env unset -> AGENT mutasi DENIED, isAdmin=true & opt-out lolos', () =>
  withEnv(
    { OMNIGATE_OPS_REQUIRE_ADMIN: undefined, OMNIGATE_OPS_ROOTS: undefined },
    async () => {
      const root = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-p0-ops-'));
      process.env.OMNIGATE_OPS_ROOTS = root;
      try {
        const audit = path.join(root, 'audit.log');
        const exec = createServerOpsExecutor({ auditPath: audit });

        await assert.rejects(
          () => exec('exec_command', { command: 'echo hi' }, { isAdmin: false }),
          /E_PERMISSION_DENIED/
        );
        await assert.rejects(
          () => exec('file_write', { path: 'a.txt', content: 'x' }, {}),
          /E_PERMISSION_DENIED/,
          'isAdmin undefined harus ditolak (fail-closed)'
        );

        const w = JSON.parse(
          await exec('file_write', { path: 'a.txt', content: 'x' }, { isAdmin: true })
        );
        assert.equal(w.written, true);

        process.env.OMNIGATE_OPS_REQUIRE_ADMIN = 'false';
        const w2 = JSON.parse(
          await exec('file_write', { path: 'b.txt', content: 'x' }, { isAdmin: false })
        );
        assert.equal(w2.written, true);
      } finally {
        fs.rmSync(root, { recursive: true, force: true });
      }
    }
  ));

// ---------------------------------------------------------------------------
// 5. Rate limiter
// ---------------------------------------------------------------------------

test('P0-2 rate limit: /token dibatasi per-IP -> request ke-4 = 429', () => {
  const db = seedDb();
  const gateway = new GatewayCore(db);
  const app = buildHttpTransportServer({
    db,
    gateway,
    createMcpServer: () =>
      createOmniGateMcpServer(gateway, async () => JSON.stringify({ ok: true })),
    rateLimit: { max: 3, windowMs: 60_000 },
  });
  return (async () => {
    const statuses: number[] = [];
    let retryAfter: unknown;
    for (let i = 0; i < 4; i++) {
      const res = await app.inject({
        method: 'POST',
        url: '/token',
        headers: { 'content-type': 'application/json' },
        payload: {},
      });
      statuses.push(res.statusCode);
      if (res.statusCode === 429) retryAfter = res.headers['retry-after'];
    }
    assert.deepEqual(statuses, [400, 400, 400, 429]);
    assert.ok(retryAfter !== undefined, '429 harus membawa retry-after');
    await app.close();
  })();
});

// ---------------------------------------------------------------------------
// 6. /login GET + next sanitization (pendukung consent redirect)
// ---------------------------------------------------------------------------

test('P0-2 /login: GET render form; POST mengembalikan next yang tersanitasi', () =>
  withEnv({ OMNIGATE_OAUTH_CLIENTS: undefined }, async () => {
    const { app } = makeApp();

    const get = await app.inject({ method: 'GET', url: '/login' });
    assert.equal(get.statusCode, 200);
    assert.match(get.headers['content-type'] as string, /text\/html/);
    assert.match(get.body, /GATE/);

    const post = (next: string) =>
      app.inject({
        method: 'POST',
        url: '/login',
        headers: { 'content-type': 'application/json' },
        payload: { token: ADMIN_TOKEN, next },
      });

    const good = await post('/authorize?client_id=x');
    assert.equal(good.statusCode, 200);
    assert.equal(JSON.parse(good.body).next, '/authorize?client_id=x');
    assert.ok((good.headers['set-cookie'] as string).includes('ogn_dash='));

    // open-redirect attempts -> fallback '/'
    for (const bad of ['//evil.com', 'https://evil.com', '/\\evil', 'javascript:alert(1)', '']) {
      const res = await post(bad);
      assert.equal(JSON.parse(res.body).next, '/', `next='${bad}' harus fallback '/'`);
    }
  }));
