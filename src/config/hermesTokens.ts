/**
 * Hermes MCP OAuth token reuse.
 *
 * Hermes menyimpan token OAuth per-server di `~/.hermes/mcp-tokens/<key>.json`
 * (access_token, refresh_token, expires_at) plus metadata endpoint di
 * `<key>.meta.json` dan registrasi client di `<key>.client.json`.
 *
 * OmniGate tidak mengimplementasikan flow OAuth browser sendiri — ia
 * me-*reuse* token yang sudah diautentikasi Hermes. Jika access_token
 * kedaluwarsa, dilakukan refresh_token grant ke token_endpoint Hermes,
 * lalu hasilnya ditulis kembali ke file token Hermes (field lain utuh).
 *
 * Lock `*.refresh.lock` dihormati: jika lock masih fresh (<30s), file sedang
 * di-refresh proses lain — access_token apa adanya dipakai.
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const TOKENS_DIR = path.join(os.homedir(), '.hermes', 'mcp-tokens');
const LOCK_FRESH_MS = 30_000;
const EXPIRY_SKEW_S = 60;

interface HermesTokenFile {
  access_token?: string;
  refresh_token?: string;
  expires_at?: number;
  expires_in?: number;
  token_type?: string;
  [k: string]: unknown;
}

interface HermesMetaFile {
  token_endpoint?: string;
}

interface HermesClientFile {
  client_id?: string;
  client_secret?: string;
  token_endpoint_auth_method?: string;
}

function tokenPath(key: string): string {
  return path.join(TOKENS_DIR, `${key}.json`);
}

function readJson<T>(p: string): T | null {
  try {
    return JSON.parse(fs.readFileSync(p, 'utf8')) as T;
  } catch {
    return null;
  }
}

function isExpired(t: HermesTokenFile): boolean {
  if (typeof t.expires_at !== 'number') return false; // tanpa expiry -> dianggap valid
  return t.expires_at <= Date.now() / 1000 + EXPIRY_SKEW_S;
}

function lockIsFresh(key: string): boolean {
  try {
    const st = fs.statSync(path.join(TOKENS_DIR, `${key}.json.refresh.lock`));
    return Date.now() - st.mtimeMs < LOCK_FRESH_MS;
  } catch {
    return false;
  }
}

async function refreshToken(key: string, t: HermesTokenFile): Promise<string | null> {
  const meta = readJson<HermesMetaFile>(path.join(TOKENS_DIR, `${key}.meta.json`));
  const client = readJson<HermesClientFile>(path.join(TOKENS_DIR, `${key}.client.json`));
  const endpoint = meta?.token_endpoint;
  if (!endpoint || !t.refresh_token) return null;

  const body = new URLSearchParams({
    grant_type: 'refresh_token',
    refresh_token: t.refresh_token,
    client_id: client?.client_id ?? '',
  });
  const authMethod = client?.token_endpoint_auth_method ?? 'none';
  const headers: Record<string, string> = { 'content-type': 'application/x-www-form-urlencoded' };
  if (authMethod === 'client_secret_basic' && client?.client_secret) {
    headers.authorization =
      'Basic ' + Buffer.from(`${client.client_id}:${client.client_secret}`).toString('base64');
    body.delete('client_id');
  } else if (authMethod === 'client_secret_post' && client?.client_secret) {
    body.set('client_secret', client.client_secret);
  }

  const res = await fetch(endpoint, { method: 'POST', headers, body });
  if (!res.ok) return null;
  const data = (await res.json()) as {
    access_token?: string;
    refresh_token?: string;
    expires_in?: number;
  };
  if (!data.access_token) return null;

  const updated: HermesTokenFile = {
    ...t,
    access_token: data.access_token,
    token_type: 'Bearer',
    expires_in: data.expires_in ?? t.expires_in,
    expires_at:
      typeof data.expires_in === 'number'
        ? Date.now() / 1000 + data.expires_in
        : t.expires_at,
  };
  // Beberapa provider merotasi refresh_token; simpan yang baru bila ada.
  if (data.refresh_token) updated.refresh_token = data.refresh_token;

  // Tulis atomik agar Hermes tidak membaca file setengah jadi.
  const p = tokenPath(key);
  const tmp = `${p}.omnigate.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(updated, null, 2));
  fs.renameSync(tmp, p);
  return data.access_token;
}

/**
 * Ambil access_token Bearer untuk server `key` dari token store Hermes.
 * Return null bila tidak ada token / refresh gagal (server akan DEGRADED).
 */
export async function resolveHermesAccessToken(key: string): Promise<string | null> {
  const t = readJson<HermesTokenFile>(tokenPath(key));
  if (!t?.access_token) return null;
  if (!isExpired(t)) return t.access_token;
  if (lockIsFresh(key)) return t.access_token; // proses lain sedang refresh
  try {
    return (await refreshToken(key, t)) ?? t.access_token;
  } catch {
    return t.access_token; // token lama lebih baik daripada tanpa header
  }
}
