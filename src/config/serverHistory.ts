/**
 * History snapshot untuk ~/.omnigate/servers.yaml — mirip "git" sederhana.
 *
 * Setiap mutasi ServerRuntime (add/update/remove/enable/disable/rollback)
 * menyimpan salinan penuh file SEBELUM perubahan ke
 * `~/.omnigate/server-history/<timestamp>__<reason>.yaml`.
 *
 * - Snapshot bersifat immutable; rollback me-restore file lalu resync runtime.
 * - Prune otomatis: hanya MAX_HISTORY snapshot terbaru disimpan.
 * - Konten kosong direpresentasikan sebagai snapshot "file absent" — restore
 *   menghapus servers.yaml (kembali ke keadaan sebelum server pertama dibuat).
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { defaultServersYamlPath } from './serverStore.js';

export const MAX_HISTORY = 50;

export interface HistoryEntry {
  /** Nama file snapshot (unik) — dipakai sebagai referensi rollback. */
  file: string;
  /** ISO-ish timestamp dari nama file (YYYY-MM-DDTHH-MM-SS-mmmZ). */
  timestamp: string;
  /** Alasan mutasi, mis. 'add:myserver', 'remove:old', 'rollback:<file>'. */
  reason: string;
  bytes: number;
}

export function defaultHistoryDir(): string {
  return path.join(os.homedir(), '.omnigate', 'server-history');
}

function snapshotPath(dir: string, file: string): string {
  // Guard path traversal: hanya basename yang lolos.
  const base = path.basename(file);
  if (base !== file || !base.endsWith('.yaml')) {
    throw new Error(`E_INVALID_SNAPSHOT: '${file}' bukan nama snapshot valid.`);
  }
  return path.join(dir, base);
}

/**
 * Snapshot isi servers.yaml saat ini. Return null bila file belum ada DAN
 * belum pernah ada snapshot — tetap menulis marker kosong agar rollback ke
 * "belum ada server" dimungkinkan.
 */
export function snapshotServersYaml(
  reason: string,
  yamlPath: string = defaultServersYamlPath(),
  historyDir: string = defaultHistoryDir()
): HistoryEntry {
  fs.mkdirSync(historyDir, { recursive: true, mode: 0o700 });

  let content = '';
  let existed = true;
  try {
    content = fs.readFileSync(yamlPath, 'utf8');
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') {
      existed = false;
    } else {
      throw err;
    }
  }
  // File tidak ada -> simpan marker agar restore bisa menghapus yaml.
  const stored = existed ? content : '';

  const ts = new Date().toISOString().replace(/[:.]/g, '-');
  const safeReason = reason.replace(/[^a-zA-Z0-9._-]/g, '_').slice(0, 60) || 'change';
  const file = `${ts}__${safeReason}.yaml`;
  const target = snapshotPath(historyDir, file);
  fs.writeFileSync(target, stored, { mode: 0o600 });

  pruneHistory(historyDir);
  return { file, timestamp: ts, reason, bytes: Buffer.byteLength(stored) };
}

/** Daftar snapshot, terbaru dulu. */
export function listServerHistory(
  historyDir: string = defaultHistoryDir()
): HistoryEntry[] {
  let names: string[];
  try {
    names = fs.readdirSync(historyDir).filter((n) => n.endsWith('.yaml'));
  } catch {
    return [];
  }
  names.sort().reverse();
  return names.map((file) => {
    const [timestamp, ...rest] = file.replace(/\.yaml$/, '').split('__');
    let bytes = 0;
    try {
      bytes = fs.statSync(path.join(historyDir, file)).size;
    } catch {
      // abaikan
    }
    return { file, timestamp: timestamp ?? '', reason: rest.join('__'), bytes };
  });
}

/**
 * Restore snapshot ke yamlPath. Konten kosong -> hapus yamlPath (kembali ke
 * keadaan pra-konfigurasi). Mengembalikan jumlah bytes yang di-restore.
 */
export function restoreServersYamlSnapshot(
  file: string,
  yamlPath: string = defaultServersYamlPath(),
  historyDir: string = defaultHistoryDir()
): number {
  const src = snapshotPath(historyDir, file);
  const content = fs.readFileSync(src, 'utf8');
  if (content === '') {
    try {
      fs.unlinkSync(yamlPath);
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code !== 'ENOENT') throw err;
    }
    return 0;
  }
  fs.mkdirSync(path.dirname(yamlPath), { recursive: true, mode: 0o700 });
  const tmp = `${yamlPath}.tmp-${process.pid}-${Date.now()}`;
  fs.writeFileSync(tmp, content, { mode: 0o600 });
  fs.renameSync(tmp, yamlPath);
  fs.chmodSync(yamlPath, 0o600);
  return Buffer.byteLength(content);
}

function pruneHistory(historyDir: string): void {
  let names: string[];
  try {
    names = fs.readdirSync(historyDir).filter((n) => n.endsWith('.yaml')).sort();
  } catch {
    return;
  }
  const excess = names.length - MAX_HISTORY;
  for (let i = 0; i < excess; i++) {
    try {
      fs.unlinkSync(path.join(historyDir, names[i]));
    } catch {
      // abaikan
    }
  }
}
