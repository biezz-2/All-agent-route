/**
 * UpstreamConnector — desain konektor MCP upstream (stdio spawn + streamable-http).
 *
 * TUJUAN
 *   Menghubungkan OmniGate ke server MCP eksternal, lalu mem-populate tabel
 *   `servers` dan `tools` (via GatewayCore.registerTool) dan meneruskan
 *   pemanggilan tools/call ke upstream.
 *
 * TRANSPORT
 *   - `stdio`: lazy spawn child process via StdioClientTransport dari
 *     @modelcontextprotocol/sdk. Proses TIDAK di-spawn sampai connect() pertama.
 *   - `streamable-http`: StreamableHTTPClientTransport ke URL upstream.
 *
 * SINKRONISASI TOOLS
 *   1. connect() -> handshake MCP (initialize) -> upsert baris `servers`.
 *   2. client.listTools() (dengan paginasi cursor) -> untuk tiap tool,
 *      konversi ke ToolDefinition lalu gateway.registerTool(serverId, def).
 *      Hash kanonik SHA-256 dihitung di gateway -> status PENDING_APPROVAL
 *      (fail-closed) kecuali autoApprove.
 *   3. client.setNotificationHandler(ToolListChangedNotificationSchema, ...)
 *      -> debounce -> syncTools() ulang. Rug-pull path: jika hash approved
 *      berubah, gateway menandai LOCKED_PENDING_REVIEW + is_enabled=0.
 *
 * STATUS: SKELETON — buildTransport() belum diimplementasikan (test merah).
 */

import type Database from 'better-sqlite3';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import type { ToolListChangedNotification } from '@modelcontextprotocol/sdk/types.js';
import { GatewayCore } from '../core/gateway.js';
import type { ToolDefinition, ToolTier } from '../core/security.js';

// ---------------------------------------------------------------------------
// Konfigurasi upstream
// ---------------------------------------------------------------------------

export interface UpstreamBaseConfig {
  /** ID stabil untuk baris `servers`. Default: derivasi dari transport+target. */
  id?: string;
  displayName?: string;
  /** Tier default yang diberikan ke semua tool server ini (fail-closed default 1). */
  defaultTier?: ToolTier;
  /** Jika true, tool langsung ACTIVE (HANYA untuk dev/test tepercaya). */
  autoApprove?: boolean;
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
  listTools(params?: { cursor?: string }): Promise<{ tools: UpstreamToolInfo[]; nextCursor?: string }>;
  callTool(
    params: { name: string; arguments?: Record<string, unknown> },
    resultSchema?: unknown,
    options?: unknown
  ): Promise<{ content?: Array<{ type: string; text?: string }>; isError?: boolean; structuredContent?: unknown }>;
  setNotificationHandler(schema: unknown, handler: (n: ToolListChangedNotification) => void | Promise<void>): void;
  close(): Promise<void>;
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

export interface UpstreamConnectorOptions {
  gateway: GatewayCore;
  db: Database.Database;
  /**
   * Test seam: factory yang menerima Transport dan mengembalikan client.
   * Produksi: default = new Client(...) dari SDK.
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

  constructor(config: UpstreamServerConfig, options: UpstreamConnectorOptions) {
    this.config = config;
    this.gateway = options.gateway;
    this.db = options.db;
    this.clientFactory = options.clientFactory;
    this.debounceMs = options.listChangedDebounceMs ?? 250;
    this.serverId = config.id ?? UpstreamConnector.deriveServerId(config);
  }

  /** Derivasi ID stabil & aman (tanpa '::') dari konfigurasi transport. */
  public static deriveServerId(config: UpstreamServerConfig): string {
    const raw =
      config.type === 'stdio'
        ? `stdio:${config.command}:${(config.args ?? []).join(' ')}`
        : `http:${config.url}`;
    return raw.replace(/[^a-zA-Z0-9._:\/-]/g, '_').slice(0, 128);
  }

  /**
   * Lazy connect: spawn/connect TIDAK terjadi sampai method ini dipanggil.
   * Idempotent — panggilan kedua mengembalikan client yang sama.
   */
  public async connect(): Promise<UpstreamClient> {
    if (this.client && this.connected) return this.client;

    // TODO(F1): buildTransport() belum diimplementasikan -> test merah.
    const transport = await this.buildTransport(this.config);
    this.transport = transport;

    const client = this.clientFactory
      ? this.clientFactory(transport)
      : this.defaultClientFactory(transport);
    this.client = client;

    // TODO(F1): setelah transport+client dibuat, client riil perlu handshake
    // (client.connect(transport) dari SDK). Hingga buildTransport diimplementasi,
    // jalur ini tidak akan tercapai.
    this.registerListChangedHandler(client);
    this.upsertServerRow();
    await this.syncTools();

    this.connected = true;
    return client;
  }

  /** Bangun transport SDK sesuai tipe config. BELUM DIIMPLEMENTASIKAN (skeleton). */
  private async buildTransport(_config: UpstreamServerConfig): Promise<Transport> {
    throw new Error('E_UPSTREAM_TRANSPORT_NOT_IMPLEMENTED: UpstreamConnector.buildTransport is a skeleton.');
  }

  private defaultClientFactory(transport: Transport): UpstreamClient {
    // TODO(F1): instantiate `new Client({name:'omnigate-upstream',version}, {capabilities:{}})`
    // dan hubungkan ke transport.
    throw new Error('E_UPSTREAM_CLIENT_NOT_IMPLEMENTED');
  }

  /** Pasang handler notifications/tools/list_changed -> debounced re-sync (rug-pull path). */
  private registerListChangedHandler(client: UpstreamClient): void {
    // TODO(F1): client.setNotificationHandler(ToolListChangedNotificationSchema, ...)
    // dengan debounce `debounceMs` lalu this.syncTools().
    void client;
    void this.debounceMs;
  }

  /** Upsert baris `servers` agar tools.server_id FK valid. */
  private upsertServerRow(): void {
    const cfg = this.config;
    const transport = cfg.type;
    const command = cfg.type === 'stdio' ? cfg.command : null;
    const argsJson = cfg.type === 'stdio' ? JSON.stringify(cfg.args ?? []) : null;
    const url = cfg.type === 'streamable-http' ? cfg.url : null;
    const displayName = cfg.displayName ?? this.serverId;

    this.db
      .prepare(
        `INSERT INTO servers (id, display_name, transport, command, args, url, status)
         VALUES (?, ?, ?, ?, ?, ?, 'ACTIVE')
         ON CONFLICT(id) DO UPDATE SET
           display_name = excluded.display_name,
           transport = excluded.transport,
           command = excluded.command,
           args = excluded.args,
           url = excluded.url,
           updated_at = CURRENT_TIMESTAMP`
      )
      .run(this.serverId, displayName, transport, command, argsJson, url);
  }

  /**
   * Ambil seluruh tools via listTools (paginasi cursor) lalu registerTool
   * satu per satu. Dipanggil saat connect DAN saat list_changed.
   */
  public async syncTools(): Promise<{ registered: number; changed: number; removed: string[] }> {
    // TODO(F1): iterasi client.listTools({cursor}) sampai nextCursor habis,
    // map tiap UpstreamToolInfo -> ToolDefinition, panggil
    // gateway.registerTool(this.serverId, def, {tier: config.defaultTier ?? 1,
    //   autoApprove: config.autoApprove}), hitung status changed/removed.
    throw new Error('E_UPSTREAM_SYNC_NOT_IMPLEMENTED');
  }

  /** Teruskan tools/call ke upstream client. */
  public async callTool(
    toolName: string,
    args: Record<string, unknown> = {}
  ): Promise<{ text: string; isError: boolean; structured?: unknown }> {
    if (!this.client || !this.connected) {
      throw new Error(`E_UPSTREAM_NOT_CONNECTED: Connector '${this.serverId}' belum connect.`);
    }
    // TODO(F1): client.callTool({name, arguments: args}) -> gabung content[].text.
    throw new Error('E_UPSTREAM_CALL_NOT_IMPLEMENTED');
  }

  /** Tutup client + transport (kill proses stdio / tutup sesi http). */
  public async disconnect(): Promise<void> {
    if (this.resyncTimer) {
      clearTimeout(this.resyncTimer);
      this.resyncTimer = null;
    }
    try {
      await this.client?.close();
    } finally {
      this.client = null;
      this.transport = null;
      this.connected = false;
    }
  }
}
