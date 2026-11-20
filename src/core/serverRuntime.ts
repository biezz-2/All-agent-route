/**
 * ServerRuntime — manajemen upstream MCP server secara runtime (hot-reload).
 *
 * Operasi add/update/remove/enable/disable:
 *   1. Persist ke `~/.omnigate/servers.yaml` (canonical; survive restart).
 *   2. Update connectors map + DB `servers` row.
 *   3. connect()/disconnect() connector secara live — tanpa restart daemon.
 *
 * Sumber non-YAML (mis. entry dari ~/.hermes/config.yaml) tetap bisa di-disable
 * via DB status, tapi enable/add selalu menulis ke servers.yaml agar permanen.
 */

import type Database from 'better-sqlite3';
import { GatewayCore } from '../core/gateway.js';
import { UpstreamConnector } from '../upstream/connector.js';
import type { UpstreamServerConfig } from '../upstream/connector.js';
import { entryToConfig, expandEnvDeep } from '../config/upstreamServers.js';
import {
  defaultServersYamlPath,
  readServerEntry,
  readServersDoc,
  removeServerEntry,
  setServerEntryEnabled,
  upsertServerEntry,
  type ServerYamlEntry,
} from '../config/serverStore.js';
import {
  defaultHistoryDir,
  listServerHistory,
  restoreServersYamlSnapshot,
  snapshotServersYaml,
  type HistoryEntry,
} from '../config/serverHistory.js';

const IDENTIFIER_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const VALID_TIERS = new Set([0, 1, 2]);

export interface ServerRuntimeDeps {
  db: Database.Database;
  gateway: GatewayCore;
  connectors: Map<string, UpstreamConnector>;
  yamlPath?: string;
  /** Direktori snapshot history. Default ~/.omnigate/server-history. */
  historyDir?: string;
  /** Timeout connect per transport (ms). Default: stdio 300s, http 150s. */
  connectTimeoutMs?: { stdio?: number; http?: number };
}

export interface ServerListItem {
  id: string;
  display_name: string;
  transport: string | null;
  url: string | null;
  status: string;
  connected: boolean;
  managed: boolean; // true = ada entry di servers.yaml (persisten lintas restart)
}

export class ServerRuntime {
  private readonly db: Database.Database;
  private readonly gateway: GatewayCore;
  private readonly connectors: Map<string, UpstreamConnector>;
  private readonly yamlPath: string;
  private readonly historyDir: string;
  private readonly timeouts: { stdio: number; http: number };

  constructor(deps: ServerRuntimeDeps) {
    this.db = deps.db;
    this.gateway = deps.gateway;
    this.connectors = deps.connectors;
    this.yamlPath = deps.yamlPath ?? defaultServersYamlPath();
    this.historyDir = deps.historyDir ?? defaultHistoryDir();
    this.timeouts = {
      stdio: deps.connectTimeoutMs?.stdio ?? 300_000,
      http: deps.connectTimeoutMs?.http ?? 150_000,
    };
  }

  // ------------------------------------------------------------------
  // Read
  // ------------------------------------------------------------------

  public list(): ServerListItem[] {
    const rows = this.db
      .prepare('SELECT id, display_name, transport, url, status FROM servers ORDER BY id')
      .all() as Array<{ id: string; display_name: string; transport: string | null; url: string | null; status: string }>;
    return rows.map((r) => ({
      id: r.id,
      display_name: r.display_name,
      transport: r.transport,
      url: r.url,
      status: r.status,
      connected: this.connectors.get(r.id)?.isConnected ?? false,
      managed: readServerEntry(r.id, this.yamlPath) !== undefined,
    }));
  }

  public getYamlEntry(id: string): ServerYamlEntry | undefined {
    return readServerEntry(id, this.yamlPath);
  }

  // ------------------------------------------------------------------
  // History (snapshot/rollback)
  // ------------------------------------------------------------------

  /** Snapshot servers.yaml SEBELUM mutasi — history "git" untuk rollback. */
  private snapshot(reason: string): void {
    try {
      snapshotServersYaml(reason, this.yamlPath, this.historyDir);
    } catch (err) {
      // History gagal tidak boleh menggagalkan mutasi utama, tapi tetap log.
      process.stderr.write(
        `[OmniGate] server history snapshot failed (${reason}): ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  }

  /** Daftar snapshot history, terbaru dulu. */
  public history(): HistoryEntry[] {
    return listServerHistory(this.historyDir);
  }

  /**
   * Rollback ke snapshot: restore servers.yaml lalu resync seluruh upstream
   * managed — connector di-rebuild hanya untuk entry yang berubah (skip yang
   * identik + masih connected), sisanya disconnect/disable.
   */
  public async rollback(snapshotFile: string): Promise<{ restored: string; servers: ServerListItem[] }> {
    // Snapshot state pra-rollback dulu — rollback itu sendiri bisa di-undo.
    this.snapshot(`rollback:${snapshotFile}`);
    const before = readServersDoc(this.yamlPath).servers ?? {};
    restoreServersYamlSnapshot(snapshotFile, this.yamlPath, this.historyDir);
    await this.resyncFromYaml(before);
    return { restored: snapshotFile, servers: this.list() };
  }

  /**
   * Samakan runtime dengan isi servers.yaml setelah rollback:
   * - id yang hilang dari yaml -> disconnect + DISABLED (bukan delete; audit).
   * - entry enabled -> reconnect hanya bila entry berubah / connector mati.
   * - entry enabled=false -> pastikan connector mati + row DISABLED.
   */
  private async resyncFromYaml(before: Record<string, ServerYamlEntry>): Promise<void> {
    const after = readServersDoc(this.yamlPath).servers ?? {};
    const afterIds = new Set(Object.keys(after));

    for (const id of Object.keys(before)) {
      if (afterIds.has(id)) continue;
      await this.disconnect(id);
      this.connectors.delete(id);
      this.db
        .prepare(`UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE server_id = ?`)
        .run(id);
      this.db
        .prepare(`UPDATE servers SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE id = ?`)
        .run(id);
    }

    for (const [id, entry] of Object.entries(after)) {
      const enabled = entry.enabled !== false;
      const unchanged =
        before[id] !== undefined && JSON.stringify(before[id]) === JSON.stringify(entry);
      const conn = this.connectors.get(id);

      if (!enabled) {
        if (conn) {
          await this.disconnect(id);
          this.connectors.delete(id);
        }
        this.db
          .prepare(
            `INSERT INTO servers (id, display_name, transport, status)
             VALUES (?, ?, ?, 'DISABLED')
             ON CONFLICT(id) DO UPDATE SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP`
          )
          .run(id, entry.displayName ?? id, entry.url ? 'streamable-http' : 'stdio');
        continue;
      }

      if (unchanged && conn?.isConnected) continue; // tidak berubah -> skip reconnect

      if (conn) {
        await this.disconnect(id);
        this.connectors.delete(id);
      }
      const cfg = entryToConfig(id, expandEnvDeep(entry));
      if (!cfg) continue;
      const next = this.makeConnector(cfg);
      this.connectors.set(next.serverId, next);
      try {
        await this.connectNow(next.serverId, next);
      } catch {
        // connectNow sudah menandai DEGRADED
      }
    }
    this.gateway.reloadIndex();
  }

  // ------------------------------------------------------------------
  // Validation & normalisasi input
  // ------------------------------------------------------------------

  private normalizeId(raw: unknown): string {
    // Fail-closed: id tidak pernah di-sanitize diam-diam — menyimpang dari
    // charset identifier gateway berarti reject (konsisten dgn parseToolId).
    if (typeof raw !== 'string' || !raw.trim()) {
      throw new Error('E_INVALID_SERVER_ID: id wajib string non-kosong.');
    }
    const id = raw.trim();
    if (!IDENTIFIER_RE.test(id)) {
      throw new Error(`E_INVALID_SERVER_ID: '${raw}' tidak valid (charset [A-Za-z0-9._-], mulai alfanumerik).`);
    }
    return id;
  }

  /**
   * Validasi body add/update -> entry YAML yang aman. Hanya field dikenal
   * yang dibawa; command/url mutually exclusive.
   */
  private normalizeEntry(body: Record<string, unknown>, existing?: ServerYamlEntry): ServerYamlEntry {
    const src: Record<string, unknown> = { ...(existing ?? {}), ...body };
    const entry: ServerYamlEntry = {};

    const str = (v: unknown): string | undefined =>
      typeof v === 'string' && v.trim() ? v : undefined;
    const num = (v: unknown): number | undefined =>
      typeof v === 'number' && Number.isFinite(v) ? v : undefined;
    const bool = (v: unknown): boolean | undefined => (typeof v === 'boolean' ? v : undefined);
    const strMap = (v: unknown): Record<string, string> | undefined => {
      if (!v || typeof v !== 'object' || Array.isArray(v)) return undefined;
      const out: Record<string, string> = {};
      for (const [k, val] of Object.entries(v as Record<string, unknown>)) {
        if (typeof val === 'string') out[k] = val;
      }
      return Object.keys(out).length ? out : undefined;
    };

    if (src.displayName !== undefined) entry.displayName = str(src.displayName);
    if (src.command !== undefined) entry.command = str(src.command);
    if (src.cwd !== undefined) entry.cwd = str(src.cwd);
    if (src.url !== undefined) entry.url = str(src.url);
    if (src.auth !== undefined) entry.auth = str(src.auth);
    if (src.type !== undefined) entry.type = str(src.type);
    if (src.enabled !== undefined) entry.enabled = bool(src.enabled);
    if (src.autoApprove !== undefined) entry.autoApprove = bool(src.autoApprove);
    if (src.timeout !== undefined) entry.timeout = num(src.timeout);
    if (src.requestTimeoutMs !== undefined) entry.requestTimeoutMs = num(src.requestTimeoutMs);
    if (src.defaultTier !== undefined) {
      const t = num(src.defaultTier);
      if (t !== undefined && !VALID_TIERS.has(t)) {
        throw new Error(`E_INVALID_SERVER_CONFIG: defaultTier harus 0, 1, atau 2.`);
      }
      entry.defaultTier = t;
    }
    if (src.args !== undefined) {
      if (!Array.isArray(src.args) || src.args.some((a) => typeof a !== 'string')) {
        throw new Error('E_INVALID_SERVER_CONFIG: args harus array of string.');
      }
      entry.args = src.args as string[];
    }
    const env = strMap(src.env);
    if (env) entry.env = env;
    const headers = strMap(src.headers);
    if (headers) entry.headers = headers;

    const hasCommand = !!entry.command;
    const hasUrl = !!entry.url;
    if (hasCommand === hasUrl) {
      throw new Error('E_INVALID_SERVER_CONFIG: tepat satu dari `command` (stdio) atau `url` (streamable-http) wajib diisi.');
    }
    if (hasUrl) {
      try {
        const u = new URL(entry.url!);
        if (u.protocol !== 'http:' && u.protocol !== 'https:') throw new Error('bad protocol');
      } catch {
        throw new Error(`E_INVALID_SERVER_CONFIG: url '${entry.url}' bukan http(s) URL valid.`);
      }
    }
    return entry;
  }

  // ------------------------------------------------------------------
  // Connector lifecycle
  // ------------------------------------------------------------------

  private makeConnector(cfg: UpstreamServerConfig): UpstreamConnector {
    const conn = new UpstreamConnector(cfg, { gateway: this.gateway, db: this.db });
    // Sumber runtime = config tepercaya (sudah lewat admin gate) -> autoApprove
    // default true seperti loader bootstrap, override via entry.autoApprove.
    if (cfg.autoApprove === undefined) cfg.autoApprove = true;
    return conn;
  }

  private timeoutFor(conn: UpstreamConnector): number {
    return conn.transportType === 'stdio' ? this.timeouts.stdio : this.timeouts.http;
  }

  /** Connect connector; throw jika gagal. Server row di-upsert ACTIVE/DEGRADED oleh connector. */
  private async connectNow(id: string, conn: UpstreamConnector): Promise<void> {
    const timeoutMs = this.timeoutFor(conn);
    try {
      const timeout = new Promise<never>((_, rej) =>
        setTimeout(() => rej(new Error(`connect timeout ${timeoutMs}ms`)), timeoutMs)
      );
      await Promise.race([conn.connect(), timeout]);
      process.stderr.write(`[OmniGate] runtime upstream '${id}' connected.\n`);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      process.stderr.write(`[OmniGate] runtime upstream '${id}' FAILED: ${msg}\n`);
      try {
        await conn.disconnect();
      } catch {
        // abaikan
      }
      this.db
        .prepare(
          `INSERT INTO servers (id, display_name, transport, status)
           VALUES (?, ?, 'unknown', 'DEGRADED')
           ON CONFLICT(id) DO UPDATE SET status = 'DEGRADED', updated_at = CURRENT_TIMESTAMP`
        )
        .run(id, id);
      throw err;
    }
  }

  /**
   * Rebuild connector dari entry YAML; fallback ke baris DB untuk server
   * non-managed (mis. asal Hermes yang di-disable lalu di-enable — entry
   * yaml-nya hanya tombstone `{enabled:false}` tanpa command/url).
   */
  private connectorFromYaml(id: string): UpstreamConnector {
    const entry = readServerEntry(id, this.yamlPath);
    let cfg = entry ? entryToConfig(id, expandEnvDeep(entry)) : null;
    if (!cfg) {
      const dbEntry = this.entryFromDb(id);
      if (dbEntry) cfg = entryToConfig(id, expandEnvDeep(dbEntry));
    }
    if (!cfg) {
      throw new Error(`E_SERVER_NOT_FOUND: '${id}' tidak ada di ${this.yamlPath} maupun registry DB.`);
    }
    const conn = this.makeConnector(cfg);
    this.connectors.set(conn.serverId, conn);
    return conn;
  }

  // ------------------------------------------------------------------
  // Mutations
  // ------------------------------------------------------------------

  /**
   * Tambah server baru. Menulis servers.yaml dulu (persisten), lalu connect
   * live. Kembalikan { id, status } — status 'ACTIVE' | 'DEGRADED' | 'DISABLED'.
   */
  /** Derivasi id stabil dari entry (http:<url> / stdio:<command> <args>). */
  private deriveId(entry: ServerYamlEntry): string {
    const raw = entry.url
      ? `http:${entry.url}`
      : `stdio:${entry.command ?? ''} ${(entry.args ?? []).join(' ')}`;
    return raw.replace(/[^a-zA-Z0-9._-]/g, '_').slice(0, 128) || 'server';
  }

  public async add(body: Record<string, unknown>): Promise<{ id: string; status: string; managed: true }> {
    const entry = this.normalizeEntry(body);
    const id = this.normalizeId(body.id ?? body.name ?? this.deriveId(entry));
    if (this.connectors.has(id) || this.db.prepare('SELECT 1 FROM servers WHERE id = ?').get(id)) {
      throw new Error(`E_SERVER_EXISTS: server '${id}' sudah terdaftar. Gunakan update.`);
    }
    entry.id = id;
    const enabled = entry.enabled !== false;
    this.snapshot(`add:${id}`);
    upsertServerEntry(id, entry, this.yamlPath);

    if (!enabled) {
      this.db
        .prepare(
          `INSERT INTO servers (id, display_name, transport, status)
           VALUES (?, ?, ?, 'DISABLED')`
        )
        .run(id, entry.displayName ?? id, entry.url ? 'streamable-http' : 'stdio');
      return { id, status: 'DISABLED', managed: true };
    }

    const cfg = entryToConfig(id, expandEnvDeep(entry));
    if (!cfg) throw new Error(`E_INVALID_SERVER_CONFIG: entry '${id}' tidak menghasilkan config valid.`);
    const conn = this.makeConnector(cfg);
    this.connectors.set(conn.serverId, conn);
    try {
      await this.connectNow(conn.serverId, conn);
      return { id: conn.serverId, status: 'ACTIVE', managed: true };
    } catch {
      return { id: conn.serverId, status: 'DEGRADED', managed: true };
    }
  }

  /** Update entry existing — merge partial body ke entry YAML lama lalu reconnect. */
  public async update(id: string, body: Record<string, unknown>): Promise<{ id: string; status: string; managed: true }> {
    const canonical = this.normalizeId(id);
    const existing = this.getYamlEntry(canonical) ?? this.entryFromDb(canonical);
    if (!existing && !this.connectors.has(canonical) && !this.db.prepare('SELECT 1 FROM servers WHERE id=?').get(canonical)) {
      throw new Error(`E_SERVER_NOT_FOUND: '${canonical}'.`);
    }
    // Bila server berasal dari hermes (bukan yaml), update menulis ke yaml —
    // entry yaml menimpa hermes saat boot berikutnya (id sama).
    const merged = this.normalizeEntry(body, existing);
    merged.id = canonical;
    const enabled = merged.enabled !== false;

    await this.disconnect(canonical);
    this.snapshot(`update:${canonical}`);
    upsertServerEntry(canonical, merged, this.yamlPath);

    if (!enabled) {
      this.db.prepare(`UPDATE servers SET status='DISABLED', updated_at=CURRENT_TIMESTAMP WHERE id=?`).run(canonical);
      return { id: canonical, status: 'DISABLED', managed: true };
    }

    const old = this.connectors.get(canonical);
    if (old) this.connectors.delete(canonical);
    const cfg = entryToConfig(canonical, expandEnvDeep(merged));
    if (!cfg) throw new Error(`E_INVALID_SERVER_CONFIG: entry '${canonical}' tidak valid.`);
    const conn = this.makeConnector(cfg);
    this.connectors.set(conn.serverId, conn);
    try {
      await this.connectNow(conn.serverId, conn);
      return { id: conn.serverId, status: 'ACTIVE', managed: true };
    } catch {
      return { id: conn.serverId, status: 'DEGRADED', managed: true };
    }
  }

  /** Hapus server: disconnect, hapus connector, hapus entry yaml, disable rows DB. */
  public async remove(id: string): Promise<{ id: string; removed: true; managed: boolean }> {
    const canonical = this.normalizeId(id);
    const managed = readServerEntry(canonical, this.yamlPath) !== undefined;
    this.snapshot(`remove:${canonical}`);
    const removed = removeServerEntry(canonical, this.yamlPath);
    if (!removed) {
      // Server non-managed (mis. asal Hermes): tulis tombstone enabled:false
      // agar tidak "hidup kembali" dari config sumber saat boot berikutnya.
      upsertServerEntry(canonical, { id: canonical, enabled: false }, this.yamlPath);
    }
    await this.disconnect(canonical);
    this.connectors.delete(canonical);
    // Pertahankan audit trail: tools -> DISABLED, server -> DISABLED.
    // Baris tidak di-delete agar history/audit tetap konsisten.
    this.db.prepare(`UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE server_id = ?`).run(canonical);
    this.db.prepare(`UPDATE servers SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE id = ?`).run(canonical);
    this.gateway.reloadIndex();
    return { id: canonical, removed: true, managed: removed };
  }

  /** Enable: set yaml enabled=true (bila entry ada), rebuild connector bila perlu, connect live. */
  public async enable(id: string): Promise<{ id: string; status: string }> {
    const canonical = this.normalizeId(id);
    if (readServerEntry(canonical, this.yamlPath) !== undefined) this.snapshot(`enable:${canonical}`);
    const hadYaml = setServerEntryEnabled(canonical, true, this.yamlPath);
    if (!hadYaml && !this.connectors.has(canonical) && !this.db.prepare('SELECT 1 FROM servers WHERE id=?').get(canonical)) {
      throw new Error(`E_SERVER_NOT_FOUND: '${canonical}'.`);
    }
    let conn = this.connectors.get(canonical);
    if (!conn || !conn.isConnected) {
      conn = this.connectorFromYaml(canonical);
    }
    try {
      await this.connectNow(canonical, conn);
      return { id: canonical, status: 'ACTIVE' };
    } catch {
      return { id: canonical, status: 'DEGRADED' };
    }
  }

  /** Disable: disconnect live + set status DISABLED + yaml enabled=false (tombstone bila non-managed). */
  public async disable(id: string): Promise<{ id: string; status: 'DISABLED'; managed: boolean }> {
    const canonical = this.normalizeId(id);
    const managed = readServerEntry(canonical, this.yamlPath) !== undefined;
    this.snapshot(`disable:${canonical}`);
    const hadEntry = setServerEntryEnabled(canonical, false, this.yamlPath);
    if (!hadEntry) {
      // Tombstone minimal: loader menghapus config Hermes/berkutnya yang
      // punya id sama, sehingga disable persisten lintas restart.
      upsertServerEntry(canonical, { id: canonical, enabled: false }, this.yamlPath);
    }
    await this.disconnect(canonical);
    this.connectors.delete(canonical);
    this.db.prepare(`UPDATE servers SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE id = ?`).run(canonical);
    return { id: canonical, status: 'DISABLED', managed };
  }

  private async disconnect(id: string): Promise<void> {
    const conn = this.connectors.get(id);
    if (!conn) return;
    try {
      await conn.disconnect();
    } catch {
      // abaikan — proses stdio mungkin sudah mati
    }
  }

  /** Rekonstruksi entry YAML-ish dari baris DB untuk server non-yaml (hermes). */
  private entryFromDb(id: string): ServerYamlEntry | undefined {
    const row = this.db
      .prepare('SELECT transport, command, args, url FROM servers WHERE id = ?')
      .get(id) as { transport: string | null; command: string | null; args: string | null; url: string | null } | undefined;
    if (!row) return undefined;
    const entry: ServerYamlEntry = {};
    if (row.command) {
      entry.command = row.command;
      try {
        const args = JSON.parse(row.args ?? '[]') as unknown;
        if (Array.isArray(args)) entry.args = args.filter((a): a is string => typeof a === 'string');
      } catch {
        // abaikan args korup
      }
    } else if (row.url) {
      entry.url = row.url;
    } else {
      return undefined;
    }
    return entry;
  }
}
