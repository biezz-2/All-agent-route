/**
 * UpstreamConnector — konektor MCP upstream (stdio spawn + streamable-http).
 *
 * Menghubungkan OmniGate ke server MCP eksternal, mem-populate tabel
 * `servers` dan `tools` (via GatewayCore.registerTool), dan meneruskan
 * pemanggilan tools/call ke upstream.
 *
 * TRANSPORT
 *   - `stdio`: lazy spawn child process via StdioClientTransport.
 *     Proses TIDAK di-spawn sampai connect() pertama.
 *   - `streamable-http`: StreamableHTTPClientTransport ke URL upstream.
 *
 * SINKRONISASI TOOLS
 *   connect() -> handshake MCP -> upsert `servers` -> listTools (paginasi)
 *   -> registerTool per tool (fail-closed PENDING_APPROVAL kecuali
 *   autoApprove) -> handler notifications/tools/list_changed (debounced)
 *   -> syncTools() ulang. Rug-pull: hash approved berubah -> gateway
 *   menandai LOCKED_PENDING_REVIEW + is_enabled=0.
 */

import type Database from 'better-sqlite3';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import {
  ToolListChangedNotificationSchema,
  type ToolListChangedNotification,
} from '@modelcontextprotocol/sdk/types.js';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport, getDefaultEnvironment } from '@modelcontextprotocol/sdk/client/stdio.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';
import { GatewayCore } from '../core/gateway.js';
import type { ToolDefinition, ToolTier } from '../core/security.js';

// ---------------------------------------------------------------------------
// Konfigurasi upstream
// ---------------------------------------------------------------------------

export interface UpstreamBaseConfig {
  /** ID stabil untuk baris `servers`. Default: derivasi dari transport+target. */
  id?: string;
  displayName?: string;
  /** Tier default untuk tool tanpa sinyal tier dari anotasi (fail-closed 1). */
  defaultTier?: ToolTier;
  /** Jika true, tool langsung ACTIVE (untuk sumber tepercaya seperti config Hermes). */
  autoApprove?: boolean;
  /**
   * Timeout per-request MCP (initialize/listTools/callTool) dalam ms.
   * Default: stdio 120s (uvx/npx cold start), http 60s.
   */
  requestTimeoutMs?: number;
}

export interface StdioUpstreamConfig extends UpstreamBaseConfig {
  type: 'stdio';
  command: string;
  args?: string[];
  env?: Record<string, string>;
  cwd?: string;
}

export interface StreamableHttpUpstreamConfig extends UpstreamBaseConfig {
  type: 'streamable-http';
  url: string;
  headers?: Record<string, string>;
}

export type UpstreamServerConfig = StdioUpstreamConfig | StreamableHttpUpstreamConfig;

// ---------------------------------------------------------------------------
// Abstraksi client minimal agar test bisa meng-inject fake (tanpa spawn nyata)
// ---------------------------------------------------------------------------

export interface UpstreamToolInfo {
  name: string;
  description?: string;
  inputSchema?: Record<string, unknown>;
  annotations?: Record<string, unknown>;
}

export interface UpstreamClient {
  listTools(
    params?: { cursor?: string },
    options?: { timeout?: number }
  ): Promise<{ tools: UpstreamToolInfo[]; nextCursor?: string }>;
  callTool(
    params: { name: string; arguments?: Record<string, unknown> },
    resultSchema?: unknown,
    options?: unknown
  ): Promise<{ content?: Array<{ type: string; text?: string }>; isError?: boolean; structuredContent?: unknown }>;
  setNotificationHandler(schema: unknown, handler: (n: ToolListChangedNotification) => void | Promise<void>): void;
  close(): Promise<void>;
}

// ---------------------------------------------------------------------------
// Tier derivation dari anotasi MCP
// ---------------------------------------------------------------------------

function deriveTier(info: UpstreamToolInfo, fallback: ToolTier): ToolTier {
  const ann = info.annotations as { readOnlyHint?: boolean; destructiveHint?: boolean } | undefined;
  if (ann?.destructiveHint === true) return 2;
  if (ann?.readOnlyHint === true) return 0;
  return fallback;
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

export interface UpstreamConnectorOptions {
  gateway: GatewayCore;
  db: Database.Database;
  /**
   * Test seam: factory yang menerima Transport dan mengembalikan client.
   * Produksi: default = SDK Client + handshake connect().
   */
  clientFactory?: (transport: Transport) => UpstreamClient;
  /** Debounce untuk re-sync setelah notifications/tools/list_changed. */
  listChangedDebounceMs?: number;
}

export class UpstreamConnector {
  public readonly serverId: string;
  private readonly config: UpstreamServerConfig;
  private readonly gateway: GatewayCore;
  private readonly db: Database.Database;
  private readonly clientFactory?: (transport: Transport) => UpstreamClient;
  private readonly debounceMs: number;

  private client: UpstreamClient | null = null;
  private transport: Transport | null = null;
  private connected = false;
  private resyncTimer: NodeJS.Timeout | null = null;
  /** Mutex: connect() konkuren berbagi satu promise yang sama. */
  private connectPromise: Promise<UpstreamClient> | null = null;
  /** Generasi koneksi — disconnect() membatalkan connect() yang sedang berjalan. */
  private connectGen = 0;

  constructor(config: UpstreamServerConfig, options: UpstreamConnectorOptions) {
    this.config = config;
    this.gateway = options.gateway;
    this.db = options.db;
    this.clientFactory = options.clientFactory;
    this.debounceMs = options.listChangedDebounceMs ?? 250;
    this.serverId = config.id ?? UpstreamConnector.deriveServerId(config);
  }

  /** Tipe transport config ('stdio' | 'streamable-http') — untuk timeout policy. */
  public get transportType(): 'stdio' | 'streamable-http' {
    return this.config.type;
  }

  /** Timeout per-request MCP; stdio upstreams cold-start jauh lebih lambat. */
  private requestTimeoutMs(): number {
    return (
      this.config.requestTimeoutMs ??
      (this.config.type === 'stdio' ? 120_000 : 60_000)
    );
  }

  /** Derivasi ID stabil & aman (charset identifier gateway) dari konfigurasi. */
  public static deriveServerId(config: UpstreamServerConfig): string {
    const raw =
      config.type === 'stdio'
        ? `stdio:${config.command}:${(config.args ?? []).join(' ')}`
        : `http:${config.url}`;
    return raw.replace(/[^a-zA-Z0-9._\-]/g, '_').slice(0, 128);
  }

  /**
   * Lazy connect: spawn/connect TIDAK terjadi sampai method ini dipanggil.
   * Idempotent + concurrency-safe — panggilan konkuren berbagi connect
   * yang sama, tidak spawn transport ganda.
   */
  public connect(): Promise<UpstreamClient> {
    if (this.client && this.connected) return Promise.resolve(this.client);
    if (this.connectPromise) return this.connectPromise;
    this.connectPromise = this.doConnect().finally(() => {
      this.connectPromise = null;
    });
    return this.connectPromise;
  }

  private async doConnect(): Promise<UpstreamClient> {
    const gen = ++this.connectGen;

    const transport = await this.buildTransport(this.config);
    this.transport = transport;

    let client: UpstreamClient;
    try {
      client = this.clientFactory
        ? this.clientFactory(transport)
        : await this.defaultClientFactory(transport);
    } catch (err) {
      // handshake gagal — transport (mis. stdio child) jangan bocor
      this.transport = null;
      try {
        await (transport as unknown as { close?: () => Promise<void> }).close?.();
      } catch {
        // abaikan
      }
      throw err;
    }

    // disconnect() dipanggil saat connect masih berjalan (timeout race,
    // shutdown, reaper) -> client yang baru jadi adalah yatim; tutup.
    if (this.connectGen !== gen || this.transport !== transport) {
      try {
        await client.close();
      } catch {
        // abaikan
      }
      try {
        await (transport as unknown as { close?: () => Promise<void> }).close?.();
      } catch {
        // abaikan
      }
      throw new Error(`E_CONNECT_ABORTED: connect '${this.serverId}' dibatalkan.`);
    }
    this.client = client;

    this.registerListChangedHandler(client);
    this.upsertServerRow('ACTIVE');
    try {
      await this.syncTools();
    } catch (err) {
      this.upsertServerRow('DEGRADED');
      // syncTools gagal -> client/transport setengah jadi harus ditutup,
      // kalau tidak connect() berikutnya menumpuk transport yatim.
      try {
        await client.close();
      } catch {
        // abaikan
      }
      this.client = null;
      this.transport = null;
      throw err;
    }

    this.connected = true;
    return client;
  }

  /** Bangun transport SDK sesuai tipe config. */
  private async buildTransport(config: UpstreamServerConfig): Promise<Transport> {
    if (config.type === 'stdio') {
      return new StdioClientTransport({
        command: config.command,
        args: config.args ?? [],
        env: { ...getDefaultEnvironment(), ...(config.env ?? {}) },
        cwd: config.cwd,
        stderr: 'pipe',
      });
    }
    return new StreamableHTTPClientTransport(new URL(config.url), {
      requestInit: { headers: config.headers ?? {} },
    });
  }

  /** Produksi: SDK Client + handshake connect(transport). */
  private async defaultClientFactory(transport: Transport): Promise<UpstreamClient> {
    const client = new Client(
      { name: 'omnigate-upstream', version: '0.1.0' },
      { capabilities: {} }
    );
    await client.connect(transport, { timeout: this.requestTimeoutMs() });
    return client as unknown as UpstreamClient;
  }

  /** Handler notifications/tools/list_changed -> debounced re-sync (rug-pull path). */
  private registerListChangedHandler(client: UpstreamClient): void {
    client.setNotificationHandler(ToolListChangedNotificationSchema, () => {
      if (this.resyncTimer) clearTimeout(this.resyncTimer);
      this.resyncTimer = setTimeout(() => {
        this.resyncTimer = null;
        void this.syncTools().catch((err) => {
          process.stderr.write(
            `[omnigate:upstream] resync failed for '${this.serverId}': ${err instanceof Error ? err.message : String(err)}\n`
          );
        });
      }, this.debounceMs);
    });
  }

  /** Upsert baris `servers` agar tools.server_id FK valid. */
  private upsertServerRow(status: 'ACTIVE' | 'DEGRADED'): void {
    const cfg = this.config;
    const transport = cfg.type;
    const command = cfg.type === 'stdio' ? cfg.command : null;
    const argsJson = cfg.type === 'stdio' ? JSON.stringify(cfg.args ?? []) : null;
    const url = cfg.type === 'streamable-http' ? cfg.url : null;
    const displayName = cfg.displayName ?? this.serverId;

    this.db
      .prepare(
        `INSERT INTO servers (id, display_name, transport, command, args, url, status)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           display_name = excluded.display_name,
           transport = excluded.transport,
           command = excluded.command,
           args = excluded.args,
           url = excluded.url,
           status = excluded.status,
           updated_at = CURRENT_TIMESTAMP`
      )
      .run(this.serverId, displayName, transport, command, argsJson, url, status);
  }

  /**
   * Ambil seluruh tools via listTools (paginasi cursor) lalu registerTool
   * satu per satu. Tool yang hilang dari upstream ditandai DISABLED.
   */
  public async syncTools(): Promise<{ registered: number; changed: number; removed: string[] }> {
    if (!this.client) {
      throw new Error(`E_UPSTREAM_NOT_CONNECTED: Connector '${this.serverId}' belum connect.`);
    }

    const seen = new Set<string>();
    const seenCursors = new Set<string>();
    let cursor: string | undefined;
    let registered = 0;
    let changed = 0;
    let pages = 0;
    const fallbackTier = (this.config.defaultTier ?? 1) as ToolTier;

    do {
      // Guard: upstream malicious/rusak bisa me-return cursor sama terus
      // atau cursor baru tanpa akhir -> batasi halaman & deteksi pengulangan.
      pages++;
      if (pages > 200) {
        throw new Error(`E_UPSTREAM_CURSOR_LOOP: '${this.serverId}' melebihi 200 halaman listTools.`);
      }
      const page = await this.client.listTools(cursor ? { cursor } : undefined, {
        timeout: this.requestTimeoutMs(),
      });
      for (const info of page.tools ?? []) {
        if (!info.name) continue;
        seen.add(info.name);
        const def: ToolDefinition = {
          name: info.name,
          description: info.description ?? '',
          inputSchema: (info.inputSchema as Record<string, unknown>) ?? {},
          annotations: (info.annotations as Record<string, unknown>) ?? {},
        };
        const tier = deriveTier(info, fallbackTier);
        const res = this.gateway.registerTool(this.serverId, def, {
          tier,
          autoApprove: this.config.autoApprove ?? false,
          // Tool yang hilang-lalu-muncul lagi dengan definisi sama harus
          // hidup kembali — DISABLED di sini stale, bukan keputusan admin.
          reviveDisabled: true,
          // Batch: reloadIndex sekali di akhir, bukan per tool (O(n^2) -> O(n)).
          deferIndexReload: true,
        });
        registered++;
        if (res.status === 'ACTIVE' || res.status === 'LOCKED_PENDING_REVIEW') changed++;
      }
      const next = page.nextCursor;
      if (next && seenCursors.has(next)) {
        throw new Error(`E_UPSTREAM_CURSOR_LOOP: '${this.serverId}' mengembalikan cursor berulang.`);
      }
      if (next) seenCursors.add(next);
      cursor = next;
    } while (cursor);

    // Tool yang hilang dari upstream -> nonaktifkan (bukan dihapus; audit trail).
    const existing = this.db
      .prepare('SELECT name FROM tools WHERE server_id = ?')
      .all(this.serverId) as Array<{ name: string }>;
    const removed: string[] = [];
    for (const row of existing) {
      if (!seen.has(row.name)) {
        this.db
          .prepare(
            `UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP
             WHERE server_id = ? AND name = ?`
          )
          .run(this.serverId, row.name);
        removed.push(row.name);
      }
    }
    if (registered > 0 || removed.length > 0) this.gateway.reloadIndex();

    return { registered, changed, removed };
  }

  /** Teruskan tools/call ke upstream client. */
  public async callTool(
    toolName: string,
    args: Record<string, unknown> = {}
  ): Promise<{ text: string; isError: boolean; structured?: unknown }> {
    if (!this.client || !this.connected) {
      throw new Error(`E_UPSTREAM_NOT_CONNECTED: Connector '${this.serverId}' belum connect.`);
    }
    const res = await this.client.callTool(
      { name: toolName, arguments: args },
      undefined,
      { timeout: this.requestTimeoutMs() }
    );
    const text = (res.content ?? [])
      .map((c) => (c.type === 'text' ? (c.text ?? '') : `[${c.type}]`))
      .join('\n');
    return {
      text: text || (res.structuredContent ? JSON.stringify(res.structuredContent) : ''),
      isError: res.isError === true,
      structured: res.structuredContent,
    };
  }

  /** Status koneksi live — untuk gating pekerjaan background (mis. skills sync). */
  public get isConnected(): boolean {
    return this.connected && this.client !== null;
  }

  /** Tutup client + transport (kill proses stdio / tutup sesi http). */
  public async disconnect(): Promise<void> {
    if (this.resyncTimer) {
      clearTimeout(this.resyncTimer);
      this.resyncTimer = null;
    }
    // Batalkan connect() yang sedang in-flight: generasi naik -> doConnect
    // yang selesai belakangan akan menutup client/transport yatimnya.
    this.connectGen++;
    const transport = this.transport;
    const client = this.client;
    this.client = null;
    this.transport = null;
    this.connected = false;
    try {
      await client?.close();
    } finally {
      try {
        await (transport as unknown as { close?: () => Promise<void> })?.close?.();
      } catch {
        // abaikan
      }
    }
  }
}
