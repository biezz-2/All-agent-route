/**
 * Persistensi entry upstream MCP di `~/.omnigate/servers.yaml`.
 *
 * File ini sumber kanonik konfigurasi upstream untuk daemon — ditulis oleh
 * admin endpoint `/admin/servers` dan meta-tool `manage_server`, dibaca ulang
 * oleh `loadUpstreamConfigs()` setiap boot. Entry di sini menimpa id yang
 * sama dari `~/.hermes/config.yaml` (urutan merge loader).
 *
 * Penulisan atomik (tmp + rename) agar daemon tidak pernah membaca YAML
 * setengah jadi; file dibuat mode 0600 karena dapat memuat token.
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { parse, stringify } from 'yaml';

/** Field entry yang dikenal — mirror OmniGateServersFile di upstreamServers.ts. */
export interface ServerYamlEntry {
  id?: string;
  displayName?: string;
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  cwd?: string;
  url?: string;
  headers?: Record<string, string>;
  enabled?: boolean;
  auth?: string;
  type?: string;
  defaultTier?: number;
  autoApprove?: boolean;
  requestTimeoutMs?: number;
  timeout?: number;
}

interface ServersDoc {
  servers?: Record<string, ServerYamlEntry>;
  [key: string]: unknown;
}

export function defaultServersYamlPath(): string {
  return path.join(os.homedir(), '.omnigate', 'servers.yaml');
}

/**
 * Baca doc YAML. File belum ada -> {} (wajar). File ada tapi korup -> throw:
 * menimpa doc korup akan menghapus seluruh konfigurasi upstream.
 */
export function readServersDoc(filePath: string = defaultServersYamlPath()): ServersDoc {
  let raw: string;
  try {
    raw = fs.readFileSync(filePath, 'utf8');
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') return {};
    throw err;
  }
  const doc = parse(raw) as ServersDoc | null;
  if (doc === null || typeof doc !== 'object' || Array.isArray(doc)) {
    throw new Error(`E_SERVERS_YAML_INVALID: ${filePath} bukan mapping YAML yang valid.`);
  }
  return doc;
}

function writeServersDoc(doc: ServersDoc, filePath: string): void {
  fs.mkdirSync(path.dirname(filePath), { recursive: true, mode: 0o700 });
  const tmp = `${filePath}.tmp-${process.pid}-${Date.now()}`;
  fs.writeFileSync(tmp, stringify(doc), { mode: 0o600 });
  fs.renameSync(tmp, filePath);
  fs.chmodSync(filePath, 0o600);
}

export function readServerEntry(
  id: string,
  filePath: string = defaultServersYamlPath()
): ServerYamlEntry | undefined {
  return readServersDoc(filePath).servers?.[id];
}

export function upsertServerEntry(
  id: string,
  entry: ServerYamlEntry,
  filePath: string = defaultServersYamlPath()
): void {
  const doc = readServersDoc(filePath);
  doc.servers = { ...(doc.servers ?? {}), [id]: entry };
  writeServersDoc(doc, filePath);
}

export function removeServerEntry(
  id: string,
  filePath: string = defaultServersYamlPath()
): boolean {
  const doc = readServersDoc(filePath);
  if (!doc.servers?.[id]) return false;
  delete doc.servers[id];
  writeServersDoc(doc, filePath);
  return true;
}

export function setServerEntryEnabled(
  id: string,
  enabled: boolean,
  filePath: string = defaultServersYamlPath()
): boolean {
  const doc = readServersDoc(filePath);
  const entry = doc.servers?.[id];
  if (!entry) return false;
  entry.enabled = enabled;
  writeServersDoc(doc, filePath);
  return true;
}
