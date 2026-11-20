/**
 * Loader konfigurasi upstream MCP servers.
 *
 * Sumber (urutan prioritas, digabung — id bentrok: file terakhir menang):
 *   1. `~/.hermes/config.yaml` → section `mcp_servers` (read-only)
 *   2. `omnigate.servers.yaml` di cwd (opsional)
 *   3. `~/.omnigate/servers.yaml` (opsional — sumber kanonik untuk daemon;
 *      dipakai saat upstream sengaja di-disable di config klien)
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
import { resolveHermesAccessToken } from './hermesTokens.js';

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
  servers?: Record<string, HermesServerEntry & { id?: string; displayName?: string; defaultTier?: number; autoApprove?: boolean; type?: string; requestTimeoutMs?: number }>;
}

/**
 * Env untuk ekspansi `${VAR}`: `~/.hermes/.env` sebagai basis,
 * `process.env` menimpa (prioritas lebih tinggi).
 */
function loadExpansionEnv(): Record<string, string> {
  const env: Record<string, string> = {};
  try {
    const dotenv = fs.readFileSync(path.join(os.homedir(), '.hermes', '.env'), 'utf8');
    for (const line of dotenv.split('\n')) {
      const m = line.match(/^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)\s*$/);
      if (!m) continue;
      let v = m[2];
      if ((v.startsWith('"') && v.endsWith('"')) || (v.startsWith("'") && v.endsWith("'"))) {
        v = v.slice(1, -1);
      }
      env[m[1]] = v;
    }
  } catch {
    // .env opsional
  }
  const merged: Record<string, string> = { ...env };
  for (const [k, v] of Object.entries(process.env)) {
    if (v !== undefined) merged[k] = v;
  }
  return merged;
}

let expansionEnv: Record<string, string> | null = null;
function getExpansionEnv(): Record<string, string> {
  if (!expansionEnv) expansionEnv = loadExpansionEnv();
  return expansionEnv;
}

/** Reset cache env — hanya untuk test. */
export function _resetExpansionEnvCache(): void {
  expansionEnv = null;
}

function expandEnv(value: string): string {
  const env = getExpansionEnv();
  return value.replace(/\$\{([A-Za-z_][A-Za-z0-9_]*)\}/g, (_m, name) => env[name] ?? '');
}

export function expandEnvDeep<T>(v: T): T {
  if (typeof v === 'string') return expandEnv(v) as T;
  if (Array.isArray(v)) return v.map(expandEnvDeep) as T;
  if (v && typeof v === 'object') {
    return Object.fromEntries(Object.entries(v as Record<string, unknown>).map(([k, x]) => [k, expandEnvDeep(x)])) as T;
  }
  return v;
}

export function entryToConfig(key: string, e: HermesServerEntry & { id?: string; displayName?: string; defaultTier?: number; autoApprove?: boolean; type?: string; requestTimeoutMs?: number }): UpstreamServerConfig | null {
  if (e.enabled === false) return null;
  const base = {
    id: (e.id ?? key).replace(/[^a-zA-Z0-9._\-]/g, '_').slice(0, 128),
    displayName: e.displayName ?? key,
    defaultTier: e.defaultTier as ToolTier | undefined,
    autoApprove: e.autoApprove,
    requestTimeoutMs: e.requestTimeoutMs,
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
export async function loadUpstreamConfigs(options: {
  hermesConfigPath?: string | null;
  extraConfigPath?: string | null;
} = {}): Promise<UpstreamServerConfig[]> {
  const configs = new Map<string, UpstreamServerConfig>();
  /** Key asli (sebelum sanitasi id) -> entry, untuk resolusi token OAuth. */
  const oauthKeys = new Map<string, string>();

  const hermesPath =
    options.hermesConfigPath === undefined
      ? path.join(os.homedir(), '.hermes', 'config.yaml')
      : options.hermesConfigPath;

  // Server yang menunjuk kembali ke OmniGate sendiri dilewati — mencegah
  // rekursi spawn (entry 'omnigate' di config Hermes untuk klien, bukan upstream).
  const SELF_KEYS = new Set(['omnigate']);

  if (hermesPath) {
    try {
      const raw = parseYaml(fs.readFileSync(hermesPath, 'utf8')) as { mcp_servers?: Record<string, HermesServerEntry> };
      for (const [key, entry] of Object.entries(raw.mcp_servers ?? {})) {
        if (SELF_KEYS.has(key)) continue;
        const cfg = entryToConfig(key, expandEnvDeep(entry));
        if (cfg) {
          configs.set(cfg.id ?? key, cfg);
          if (entry.auth === 'oauth') oauthKeys.set(cfg.id ?? key, key);
        }
      }
    } catch (err) {
      process.stderr.write(
        `[omnigate:config] gagal membaca ${hermesPath}: ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  }

  const extraPaths: string[] = [];
  if (options.extraConfigPath !== undefined) {
    if (options.extraConfigPath) extraPaths.push(options.extraConfigPath);
  } else {
    extraPaths.push(path.join(process.cwd(), 'omnigate.servers.yaml'));
    extraPaths.push(path.join(os.homedir(), '.omnigate', 'servers.yaml'));
  }
  for (const extraPath of extraPaths) {
    if (!fs.existsSync(extraPath)) continue;
    try {
      const raw = parseYaml(fs.readFileSync(extraPath, 'utf8')) as OmniGateServersFile;
      for (const [key, entry] of Object.entries(raw.servers ?? {})) {
        // Tombstone: entry enabled:false di file OmniGate MENIMPA entry
        // Hermes/berkutannya — server tetap nonaktif setelah restart.
        // (entryToConfig mengembalikan null untuk enabled:false, jadi
        // tanpa cabang ini config sumber lain akan "hidup kembali".)
        if (entry.enabled === false) {
          const tombstoneId = (entry.id ?? key).replace(/[^a-zA-Z0-9._\-]/g, '_').slice(0, 128);
          configs.delete(tombstoneId);
          continue;
        }
        const cfg = entryToConfig(key, expandEnvDeep(entry));
        if (cfg) {
          configs.set(cfg.id ?? key, cfg); // entry file menimpa id bentrok
          if (entry.auth === 'oauth') oauthKeys.set(cfg.id ?? key, key);
        }
      }
    } catch (err) {
      process.stderr.write(
        `[omnigate:config] gagal membaca ${extraPath}: ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  }

  // OAuth: reuse token Hermes (access_token / refresh via ~/.hermes/mcp-tokens).
  // Header eksplisit di config tetap menang atas token injeksi.
  for (const [id, key] of oauthKeys) {
    const cfg = configs.get(id);
    if (!cfg || cfg.type !== 'streamable-http') continue;
    const token = await resolveHermesAccessToken(key);
    if (token && !cfg.headers?.Authorization && !cfg.headers?.authorization) {
      cfg.headers = { ...(cfg.headers ?? {}), Authorization: `Bearer ${token}` };
    }
  }

  return [...configs.values()];
}
