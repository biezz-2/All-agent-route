import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { config as dotenvConfig } from 'dotenv';
import type { ServerOptions as HttpsServerOptions } from 'node:https';
import { initDatabase, getOmniGateDir } from './db/schema.js';
import { GatewayCore } from './core/gateway.js';
import { createOmniGateMcpServer } from './mcp/server.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { UpstreamConnector } from './upstream/connector.js';
import { loadUpstreamConfigs } from './config/upstreamServers.js';
import {
  registerSkills,
  skillExecutor,
  supabaseSkillExecutor,
  SKILLS_SERVER_ID,
  SUPABASE_SKILLS_SERVER_ID,
} from './skills/registry.js';
import type { SkillEntry, SupabaseSkillToolEntry } from './skills/registry.js';
import { createSupabaseSkillStore } from './skills/supabaseStore.js';
import type { SupabaseSkillStore } from './skills/supabaseStore.js';
import { syncSkillsToSupabase, formatSkillsSyncSummary } from './skills/supabaseSync.js';
import {
  OPS_SERVER_ID,
  registerServerOpsTools,
  createServerOpsExecutor,
} from './ops/serverOps.js';
import { startHttpTransport } from './transport/http.js';
import type { AuthenticatedClient } from './transport/http.js';
import { ServerRuntime } from './core/serverRuntime.js';

const CONNECT_TIMEOUT_HTTP_MS = 150_000;
// stdio upstream (uvx/npx cold start) bisa butuh waktu lama — jangan diputus.
// Harus > requestTimeoutMs initialize + listTools (2 x 120s) + margin.
const CONNECT_TIMEOUT_STDIO_MS = 300_000;
// Pre-connect supabase di bootstrap: jangan biarkan Supabase hang menahan
// kesiapan transport utama (HTTP listen / stdio initialize).
const SUPABASE_PRECONNECT_TIMEOUT_MS = 20_000;

type SkillExecutorFn = (serverId: string, toolName: string) => Promise<string>;

interface Boot {
  db: ReturnType<typeof initDatabase>;
  gateway: GatewayCore;
  connectors: Map<string, UpstreamConnector>;
  serverRuntime: ServerRuntime;
  skillCount: number;
  skills: SkillEntry[];
  skillStore: SupabaseSkillStore | null;
  supabaseTools: SupabaseSkillToolEntry[];
  /** Hasil fetch katalog saat bootstrap — false = supabase-skills mode lokal-saja. */
  catalogOkAtBoot: boolean;
  /** Executor yang bisa di-rebuild saat katalog supabase di-refresh. */
  execRef: { local: SkillExecutorFn; supabase: SkillExecutorFn | null };
  createMcpServer: (
    client?: AuthenticatedClient,
    sessionRef?: { current?: string }
  ) => ReturnType<typeof createOmniGateMcpServer>;
}

/**
 * Bootstrap bersama untuk mode stdio dan http: DB, gateway, upstream
 * connectors, skill registry, dan factory MCP server per-sesi.
 */
async function bootstrap(): Promise<Boot> {
  const db = initDatabase();
  const gateway = new GatewayCore(db);

  // --- Upstream MCP servers (Hermes config + omnigate.servers.yaml) ---
  const configs = await loadUpstreamConfigs();
  const connectors = new Map<string, UpstreamConnector>();

  // Sumber tepercaya (config lokal user) -> autoApprove agar langsung usable;
  // rug-pull tetap terproteksi via hash pinning + LOCKED_PENDING_REVIEW.
  // Override per-server via omnigate.servers.yaml `autoApprove: false`.
  for (const cfg of configs) {
    if (cfg.autoApprove === undefined) cfg.autoApprove = true;
    const conn = new UpstreamConnector(cfg, { gateway, db });
    connectors.set(conn.serverId, conn);
  }
  // Boot reconciliation SETELAH connectors dibangun: id efektif = serverId.
  reconcileBootServers(db, gateway, new Set(connectors.keys()));

  // --- Local skills (SKILL.md registry) + katalog Supabase ---
  const supabaseConn = connectors.get('supabase');
  // Katalog Supabase butuh connector 'connected' (callTool execute_sql);
  // connect() idempotent — connectUpstreams() nanti mengembalikan client sama.
  if (supabaseConn) {
    try {
      const timeout = new Promise<never>((_, rej) =>
        setTimeout(
          () => rej(new Error(`pre-connect timeout ${SUPABASE_PRECONNECT_TIMEOUT_MS}ms`)),
          SUPABASE_PRECONNECT_TIMEOUT_MS
        )
      );
      await Promise.race([supabaseConn.connect(), timeout]);
    } catch (err) {
      process.stderr.write(
        `[OmniGate] supabase upstream pre-connect failed: ${err instanceof Error ? err.message : String(err)}\n`
      );
      try {
        await supabaseConn.disconnect();
      } catch {
        // abaikan
      }
    }
  }
  // Jalur internal trusted: bypass tier gate, TAPI tetap diaudit —
  // auditInternal mencatat sha256+bytes per query, bukan konten.
  const skillStore = supabaseConn
    ? createSupabaseSkillStore(supabaseConn, 'supabase', (e) => {
        try {
          gateway.auditInternal(
            'supabase::execute_sql',
            { sha256: e.queryHash, bytes: e.queryBytes, attempts: e.attempts },
            e.ok ? 'SUCCESS' : 'ERROR'
          );
        } catch {
          // audit tidak boleh menjatuhkan sync
        }
      })
    : null;
  const { registered: skillCount, skills, supabaseTools, catalogOk } = await registerSkills(
    gateway,
    db,
    undefined,
    { supabaseStore: skillStore }
  );
  const execRef: Boot['execRef'] = {
    local: skillExecutor(skills),
    supabase: skillStore ? supabaseSkillExecutor(skillStore, supabaseTools) : null,
  };

  // --- Built-in server ops tools (host management, no upstream spawn) ---
  registerServerOpsTools(gateway, db);
  const opsExecutor = createServerOpsExecutor({ gateway });

  // --- Executor dispatcher (shared oleh semua sesi/koneksi) ---
  const upstreamExecutor = async (
    serverId: string,
    toolName: string,
    args: Record<string, unknown>
  ): Promise<string> => {
    if (serverId === SKILLS_SERVER_ID) {
      return execRef.local(serverId, toolName);
    }
    if (serverId === SUPABASE_SKILLS_SERVER_ID && execRef.supabase) {
      return execRef.supabase(serverId, toolName);
    }
    const conn = connectors.get(serverId);
    if (!conn) {
      throw new Error(`E_UPSTREAM_UNKNOWN_SERVER: Tidak ada connector untuk server '${serverId}'.`);
    }
    const res = await conn.callTool(toolName, args);
    if (res.isError) {
      throw new Error(`UPSTREAM_TOOL_ERROR [${serverId}::${toolName}]: ${res.text.slice(0, 4000)}`);
    }
    return res.text;
  };

  const serverRuntime = new ServerRuntime({ db, gateway, connectors });

  return {
    db,
    gateway,
    connectors,
    serverRuntime,
    skillCount,
    skills,
    skillStore,
    supabaseTools,
    catalogOkAtBoot: catalogOk,
    execRef,
    createMcpServer: (client?: AuthenticatedClient, sessionRef?: { current?: string }) =>
      createOmniGateMcpServer(
        gateway,
        async (serverId, toolName, args) => {
          if (serverId === OPS_SERVER_ID) {
            // stdio (client undefined) = trusted local -> isAdmin true.
            return opsExecutor(toolName, args, {
              clientId: client?.id ?? 'system',
              sessionId: sessionRef?.current,
              isAdmin: client ? client.permissions.includes('ADMIN') : true,
            });
          }
          return upstreamExecutor(serverId, toolName, args);
        },
        {
          serverRuntime,
          clientPermissions: client?.permissions,
          clientId: client?.id,
          sessionRef,
        }
      ),
  };
}

/**
 * Sinkronisasi skill -> Supabase (fire-and-forget) setelah upstream
 * connect; no-op bila tidak ada connector 'supabase'.
 */
function syncSkillsBackground(boot: Boot): void {
  if (!boot.skillStore) return;
  const conn = boot.connectors.get('supabase');
  if (conn && !conn.isConnected) {
    process.stderr.write('[OmniGate] skills sync skipped: supabase connector not connected.\n');
    return;
  }
  void syncSkillsToSupabase(boot.skills, boot.skillStore)
    .then((r) => {
      process.stderr.write(`${formatSkillsSyncSummary(r)}\n`);
      for (const f of r.failed.slice(0, 20)) {
        process.stderr.write(`[OmniGate]   failed ${f.slug}: ${f.error}\n`);
      }
    })
    .catch((err) =>
      process.stderr.write(
        `[OmniGate] skills sync failed: ${err instanceof Error ? err.message : String(err)}\n`
      )
    );
}

let skillsRefreshInFlight = false;
/**
 * Re-fetch katalog Supabase + daftarkan ulang tool skill + rebuild executor.
 * Dipanggil saat connector 'supabase' pulih (reaper) — tanpa ini daemon yang
 * boot saat Supabase down akan stuck mode lokal-saja sampai restart.
 */
async function refreshSupabaseSkills(boot: Boot): Promise<void> {
  if (!boot.skillStore || skillsRefreshInFlight) return;
  skillsRefreshInFlight = true;
  try {
    const res = await registerSkills(boot.gateway, boot.db, undefined, {
      supabaseStore: boot.skillStore,
    });
    boot.skills = res.skills;
    boot.execRef.local = skillExecutor(res.skills);
    if (res.catalogOk) {
      boot.supabaseTools = res.supabaseTools;
      boot.execRef.supabase = supabaseSkillExecutor(boot.skillStore, res.supabaseTools);
      process.stderr.write(
        `[OmniGate] supabase skills catalog refreshed: ${res.supabaseTools.length} tools.\n`
      );
      syncSkillsBackground(boot);
    } else {
      process.stderr.write('[OmniGate] supabase catalog refresh failed; keeping previous tools.\n');
    }
  } catch (err) {
    process.stderr.write(
      `[OmniGate] supabase skills refresh failed: ${err instanceof Error ? err.message : String(err)}\n`
    );
  } finally {
    skillsRefreshInFlight = false;
  }
}

const CONNECT_CONCURRENCY = 4;

async function connectWithTimeout(conn: UpstreamConnector): Promise<void> {
  const timeoutMs = conn.transportType === 'stdio' ? CONNECT_TIMEOUT_STDIO_MS : CONNECT_TIMEOUT_HTTP_MS;
  const timeout = new Promise<never>((_, rej) =>
    setTimeout(() => rej(new Error(`connect timeout ${timeoutMs}ms`)), timeoutMs)
  );
  await Promise.race([conn.connect(), timeout]);
}

/**
 * Connect seluruh upstream dengan bounded concurrency di background.
 * Server gagal -> DEGRADED (diblokir gate C6), tidak mematikan daemon.
 */
async function connectUpstreams(db: Boot['db'], connectors: Boot['connectors']): Promise<void> {
  const failed = new Map<string, Error>();
  const entries = [...connectors.entries()];
  let idx = 0;
  const worker = async () => {
    while (idx < entries.length) {
      const [id, conn] = entries[idx++];
      try {
        await connectWithTimeout(conn);
        process.stderr.write(`[OmniGate] upstream '${id}' connected.\n`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        process.stderr.write(`[OmniGate] upstream '${id}' FAILED: ${msg}\n`);
        failed.set(id, err instanceof Error ? err : new Error(msg));
        try {
          await conn.disconnect();
          db.prepare(
            `INSERT INTO servers (id, display_name, transport, status)
             VALUES (?, ?, 'unknown', 'DEGRADED')
             ON CONFLICT(id) DO UPDATE SET status = 'DEGRADED', updated_at = CURRENT_TIMESTAMP`
          ).run(id, id);
        } catch {
          // abaikan — server mungkin belum pernah upsert
        }
      }
    }
  };
  await Promise.all(
    Array.from({ length: Math.min(CONNECT_CONCURRENCY, entries.length) }, () => worker())
  );

  // Satu retry pass untuk upstream gagal (server remote kadang cold-start
  // atau restart — mis. supabase docker, ouroboros uvx resolve environment).
  if (failed.size > 0) {
    process.stderr.write(`[OmniGate] retrying ${failed.size} failed upstream(s) once...\n`);
    await new Promise((r) => setTimeout(r, 10_000));
    let ridx = 0;
    const retryIds = [...failed.keys()];
    const retryWorker = async () => {
      while (ridx < retryIds.length) {
        const id = retryIds[ridx++];
        const conn = connectors.get(id);
        if (!conn) continue;
        try {
          await connectWithTimeout(conn);
          process.stderr.write(`[OmniGate] upstream '${id}' connected on retry.\n`);
          db.prepare(`UPDATE servers SET status='ACTIVE', updated_at=CURRENT_TIMESTAMP WHERE id=?`).run(id);
        } catch (err) {
          const msg = err instanceof Error ? err.message : String(err);
          process.stderr.write(`[OmniGate] upstream '${id}' retry FAILED: ${msg}\n`);
        }
      }
    };
    await Promise.all(
      Array.from({ length: Math.min(CONNECT_CONCURRENCY, retryIds.length) }, () => retryWorker())
    );
  }
  process.stderr.write('[OmniGate] upstream sync complete.\n');
}

/**
 * Boot reconciliation: server/tools yang masih ACTIVE di DB tapi sudah tidak
 * ada di config upstream (Hermes/YAML) dinonaktifkan agar tidak searchable/
 * executable oleh connector yang sudah tidak ada.
 */
function reconcileBootServers(db: Boot['db'], gateway: GatewayCore, configIds: Set<string>): number {
  const internalIds = new Set([SKILLS_SERVER_ID, SUPABASE_SKILLS_SERVER_ID, OPS_SERVER_ID]);
  const stale = (
    db.prepare(`SELECT id FROM servers WHERE status = 'ACTIVE'`).all() as Array<{ id: string }>
  ).filter((r) => !configIds.has(r.id) && !internalIds.has(r.id));

  if (stale.length === 0) return 0;

  const tx = db.transaction(() => {
    for (const { id } of stale) {
      db.prepare(`UPDATE servers SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE id = ?`).run(id);
      db.prepare(`UPDATE tools SET is_enabled = 0, updated_at = CURRENT_TIMESTAMP WHERE server_id = ?`).run(id);
    }
  });
  tx();
  gateway.reloadIndex();
  process.stderr.write(
    `[OmniGate] boot reconciliation: ${stale.length} stale server(s) disabled: ${stale.map((s) => s.id).join(', ')}\n`
  );
  return stale.length;
}

function connectUpstreamsBackground(
  db: Boot['db'],
  connectors: Boot['connectors'],
  after?: () => void,
  onRecovered?: (serverId: string) => void
): void {
  void connectUpstreams(db, connectors)
    .then(() => {
      after?.();
      startDegradedReaper(db, connectors, onRecovered);
    })
    .catch((err) =>
      process.stderr.write(
        `[OmniGate] connectUpstreams background failed: ${err instanceof Error ? err.message : String(err)}\n`
      )
    );
}

/**
 * Reaper: upstream yang DEGRADED (cold start, upstream restart, network
 * flaky) dicoba ulang berkala — maks 2 concurrent agar tidak spawn-storm.
 * Sukses -> connector upsert ACTIVE sendiri; gagal -> tetap DEGRADED.
 */
const REAPER_INTERVAL_MS = 5 * 60_000;
const REAPER_CONCURRENCY = 2;

function startDegradedReaper(
  db: Boot['db'],
  connectors: Boot['connectors'],
  onRecovered?: (serverId: string) => void
): void {
  let running = false;
  const tick = async () => {
    if (running) return;
    running = true;
    try {
      const degraded = db
        .prepare(`SELECT id FROM servers WHERE status = 'DEGRADED'`)
        .all() as Array<{ id: string }>;
      const queue = degraded
        .map((r) => connectors.get(r.id))
        .filter((c): c is UpstreamConnector => Boolean(c));
      let idx = 0;
      const worker = async () => {
        while (idx < queue.length) {
          const conn = queue[idx++];
          const timeoutMs =
            conn.transportType === 'stdio' ? CONNECT_TIMEOUT_STDIO_MS : CONNECT_TIMEOUT_HTTP_MS;
          try {
            await conn.disconnect();
            const timeout = new Promise<never>((_, rej) =>
              setTimeout(() => rej(new Error(`connect timeout ${timeoutMs}ms`)), timeoutMs)
            );
            await Promise.race([conn.connect(), timeout]);
            process.stderr.write(`[OmniGate] reaper: upstream '${conn.serverId}' recovered.\n`);
            onRecovered?.(conn.serverId);
          } catch (err) {
            process.stderr.write(
              `[OmniGate] reaper: upstream '${conn.serverId}' still failing: ${err instanceof Error ? err.message : String(err)}\n`
            );
          }
        }
      };
      await Promise.all(
        Array.from({ length: Math.min(REAPER_CONCURRENCY, queue.length) }, () => worker())
      );
    } finally {
      running = false;
    }
  };
  const timer = setInterval(() => void tick(), REAPER_INTERVAL_MS);
  timer.unref();
}

// ---------------------------------------------------------------------------
// HTTP mode: bearer token issuance
// ---------------------------------------------------------------------------

interface HttpTokens {
  agent: string;
  admin: string;
}

const AGENT_CLIENT_ID = 'omnigate-http-agent';
const ADMIN_CLIENT_ID = 'omnigate-http-admin';

function hashToken(token: string): string {
  return crypto.createHash('sha256').update(token, 'utf8').digest('hex');
}

function upsertToken(db: Boot['db'], id: string, name: string, token: string, permissions: string): void {
  db.prepare(
    `INSERT INTO client_tokens (id, client_name, token_hash, permissions)
     VALUES (?, ?, ?, ?)
     ON CONFLICT(id) DO UPDATE SET
       client_name = excluded.client_name,
       token_hash = excluded.token_hash,
       permissions = excluded.permissions`
  ).run(id, name, hashToken(token), permissions);
}

/**
 * Pastikan token HTTP ada: baca ~/.omnigate/http-tokens.json bila ada,
 * kalau tidak generate pasangan baru (agent=AGENT, admin=ADMIN), simpan
 * hash ke client_tokens, dan tulis plaintext ke file mode 0600.
 * File hanya ditulis saat generate — token tidak bisa dipulihkan dari hash.
 */
function ensureHttpTokens(db: Boot['db']): HttpTokens {
  const file = path.join(getOmniGateDir(), 'http-tokens.json');
  try {
    const saved = JSON.parse(fs.readFileSync(file, 'utf8')) as Partial<HttpTokens>;
    if (saved.agent && saved.admin) {
      upsertToken(db, AGENT_CLIENT_ID, 'OmniGate HTTP Agent', saved.agent, 'AGENT');
      upsertToken(db, ADMIN_CLIENT_ID, 'OmniGate HTTP Admin', saved.admin, 'ADMIN');
      return { agent: saved.agent, admin: saved.admin };
    }
  } catch {
    // file belum ada / korup -> generate baru
  }

  const tokens: HttpTokens = {
    agent: `ogn_${crypto.randomBytes(24).toString('base64url')}`,
    admin: `ogn_${crypto.randomBytes(24).toString('base64url')}`,
  };
  upsertToken(db, AGENT_CLIENT_ID, 'OmniGate HTTP Agent', tokens.agent, 'AGENT');
  upsertToken(db, ADMIN_CLIENT_ID, 'OmniGate HTTP Admin', tokens.admin, 'ADMIN');
  fs.writeFileSync(file, JSON.stringify(tokens, null, 2) + '\n', { mode: 0o600 });
  fs.chmodSync(file, 0o600);
  return tokens;
}

function parseCsvEnv(value: string | undefined): string[] {
  return (value ?? '')
    .split(',')
    .map((item) => item.trim())
    .filter(Boolean);
}

function loadTlsOptions(): HttpsServerOptions | undefined {
  const certPath = process.env.OMNIGATE_TLS_CERT;
  const keyPath = process.env.OMNIGATE_TLS_KEY;
  const caPath = process.env.OMNIGATE_TLS_CA;
  const passphrase = process.env.OMNIGATE_TLS_PASSPHRASE;
  if (!certPath && !keyPath && !caPath && !passphrase) return undefined;
  if (!certPath || !keyPath) {
    throw new Error('OMNIGATE_TLS_CERT and OMNIGATE_TLS_KEY must be set together for HTTPS.');
  }
  return {
    cert: fs.readFileSync(certPath),
    key: fs.readFileSync(keyPath),
    ca: caPath ? fs.readFileSync(caPath) : undefined,
    passphrase: passphrase || undefined,
  };
}

function validatePublicUrl(publicUrl: string | undefined): void {
  if (!publicUrl) return;
  try {
    const url = new URL(publicUrl);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') {
      throw new Error('unsupported protocol');
    }
  } catch {
    throw new Error(`OMNIGATE_PUBLIC_URL must be a valid http(s) origin, got '${publicUrl}'.`);
  }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/**
 * Muat ~/.omnigate/secrets.env (bila ada) ke process.env — override:false
 * agar env shell/PM2 tetap menang. File mode >0600 memicu warning stderr;
 * isi file TIDAK PERNAH di-print.
 */
function loadOmniGateSecrets(): void {
  const file = path.join(getOmniGateDir(), 'secrets.env');
  if (!fs.existsSync(file)) return;
  try {
    const st = fs.statSync(file);
    if ((st.mode & 0o077) !== 0) {
      process.stderr.write(
        '[OmniGate] WARNING: ~/.omnigate/secrets.env permissions are more permissive than 0600. ' +
          'Run: chmod 600 ~/.omnigate/secrets.env\n'
      );
    }
    dotenvConfig({ path: file, override: false });
  } catch (err) {
    process.stderr.write(
      `[OmniGate] secrets.env load failed: ${err instanceof Error ? err.message : String(err)}\n`
    );
  }
}

async function main() {
  loadOmniGateSecrets();
  const mode =
    process.env.OMNIGATE_TRANSPORT ?? (process.argv.includes('--http') ? 'http' : 'stdio');
  const boot = await bootstrap();

  // Artifact TTL sweeper: bersihkan artefak >24 jam tiap jam.
  const artifactSweeper = setInterval(() => {
    try {
      const n = boot.gateway.cleanExpiredArtifacts(24);
      if (n > 0) process.stderr.write(`[OmniGate] artifact sweeper: ${n} expired artifact(s) removed.\n`);
    } catch (err) {
      process.stderr.write(
        `[OmniGate] artifact sweeper failed: ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  }, 60 * 60 * 1000);
  artifactSweeper.unref();

  // Graceful shutdown: PM2 stop/restart jangan meng-yatim-kan upstream
  // stdio child process atau memutus sync di tengah jalan.
  let shuttingDown = false;
  const baseShutdown = async (code: number) => {
    if (shuttingDown) return;
    shuttingDown = true;
    clearInterval(artifactSweeper);
    process.stderr.write('[OmniGate] shutting down...\n');
    try {
      await Promise.allSettled(
        [...boot.connectors.values()].map((c) => c.disconnect())
      );
    } catch {
      // abaikan
    }
    try {
      boot.db.close();
    } catch {
      // abaikan
    }
    process.exit(code);
  };
  // http mode membungkus baseShutdown dengan close fastify.
  let shutdown = baseShutdown;
  process.on('SIGINT', () => void shutdown(0));
  process.on('SIGTERM', () => void shutdown(0));

  // Dipanggil setelah connectUpstreams: bila supabase baru connect di pass
  // biasa/retry (pre-connect bootstrap gagal), katalog + tool belum pernah
  // di-fetch ulang — refresh sekarang, baru sync.
  const afterConnect = () => {
    const conn = boot.connectors.get('supabase');
    if (!boot.catalogOkAtBoot && conn?.isConnected) {
      void refreshSupabaseSkills(boot);
    } else {
      syncSkillsBackground(boot);
    }
  };
  // Dipanggil reaper saat upstream 'supabase' pulih dari DEGRADED.
  const onRecovered = (serverId: string) => {
    if (serverId === 'supabase') void refreshSupabaseSkills(boot);
  };

  // --- One-shot mode: --sync-skills -> sync ke Supabase lalu exit ---
  if (process.argv.includes('--sync-skills')) {
    const conn = boot.connectors.get('supabase');
    if (!boot.skillStore || !conn) {
      process.stderr.write('[OmniGate] no supabase upstream configured; nothing to sync.\n');
      await shutdown(1);
      return;
    }
    try {
      const timeout = new Promise<never>((_, rej) =>
        setTimeout(() => rej(new Error('connect timeout 60s')), 60_000)
      );
      await Promise.race([conn.connect(), timeout]);
    } catch (err) {
      process.stderr.write(
        `[OmniGate] supabase connect failed: ${err instanceof Error ? err.message : String(err)}\n`
      );
      await shutdown(1);
      return;
    }
    const r = await syncSkillsToSupabase(boot.skills, boot.skillStore);
    process.stderr.write(`${formatSkillsSyncSummary(r)}\n`);
    for (const f of r.failed.slice(0, 10)) {
      process.stderr.write(`[OmniGate]   failed ${f.slug}: ${f.error}\n`);
    }
    await shutdown(r.failed.length > 0 || r.aborted ? 1 : 0);
    return;
  }

  if (mode === 'http') {
    const tokens = ensureHttpTokens(boot.db);
    const host = process.env.OMNIGATE_HOST ?? '127.0.0.1';
    const port = Number(process.env.OMNIGATE_PORT ?? '8640');
    const publicUrl = process.env.OMNIGATE_PUBLIC_URL;
    validatePublicUrl(publicUrl);
    const tls = loadTlsOptions();
    let appVersion = '0.1.0';
    try {
      appVersion = (JSON.parse(fs.readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { version?: string }).version ?? appVersion;
    } catch {
      // fallback versi default
    }
    const httpTransport = await startHttpTransport({
      db: boot.db,
      gateway: boot.gateway,
      createMcpServer: boot.createMcpServer,
      version: appVersion,
      host,
      port,
      publicUrl,
      allowedHosts: parseCsvEnv(process.env.OMNIGATE_ALLOWED_HOSTS),
      allowedOrigins: parseCsvEnv(process.env.OMNIGATE_ALLOWED_ORIGINS),
      tls,
      serverRuntime: boot.serverRuntime,
    });
    shutdown = async (code: number) => {
      try {
        await httpTransport.close();
      } catch {
        // abaikan
      }
      await baseShutdown(code);
    };
    connectUpstreamsBackground(boot.db, boot.connectors, afterConnect, onRecovered);
    const bindHost = httpTransport.host === '::' ? '0.0.0.0' : httpTransport.host;
    const endpoint = httpTransport.publicUrl
      ? `${new URL(httpTransport.publicUrl).origin}/mcp`
      : `${httpTransport.protocol}://${bindHost}:${httpTransport.port}/mcp`;
    process.stderr.write(
      `[OmniGate] ${httpTransport.protocol.toUpperCase()} daemon on ${endpoint} ` +
        `(bind ${httpTransport.protocol}://${bindHost}:${httpTransport.port}; ` +
        `${boot.connectors.size} upstreams, ${boot.skillCount} skills). ` +
        `Tokens: ${getOmniGateDir()}/http-tokens.json\n`
    );
    void tokens; // token ada di DB + file; tidak di-print ke log
    return; // Fastify listen menjaga proses tetap hidup
  }

  // --- Mode stdio (default): satu instance per klien ---
  const mcpServer = boot.createMcpServer();
  const transport = new StdioServerTransport();
  await mcpServer.connect(transport);

  process.stderr.write(
    `[OmniGate] Daemon started on stdio. ${boot.connectors.size} upstream MCP servers configured, ` +
      `${boot.skillCount} local skills registered.\n`
  );

  connectUpstreamsBackground(boot.db, boot.connectors, afterConnect, onRecovered);
}

main().catch((err) => {
  process.stderr.write(`[OmniGate Fatal] ${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(1);
});
