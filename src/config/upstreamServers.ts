/**
 * Loader konfigurasi upstream MCP servers.
 *
 * Sumber (urutan prioritas, digabung — id bentrok: entry file menang):
 *   1. `omnigate.servers.yaml` di cwd (opsional, format bebas)
 *   2. `~/.hermes/config.yaml` → section `mcp_servers` (read-only)
 *
 * Hanya server dengan `enabled !== false` yang diambil. Server dengan
 * `auth: oauth` tetap diambil — koneksi gagal akan menandai DEGRADED.
 * Nilai env `${VAR}` di-expand dari process.env.
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { parse as parseYaml } from 'yaml';
import type { UpstreamServerConfig } from '../upstream/connector.js';
import type { ToolTier } from '../core/security.js';

interface HermesServerEntry {
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  cwd?: string;
  url?: string;
  headers?: Record<string, string>;
  enabled?: boolean;
  auth?: string;
  timeout?: number;
}

interface OmniGateServersFile {
  servers?: Record<string, HermesServerEntry & { id?: string; displayName?: string; defaultTier?: number; autoApprove?: boolean; type?: string }>;
}

function expandEnv(value: string): string {
  return value.replace(/\$\{([A-Z0-9_]+)\}/g, (_m, name) => process.env[name] ?? '');
}

function expandEnvDeep<T>(v: T): T {
  if (typeof v === 'string') return expandEnv(v) as T;
  if (Array.isArray(v)) return v.map(expandEnvDeep) as T;
  if (v && typeof v === 'object') {
    return Object.fromEntries(Object.entries(v as Record<string, unknown>).map(([k, x]) => [k, expandEnvDeep(x)])) as T;
  }
  return v;
}

function entryToConfig(key: string, e: HermesServerEntry & { id?: string; displayName?: string; defaultTier?: number; autoApprove?: boolean; type?: string }): UpstreamServerConfig | null {
  if (e.enabled === false) return null;
  const base = {
    id: (e.id ?? key).replace(/[^a-zA-Z0-9._\-]/g, '_').slice(0, 128),
    displayName: e.displayName ?? key,
    defaultTier: e.defaultTier as ToolTier | undefined,
    autoApprove: e.autoApprove,
  };
  if (e.command) {
    return { ...base, type: 'stdio', command: e.command, args: e.args, env: e.env, cwd: e.cwd };
  }
  if (e.url) {
    return { ...base, type: 'streamable-http', url: e.url, headers: e.headers };
  }
  return null;
}

/**
 * Muat semua upstream config. `hermesConfigPath` default
 * `~/.hermes/config.yaml`; pass null untuk men-skip Hermes.
 */
export function loadUpstreamConfigs(options: {
  hermesConfigPath?: string | null;
  extraConfigPath?: string | null;
} = {}): UpstreamServerConfig[] {
  const configs = new Map<string, UpstreamServerConfig>();

  const hermesPath =
    options.hermesConfigPath === undefined
      ? path.join(os.homedir(), '.hermes', 'config.yaml')
      : options.hermesConfigPath;

  if (hermesPath) {
    try {
      const raw = parseYaml(fs.readFileSync(hermesPath, 'utf8')) as { mcp_servers?: Record<string, HermesServerEntry> };
      for (const [key, entry] of Object.entries(raw.mcp_servers ?? {})) {
        const cfg = entryToConfig(key, expandEnvDeep(entry));
        if (cfg) configs.set(cfg.id ?? key, cfg);
      }
    } catch (err) {
      process.stderr.write(
        `[omnigate:config] gagal membaca ${hermesPath}: ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  }

  const extraPath = options.extraConfigPath ?? path.join(process.cwd(), 'omnigate.servers.yaml');
  if (extraPath && fs.existsSync(extraPath)) {
    try {
      const raw = parseYaml(fs.readFileSync(extraPath, 'utf8')) as OmniGateServersFile;
      for (const [key, entry] of Object.entries(raw.servers ?? {})) {
        const cfg = entryToConfig(key, expandEnvDeep(entry));
        if (cfg) configs.set(cfg.id ?? key, cfg); // entry file menimpa id bentrok
      }
    } catch (err) {
      process.stderr.write(
        `[omnigate:config] gagal membaca ${extraPath}: ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  }

  return [...configs.values()];
}
