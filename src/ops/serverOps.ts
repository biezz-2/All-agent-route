/**
 * ServerOps — built-in tools untuk mengelola host OmniGate sendiri
 * (system info, exec shell, PM2, Docker, file dalam allowed roots,
 * status service systemd/PM2).
 *
 * Berbeda dengan upstream MCP: tidak ada child process — tool dieksekusi
 * in-process oleh executor ini, didaftarkan langsung ke GatewayCore di
 * bawah serverId 'server-ops' (pola yang sama dengan skills/registry).
 *
 * KEAMANAN
 *   - file_* dan cwd exec_command dibatasi ke OMNIGATE_OPS_ROOTS
 *     (default: $HOME + /tmp); path traversal / symlink escape ditolak.
 *   - exec_command dicek terhadap blocklist regex
 *     (OMNIGATE_OPS_BLOCKLIST; unset = default block, string kosong =
 *     nonaktif, "re1|re2" = ganti default).
 *   - Semua pemanggilan (termasuk yang diblokir) dicatat append-only ke
 *     ~/.omnigate/audit.log (JSONL) dengan args ter-redact, plus audit
 *     internal gateway untuk penolakan permission.
 *   - Tool mutasi (tier 1) digate ke ADMIN secara FAIL-CLOSED:
 *     OMNIGATE_OPS_REQUIRE_ADMIN default AKTIF (env unset = true); hanya
 *     nilai 'false'/'0'/'no' yang menonaktifkan gate. Mutation butuh
 *     ctx.isAdmin === true — undefined/non-admin selalu ditolak
 *     E_PERMISSION_DENIED + teraudit DENIED_PERMISSION.
 */

import { execFile } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type Database from 'better-sqlite3';
import type { ContentBlock } from '@modelcontextprotocol/sdk/types.js';
import { GatewayCore, type StructuredToolOutput } from '../core/gateway.js';
import { getOmniGateDir } from '../db/schema.js';
import { maskSensitiveArgs, type ToolTier } from '../core/security.js';

export const OPS_SERVER_ID = 'server-ops';

/** Tool yang melakukan mutasi state — kandidat gate ADMIN. */
export const OPS_MUTATING_TOOLS = new Set([
  'exec_command',
  'file_write',
  'file_delete',
  'pm2_restart',
  'pm2_stop',
  'pm2_start',
  'docker_restart',
]);

// ---------------------------------------------------------------------------
// Konfigurasi env
// ---------------------------------------------------------------------------

function envRoots(): string[] {
  const raw = process.env.OMNIGATE_OPS_ROOTS;
  const list = (raw ?? `${os.homedir()},/tmp`)
    .split(',')
    .map((r) => r.trim())
    .filter(Boolean);
  return [...new Set(list.map((r) => path.resolve(r)))];
}

function opsRequireAdmin(): boolean {
  // Fail-closed: default true; opt-out hanya via 'false'/'0'/'no'.
  const v = (process.env.OMNIGATE_OPS_REQUIRE_ADMIN ?? '').toLowerCase().trim();
  return !(v === 'false' || v === '0' || v === 'no');
}

const DEFAULT_BLOCKLIST: RegExp[] = [
  // rm -rf / ~ $HOME /* (flag tunggal/cluster/gabung; target root-ish)
  /\brm\s+[^|;&]*?-[a-zA-Z]*[rf][a-zA-Z]*[^|;&]*?\s+(\/|~|\$HOME|\/\*|\*)(?=\s|$)/i,
  /\bmkfs(\.[a-z0-9]+)?\b/i,
  /\bdd\b[^|;&]*\bof=\/dev\//i,
  /\b(shutdown|reboot|poweroff|halt|kexec)\b/i,
  /\binit\s+[06]\b/,
  /:\(\)\s*\{/i, // fork bomb :(){ :|:& };:
];

function blocklist(): RegExp[] {
  if (process.env.OMNIGATE_OPS_BLOCKLIST === undefined) return DEFAULT_BLOCKLIST;
  const raw = process.env.OMNIGATE_OPS_BLOCKLIST;
  if (!raw.trim()) return [];
  const out: RegExp[] = [];
  for (const p of raw.split('|')) {
    const t = p.trim();
    if (!t) continue;
    try {
      out.push(new RegExp(t, 'i'));
    } catch {
      process.stderr.write(`[omnigate:ops] OMNIGATE_OPS_BLOCKLIST: regex tidak valid diabaikan: ${t}\n`);
    }
  }
  return out;
}

export function commandBlocked(command: string): RegExp | null {
  for (const re of blocklist()) {
    if (re.test(command)) return re;
  }
  return null;
}

// ---------------------------------------------------------------------------
// Path guard (allowed roots + anti symlink-escape)
// ---------------------------------------------------------------------------

function isInsideRoots(resolved: string, roots: string[]): boolean {
  return roots.some((r) => resolved === r || resolved.startsWith(r + path.sep));
}

/**
 * Resolve path relatif terhadap root pertama (home), lalu pastikan hasil
 * resolve berada di dalam salah satu allowed root — termasuk setelah
 * realpath untuk komponen yang sudah ada (anti symlink escape).
 */
export function resolveInRoots(input: string, roots: string[] = envRoots()): string {
  const abs = path.isAbsolute(input) ? path.normalize(input) : path.resolve(roots[0] ?? os.homedir(), input);
  if (!isInsideRoots(abs, roots)) {
    throw new Error(`E_PATH_OUTSIDE_ROOTS: '${input}' di luar allowed roots: ${roots.join(', ')}`);
  }
  // Cek realpath komponen existing terdalam untuk menolak symlink keluar root.
  let probe = abs;
  const missing: string[] = [];
  while (!fs.existsSync(probe)) {
    missing.unshift(path.basename(probe));
    const parent = path.dirname(probe);
    if (parent === probe) break;
    probe = parent;
  }
  try {
    const real = fs.realpathSync(probe);
    const resolvedReal = missing.length ? path.join(real, ...missing) : real;
    if (!isInsideRoots(resolvedReal, roots.map((r) => {
      try {
        return fs.realpathSync(r);
      } catch {
        return r;
      }
    }))) {
      throw new Error(`E_PATH_SYMLINK_ESCAPE: '${input}' resolve ke luar allowed roots via symlink.`);
    }
    return resolvedReal;
  } catch (err) {
    if (err instanceof Error && err.message.startsWith('E_PATH_')) throw err;
    return abs; // probe tak bisa di-realpath — pakai hasil normalize
  }
}

// ---------------------------------------------------------------------------
// Runner CLI ( injectable untuk test )
// ---------------------------------------------------------------------------

export interface CliResult {
  code: number | null;
  stdout: string;
  stderr: string;
}

export type CliRunner = (
  cmd: string,
  args: string[],
  opts: { cwd?: string; timeoutMs: number; maxBuffer?: number }
) => Promise<CliResult>;

const defaultRunner: CliRunner = (cmd, args, opts) =>
  new Promise((resolve) => {
    execFile(
      cmd,
      args,
      {
        cwd: opts.cwd,
        timeout: opts.timeoutMs,
        maxBuffer: opts.maxBuffer ?? 4 * 1024 * 1024,
        env: process.env,
      },
      (err, stdout, stderr) => {
        if (err && (err as NodeJS.ErrnoException).code === 'ENOENT') {
          resolve({ code: null, stdout: '', stderr: `command not found: ${cmd}` });
          return;
        }
        const e = err as (NodeJS.ErrnoException & { code?: number | string; killed?: boolean }) | null;
        const code = typeof e?.code === 'number' ? e.code : e ? 1 : 0;
        let stderrOut = String(stderr ?? '');
        if (e?.killed && !stderrOut.includes('timeout')) {
          stderrOut = `${stderrOut}\n[killed: timeout ${opts.timeoutMs}ms]`.trim();
        }
        resolve({ code, stdout: String(stdout ?? ''), stderr: stderrOut });
      }
    );
  });

async function cli(
  runner: CliRunner,
  cmd: string,
  args: string[],
  opts: { cwd?: string; timeoutMs?: number } = {}
): Promise<CliResult> {
  return runner(cmd, args, { cwd: opts.cwd, timeoutMs: opts.timeoutMs ?? 30_000 });
}

function cliOrThrow(res: CliResult, what: string): string {
  const out = [res.stdout, res.stderr].filter(Boolean).join('\n').trim();
  if (res.code !== 0) {
    throw new Error(`${what} gagal (exit ${res.code ?? 'ENOENT'}): ${out.slice(0, 2000) || 'no output'}`);
  }
  return out;
}

// ---------------------------------------------------------------------------
// Ketersediaan tool opsional (pm2 / docker)
// ---------------------------------------------------------------------------

const availability = new Map<string, boolean>();
async function toolAvailable(runner: CliRunner, cmd: string): Promise<boolean> {
  if (availability.has(cmd)) return availability.get(cmd)!;
  const res = await cli(runner, cmd, ['--version'], { timeoutMs: 10_000 });
  const ok = res.code === 0;
  availability.set(cmd, ok);
  return ok;
}

// ---------------------------------------------------------------------------
// Tool definitions
// ---------------------------------------------------------------------------

interface OpsToolDef {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
  annotations: Record<string, unknown>;
  tier: ToolTier;
}

const READ_ONLY = { readOnlyHint: true, destructiveHint: false };
const MUTATING = { readOnlyHint: false, destructiveHint: false };

const str = (description: string) => ({ type: 'string', description });
const num = (description: string) => ({ type: 'number', description });

export const SERVER_OPS_TOOLS: OpsToolDef[] = [
  {
    name: 'system_info',
    description: 'Info host OmniGate: hostname, OS, uptime, load CPU, RAM, dan disk.',
    inputSchema: { type: 'object', properties: {}, additionalProperties: false },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'exec_command',
    description:
      'Jalankan shell command (bash -lc) di host OmniGate. cwd dibatasi allowed roots. ' +
      'Paling berbahaya — selalu teraudit. Default timeout 30s (maks 120s).',
    inputSchema: {
      type: 'object',
      properties: {
        command: str('Shell command (bash -lc)'),
        cwd: str('Working directory (harus dalam allowed roots; default $HOME)'),
        timeout_ms: num('Timeout ms (default 30000, maks 120000)'),
      },
      required: ['command'],
      additionalProperties: false,
    },
    annotations: MUTATING,
    tier: 1,
  },
  {
    name: 'pm2_list',
    description: 'Daftar proses PM2 (pm2 jlist).',
    inputSchema: { type: 'object', properties: {}, additionalProperties: false },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'pm2_logs',
    description: 'Tail log PM2 untuk sebuah app (--nostream).',
    inputSchema: {
      type: 'object',
      properties: {
        name: str('Nama app PM2'),
        lines: num('Jumlah baris (default 100, maks 1000)'),
      },
      required: ['name'],
      additionalProperties: false,
    },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'pm2_restart',
    description: 'Restart app PM2 (pm2 restart).',
    inputSchema: {
      type: 'object',
      properties: { name: str('Nama app PM2') },
      required: ['name'],
      additionalProperties: false,
    },
    annotations: MUTATING,
    tier: 1,
  },
  {
    name: 'pm2_stop',
    description: 'Stop app PM2 (pm2 stop).',
    inputSchema: {
      type: 'object',
      properties: { name: str('Nama app PM2') },
      required: ['name'],
      additionalProperties: false,
    },
    annotations: MUTATING,
    tier: 1,
  },
  {
    name: 'pm2_start',
    description: 'Start app/script via PM2 (pm2 start <name|script>).',
    inputSchema: {
      type: 'object',
      properties: {
        name: str('Nama app PM2 atau path script'),
        args: str('Argumen tambahan untuk script (opsional)'),
      },
      required: ['name'],
      additionalProperties: false,
    },
    annotations: MUTATING,
    tier: 1,
  },
  {
    name: 'docker_ps',
    description: 'Daftar container Docker (docker ps -a). Error jelas bila docker tidak tersedia.',
    inputSchema: { type: 'object', properties: {}, additionalProperties: false },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'docker_logs',
    description: 'Log container Docker (docker logs --tail).',
    inputSchema: {
      type: 'object',
      properties: {
        container: str('Nama/ID container'),
        lines: num('Jumlah baris tail (default 100, maks 2000)'),
      },
      required: ['container'],
      additionalProperties: false,
    },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'docker_restart',
    description: 'Restart container Docker (docker restart).',
    inputSchema: {
      type: 'object',
      properties: { container: str('Nama/ID container') },
      required: ['container'],
      additionalProperties: false,
    },
    annotations: MUTATING,
    tier: 1,
  },
  {
    name: 'file_list',
    description: 'List isi direktori (hanya dalam allowed roots).',
    inputSchema: {
      type: 'object',
      properties: { dir: str('Direktori (default: $HOME)') },
      additionalProperties: false,
    },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'file_read',
    description: 'Baca file teks (hanya dalam allowed roots).',
    inputSchema: {
      type: 'object',
      properties: {
        path: str('Path file'),
        max_chars: num('Maks karakter output (default 60000)'),
      },
      required: ['path'],
      additionalProperties: false,
    },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'file_read_image',
    description:
      'Baca file gambar (png/jpg/jpeg/webp/gif, maks 5MB) dalam allowed roots. ' +
      'Return MCP image content block (base64 + mimeType) untuk vision/QC — ' +
      'screenshot, hasil render, foto, diagram. Bukan untuk file non-gambar.',
    inputSchema: {
      type: 'object',
      properties: { path: str('Path file gambar') },
      required: ['path'],
      additionalProperties: false,
    },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'file_read_file',
    description:
      'Baca file APAPUN dalam allowed roots (maks 5MB) dan kembalikan MCP content blocks: ' +
      'audio/* → audio block, image/* → image block, teks kecil (<64KB, mime text/json/xml/dll) → ' +
      'resource.text, format lain (pdf/zip/docx/mp4/dll) → resource.blob base64. ' +
      'mimeType dideteksi dari magic bytes (bukan extension). Untuk file teks besar gunakan file_read.',
    inputSchema: {
      type: 'object',
      properties: { path: str('Path file') },
      required: ['path'],
      additionalProperties: false,
    },
    annotations: READ_ONLY,
    tier: 0,
  },
  {
    name: 'file_write',
    description: 'Tulis/overwrite file teks (hanya dalam allowed roots; parent dibuat bila perlu).',
    inputSchema: {
      type: 'object',
      properties: {
        path: str('Path file'),
        content: str('Konten file'),
      },
      required: ['path', 'content'],
      additionalProperties: false,
    },
    annotations: MUTATING,
    tier: 1,
  },
  {
    name: 'file_delete',
    description: 'Hapus file atau direktori (rekursif) dalam allowed roots.',
    inputSchema: {
      type: 'object',
      properties: { path: str('Path file/direktori') },
      required: ['path'],
      additionalProperties: false,
    },
    annotations: MUTATING,
    tier: 1,
  },
  {
    name: 'service_status',
    description: 'Status service systemd (system/user) dan/atau PM2 berdasarkan nama.',
    inputSchema: {
      type: 'object',
      properties: { name: str('Nama service (systemd unit atau app PM2)') },
      required: ['name'],
      additionalProperties: false,
    },
    annotations: READ_ONLY,
    tier: 0,
  },
];

// ---------------------------------------------------------------------------
// Registrasi ke gateway
// ---------------------------------------------------------------------------

export function registerServerOpsTools(gateway: GatewayCore, db: Database.Database): number {
  db.prepare(
    `INSERT INTO servers (id, display_name, transport, status)
     VALUES (?, 'Server Ops (built-in host management)', 'local', 'ACTIVE')
     ON CONFLICT(id) DO UPDATE SET status = 'ACTIVE', updated_at = CURRENT_TIMESTAMP`
  ).run(OPS_SERVER_ID);

  let n = 0;
  for (const t of SERVER_OPS_TOOLS) {
    try {
      gateway.registerTool(
        OPS_SERVER_ID,
        {
          name: t.name,
          description: t.description,
          inputSchema: t.inputSchema,
          annotations: t.annotations,
        },
        { tier: t.tier, autoApprove: true, reviveDisabled: true, deferIndexReload: true }
      );
      n++;
    } catch (err) {
      process.stderr.write(
        `[omnigate:ops] skip tool '${t.name}': ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  }
  gateway.reloadIndex();
  return n;
}

// ---------------------------------------------------------------------------
// Audit log file (~/.omnigate/audit.log, JSONL append-only)
// ---------------------------------------------------------------------------

export interface OpsAuditContext {
  clientId?: string;
  sessionId?: string;
  isAdmin?: boolean;
}

function auditOps(
  auditPath: string,
  tool: string,
  args: Record<string, unknown>,
  status: string,
  ctx: OpsAuditContext,
  meta?: Record<string, unknown>
): void {
  try {
    const line = JSON.stringify({
      ts: new Date().toISOString(),
      client_id: ctx.clientId ?? 'system',
      session_id: ctx.sessionId ?? null,
      tool: `${OPS_SERVER_ID}::${tool}`,
      args: maskSensitiveArgs(args),
      status,
      ...(meta ?? {}),
    });
    fs.appendFileSync(auditPath, line + '\n', { mode: 0o600 });
  } catch (err) {
    process.stderr.write(
      `[omnigate:ops] audit write failed: ${err instanceof Error ? err.message : String(err)}\n`
    );
  }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

const EXEC_DEFAULT_TIMEOUT = 30_000;
const EXEC_MAX_TIMEOUT = 120_000;
const FILE_READ_MAX = 256 * 1024;
const FILE_WRITE_MAX = 2_000_000;
const FILE_IMAGE_MAX = 5 * 1024 * 1024; // 5MB — cukup untuk screenshot/render QC
const FILE_READ_FILE_MAX = 5 * 1024 * 1024; // 5MB — sama dengan file_read_image
const FILE_TEXT_INLINE_MAX = 64 * 1024; // <64KB teks di-inline sebagai resource.text

function clampInt(v: unknown, min: number, max: number, dflt: number): number {
  const n = Number(v);
  if (!Number.isFinite(n)) return dflt;
  return Math.min(max, Math.max(min, Math.trunc(n)));
}

function argStr(args: Record<string, unknown>, key: string): string {
  const v = args[key];
  return typeof v === 'string' ? v : '';
}

async function hSystemInfo(): Promise<string> {
  const mem = { total: os.totalmem(), free: os.freemem() };
  let disk: unknown = null;
  try {
    const s = fs.statfsSync('/');
    disk = { total_bytes: Number(s.blocks) * Number(s.bsize), free_bytes: Number(s.bavail) * Number(s.bsize) };
  } catch {
    // statfs tidak tersedia di semua platform
  }
  return JSON.stringify(
    {
      hostname: os.hostname(),
      platform: os.platform(),
      release: os.release(),
      arch: os.arch(),
      node: process.version,
      uptime_seconds: Math.round(os.uptime()),
      loadavg: os.loadavg(),
      cpu_count: os.cpus().length,
      memory: { ...mem, used: mem.total - mem.free },
      disk,
    },
    null,
    2
  );
}

async function hExecCommand(
  runner: CliRunner,
  args: Record<string, unknown>
): Promise<string> {
  const command = argStr(args, 'command').trim();
  if (!command) throw new Error('E_INVALID_ARGS: command wajib diisi.');
  const blocked = commandBlocked(command);
  if (blocked) {
    throw new Error(`E_COMMAND_BLOCKED: command cocok blocklist ${blocked}`);
  }
  const cwd = argStr(args, 'cwd');
  let cwdResolved: string | undefined;
  if (cwd) cwdResolved = resolveInRoots(cwd);
  const timeoutMs = clampInt(args.timeout_ms, 1000, EXEC_MAX_TIMEOUT, EXEC_DEFAULT_TIMEOUT);
  const res = await runner('bash', ['-lc', command], {
    cwd: cwdResolved ?? envRoots()[0],
    timeoutMs,
    maxBuffer: 1024 * 1024,
  });
  return JSON.stringify(
    {
      command,
      cwd: cwdResolved ?? envRoots()[0],
      exit_code: res.code,
      timed_out: res.stderr.includes('[killed: timeout'),
      stdout: res.stdout,
      stderr: res.stderr,
    },
    null,
    2
  );
}

async function hPm2List(runner: CliRunner): Promise<string> {
  if (!(await toolAvailable(runner, 'pm2'))) {
    throw new Error('E_PM2_UNAVAILABLE: pm2 CLI tidak ditemukan di host ini.');
  }
  const res = await cli(runner, 'pm2', ['jlist'], { timeoutMs: 30_000 });
  const out = cliOrThrow(res, 'pm2 jlist');
  try {
    const list = JSON.parse(out) as Array<Record<string, unknown>>;
    // jlist memuat env lengkap tiap proses — bisa berisi secrets. Proyeksikan
    // hanya field operasional yang aman.
    const slim = list.map((p) => {
      const env = (p.pm2_env ?? {}) as Record<string, unknown>;
      return {
        pm_id: p.pm_id,
        name: p.name,
        pid: p.pid,
        status: env.status ?? null,
        cwd: env.pm_cwd ?? env.cwd ?? null,
        script: env.pm_exec_path ?? null,
        restarts: env.restart_time ?? null,
        uptime_ms: env.pm_uptime ? Date.now() - Number(env.pm_uptime) : null,
        memory_bytes: env.memory ?? null,
        cpu: env.cpu ?? null,
        exec_mode: env.exec_mode ?? null,
        watch: env.watch ?? null,
      };
    });
    return JSON.stringify(slim, null, 2);
  } catch {
    return out;
  }
}

async function hPm2Logs(runner: CliRunner, args: Record<string, unknown>): Promise<string> {
  if (!(await toolAvailable(runner, 'pm2'))) {
    throw new Error('E_PM2_UNAVAILABLE: pm2 CLI tidak ditemukan di host ini.');
  }
  const name = argStr(args, 'name').trim();
  if (!name) throw new Error('E_INVALID_ARGS: name wajib diisi.');
  const lines = clampInt(args.lines, 1, 1000, 100);
  const res = await cli(runner, 'pm2', ['logs', name, '--lines', String(lines), '--nostream'], {
    timeoutMs: 30_000,
  });
  return cliOrThrow(res, `pm2 logs ${name}`);
}

async function hPm2Mutate(runner: CliRunner, verb: string, args: Record<string, unknown>): Promise<string> {
  if (!(await toolAvailable(runner, 'pm2'))) {
    throw new Error('E_PM2_UNAVAILABLE: pm2 CLI tidak ditemukan di host ini.');
  }
  const name = argStr(args, 'name').trim();
  if (!name) throw new Error('E_INVALID_ARGS: name wajib diisi.');
  const res = await cli(runner, 'pm2', [verb, name], { timeoutMs: 60_000 });
  return cliOrThrow(res, `pm2 ${verb} ${name}`);
}

async function hPm2Start(runner: CliRunner, args: Record<string, unknown>): Promise<string> {
  if (!(await toolAvailable(runner, 'pm2'))) {
    throw new Error('E_PM2_UNAVAILABLE: pm2 CLI tidak ditemukan di host ini.');
  }
  const name = argStr(args, 'name').trim();
  if (!name) throw new Error('E_INVALID_ARGS: name/script wajib diisi.');
  const extra = argStr(args, 'args').trim();
  const argv = ['start', name];
  if (extra) argv.push('--', ...extra.split(/\s+/).filter(Boolean));
  const res = await cli(runner, 'pm2', argv, { timeoutMs: 60_000 });
  return cliOrThrow(res, `pm2 start ${name}`);
}

function requireDocker(runner: CliRunner): Promise<void> {
  return toolAvailable(runner, 'docker').then((ok) => {
    if (!ok) throw new Error('E_DOCKER_UNAVAILABLE: docker CLI tidak ditemukan / daemon tidak jalan.');
  });
}

async function hDockerPs(runner: CliRunner): Promise<string> {
  await requireDocker(runner);
  const res = await cli(runner, 'docker', ['ps', '-a', '--format', '{{json .}}'], { timeoutMs: 30_000 });
  const out = cliOrThrow(res, 'docker ps');
  const rows = out
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      try {
        return JSON.parse(l);
      } catch {
        return l;
      }
    });
  return JSON.stringify(rows, null, 2);
}

async function hDockerLogs(runner: CliRunner, args: Record<string, unknown>): Promise<string> {
  await requireDocker(runner);
  const container = argStr(args, 'container').trim();
  if (!container) throw new Error('E_INVALID_ARGS: container wajib diisi.');
  const lines = clampInt(args.lines, 1, 2000, 100);
  const res = await cli(runner, 'docker', ['logs', '--tail', String(lines), container], {
    timeoutMs: 30_000,
  });
  const combined = [res.stdout, res.stderr].filter(Boolean).join('\n').trim();
  if (res.code !== 0) {
    throw new Error(`docker logs ${container} gagal (exit ${res.code ?? 'ENOENT'}): ${combined.slice(0, 2000)}`);
  }
  return combined;
}

async function hDockerRestart(runner: CliRunner, args: Record<string, unknown>): Promise<string> {
  await requireDocker(runner);
  const container = argStr(args, 'container').trim();
  if (!container) throw new Error('E_INVALID_ARGS: container wajib diisi.');
  const res = await cli(runner, 'docker', ['restart', container], { timeoutMs: 120_000 });
  return cliOrThrow(res, `docker restart ${container}`);
}

async function hFileList(args: Record<string, unknown>): Promise<string> {
  const dir = resolveInRoots(argStr(args, 'dir') || '.');
  const entries = await fs.promises.readdir(dir, { withFileTypes: true });
  const rows = await Promise.all(
    entries.map(async (e) => {
      const full = path.join(dir, e.name);
      let size: number | null = null;
      let mtime: string | null = null;
      try {
        const st = await fs.promises.stat(full);
        size = st.size;
        mtime = st.mtime.toISOString();
      } catch {
        // abaikan
      }
      return {
        name: e.name,
        type: e.isDirectory() ? 'dir' : e.isSymbolicLink() ? 'symlink' : 'file',
        size,
        mtime,
      };
    })
  );
  rows.sort((a, b) => (a.type === b.type ? a.name.localeCompare(b.name) : a.type === 'dir' ? -1 : 1));
  return JSON.stringify({ dir, entries: rows }, null, 2);
}

async function hFileRead(args: Record<string, unknown>): Promise<string> {
  const p = resolveInRoots(argStr(args, 'path'));
  const st = await fs.promises.stat(p);
  if (!st.isFile()) throw new Error(`E_NOT_A_FILE: '${p}' bukan file reguler.`);
  if (st.size > FILE_READ_MAX) {
    const fh = await fs.promises.open(p, 'r');
    try {
      const buf = Buffer.alloc(FILE_READ_MAX);
      await fh.read(buf, 0, FILE_READ_MAX, 0);
      return JSON.stringify(
        { path: p, truncated: true, size: st.size, content: buf.toString('utf8') },
        null,
        2
      );
    } finally {
      await fh.close();
    }
  }
  const content = await fs.promises.readFile(p, 'utf8');
  const maxChars = clampInt(args.max_chars, 100, 500_000, 60_000);
  const truncated = content.length > maxChars;
  return JSON.stringify(
    { path: p, size: st.size, truncated, content: truncated ? content.slice(0, maxChars) : content },
    null,
    2
  );
}

/**
 * Sniff mime gambar dari magic bytes (bukan extension — extension bisa
 * dipalsukan/dobel). Return null bila bukan format yang didukung.
 */
function sniffImageMime(buf: Buffer): string | null {
  if (buf.length >= 8 && buf.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]))) {
    return 'image/png';
  }
  if (buf.length >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) {
    return 'image/jpeg';
  }
  if (buf.length >= 6) {
    const head = buf.subarray(0, 6).toString('latin1');
    if (head === 'GIF87a' || head === 'GIF89a') return 'image/gif';
  }
  if (
    buf.length >= 12 &&
    buf.subarray(0, 4).toString('latin1') === 'RIFF' &&
    buf.subarray(8, 12).toString('latin1') === 'WEBP'
  ) {
    return 'image/webp';
  }
  return null;
}

async function hFileReadImage(args: Record<string, unknown>): Promise<StructuredToolOutput> {
  const p = resolveInRoots(argStr(args, 'path'));
  const st = await fs.promises.stat(p);
  if (!st.isFile()) throw new Error(`E_NOT_A_FILE: '${p}' bukan file reguler.`);
  if (st.size === 0) throw new Error(`E_EMPTY_FILE: '${p}' kosong.`);
  if (st.size > FILE_IMAGE_MAX) {
    throw new Error(`E_FILE_TOO_LARGE: '${p}' ${st.size} bytes melebihi batas ${FILE_IMAGE_MAX} bytes (5MB).`);
  }
  const buf = await fs.promises.readFile(p);
  const mimeType = sniffImageMime(buf);
  if (!mimeType) {
    throw new Error(
      `E_NOT_IMAGE: '${p}' bukan gambar yang didukung (png/jpg/jpeg/webp/gif). ` +
        'Deteksi berdasarkan magic bytes, bukan extension.'
    );
  }
  const data = buf.toString('base64');
  const sha256 = crypto.createHash('sha256').update(buf).digest('hex');
  const meta: ContentBlock = {
    type: 'text',
    text: JSON.stringify({ path: p, mimeType, bytes: st.size, sha256 }, null, 2),
  };
  const image: ContentBlock = { type: 'image', data, mimeType };
  return {
    contentBlocks: [meta, image],
    summary: `image ${mimeType} (${st.size} bytes, sha256:${sha256.slice(0, 16)}) dari ${p}`,
  };
}

/**
 * Sniff mime generik dari magic bytes (+ extension hanya untuk membedakan
 * varian zip-based OOXML dan format ftyp). Return null → octet-stream.
 */
function sniffFileMime(buf: Buffer, ext: string): string {
  const image = sniffImageMime(buf);
  if (image) return image;

  const head = buf.subarray(0, 16);
  const latin = head.toString('latin1');

  // PDF
  if (latin.startsWith('%PDF-')) return 'application/pdf';

  // ZIP container — OOXML (docx/xlsx/pptx) adalah zip; bedakan via extension
  // karena magic bytes zip identik. Extension di sini hanya penyempurna label,
  // bukan satu-satunya deteksi.
  if (buf.length >= 4 && buf[0] === 0x50 && buf[1] === 0x4b && (buf[2] === 0x03 || buf[2] === 0x05 || buf[2] === 0x07) && (buf[3] === 0x04 || buf[3] === 0x06 || buf[3] === 0x08)) {
    if (ext === '.docx') return 'application/vnd.openxmlformats-officedocument.wordprocessingml.document';
    if (ext === '.xlsx') return 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet';
    if (ext === '.pptx') return 'application/vnd.openxmlformats-officedocument.presentationml.presentation';
    return 'application/zip';
  }

  // Gzip
  if (buf.length >= 2 && buf[0] === 0x1f && buf[1] === 0x8b) return 'application/gzip';

  // RIFF: WAVE (audio) vs AVI/WEBP (WEBP sudah ditangani sniffImageMime)
  if (
    buf.length >= 12 &&
    latin.startsWith('RIFF') &&
    latin.slice(8, 12) === 'WAVE'
  ) {
    return 'audio/wav';
  }
  if (buf.length >= 12 && latin.startsWith('RIFF') && latin.slice(8, 12) === 'AVI ') {
    return 'video/x-msvideo';
  }

  // EBML → WebM (video) / MKV
  if (buf.length >= 4 && buf[0] === 0x1a && buf[1] === 0x45 && buf[2] === 0xdf && buf[3] === 0xa3) {
    if (ext === '.mkv') return 'video/x-matroska';
    return 'video/webm';
  }

  // ISO BMFF (ftyp box di offset 4): mp4/m4a/mov
  if (
    buf.length >= 12 &&
    latin.slice(4, 8) === 'ftyp'
  ) {
    const brand = latin.slice(8, 12);
    if (brand.startsWith('M4A') || brand === 'M4B ' || ext === '.m4a' || ext === '.aac') return 'audio/mp4';
    if (brand === 'qt  ') return 'video/quicktime';
    return 'video/mp4';
  }

  // Audio
  if (latin.startsWith('ID3') || (buf.length >= 2 && buf[0] === 0xff && (buf[1] & 0xe0) === 0xe0)) {
    return 'audio/mpeg';
  }
  if (latin.startsWith('OggS')) return 'audio/ogg';
  if (latin.startsWith('fLaC')) return 'audio/flac';

  // Teks: tanpa NUL di 8KB pertama dan valid UTF-8 → perlakukan sebagai teks.
  const probe = buf.subarray(0, Math.min(buf.length, 8192));
  if (!probe.includes(0)) {
    try {
      const text = probe.toString('utf8');
      // toString tidak throw untuk byte invalid (mengganti U+FFFD); cek rasio
      // replacement char untuk menolak binary yang "kebetulan" tanpa NUL.
      const bad = (text.match(/�/g) ?? []).length;
      if (bad === 0 || bad / Math.max(1, text.length) < 0.001) {
        switch (ext) {
          case '.json': return 'application/json';
          case '.xml': return 'application/xml';
          case '.csv': return 'text/csv';
          case '.md': return 'text/markdown';
          case '.html': case '.htm': return 'text/html';
          case '.js': case '.mjs': return 'text/javascript';
          case '.ts': return 'text/typescript';
          case '.yaml': case '.yml': return 'application/yaml';
          default: return 'text/plain';
        }
      }
    } catch {
      // jatuh ke octet-stream
    }
  }

  return 'application/octet-stream';
}

function isInlineTextMime(mimeType: string): boolean {
  return (
    mimeType.startsWith('text/') ||
    mimeType === 'application/json' ||
    mimeType === 'application/xml' ||
    mimeType === 'application/yaml' ||
    mimeType === 'application/javascript'
  );
}

async function hFileReadFile(args: Record<string, unknown>): Promise<StructuredToolOutput> {
  const p = resolveInRoots(argStr(args, 'path'));
  const st = await fs.promises.stat(p);
  if (!st.isFile()) throw new Error(`E_NOT_A_FILE: '${p}' bukan file reguler.`);
  if (st.size === 0) throw new Error(`E_EMPTY_FILE: '${p}' kosong.`);
  if (st.size > FILE_READ_FILE_MAX) {
    throw new Error(`E_FILE_TOO_LARGE: '${p}' ${st.size} bytes melebihi batas ${FILE_READ_FILE_MAX} bytes (5MB).`);
  }
  const buf = await fs.promises.readFile(p);
  const ext = path.extname(p).toLowerCase();
  const mimeType = sniffFileMime(buf, ext);
  const data = buf.toString('base64');
  const sha256 = crypto.createHash('sha256').update(buf).digest('hex');
  const uri = `file://${p}`;

  const meta: ContentBlock = {
    type: 'text',
    text: JSON.stringify({ path: p, mimeType, bytes: st.size, sha256 }, null, 2),
  };

  let payload: ContentBlock;
  if (mimeType.startsWith('image/')) {
    payload = { type: 'image', data, mimeType };
  } else if (mimeType.startsWith('audio/')) {
    payload = { type: 'audio', data, mimeType };
  } else if (isInlineTextMime(mimeType) && st.size < FILE_TEXT_INLINE_MAX) {
    // Teks kecil: inline isi file sebagai resource.text agar client bisa baca
    // langsung tanpa decode base64.
    payload = {
      type: 'resource',
      resource: { uri, mimeType, text: buf.toString('utf8') },
    };
  } else {
    payload = {
      type: 'resource',
      resource: { uri, mimeType, blob: data },
    };
  }

  return {
    contentBlocks: [meta, payload],
    summary: `${mimeType} (${st.size} bytes, sha256:${sha256.slice(0, 16)}) dari ${p}`,
  };
}

async function hFileWrite(args: Record<string, unknown>): Promise<string> {
  const p = resolveInRoots(argStr(args, 'path'));
  const content = argStr(args, 'content');
  if (content.length > FILE_WRITE_MAX) {
    throw new Error(`E_FILE_TOO_LARGE: content ${content.length} chars melebihi batas ${FILE_WRITE_MAX}.`);
  }
  await fs.promises.mkdir(path.dirname(p), { recursive: true });
  await fs.promises.writeFile(p, content, 'utf8');
  return JSON.stringify({ path: p, bytes: Buffer.byteLength(content, 'utf8'), written: true });
}

async function hFileDelete(args: Record<string, unknown>): Promise<string> {
  const p = resolveInRoots(argStr(args, 'path'));
  const st = await fs.promises.lstat(p);
  await fs.promises.rm(p, { recursive: st.isDirectory(), force: false });
  return JSON.stringify({ path: p, deleted: true, type: st.isDirectory() ? 'dir' : 'file' });
}

async function hServiceStatus(runner: CliRunner, args: Record<string, unknown>): Promise<string> {
  const name = argStr(args, 'name').trim();
  if (!name) throw new Error('E_INVALID_ARGS: name wajib diisi.');
  const result: Record<string, unknown> = { name, found: false };

  // systemd system
  const sysActive = await cli(runner, 'systemctl', ['is-active', name], { timeoutMs: 10_000 });
  const sysStatus = await cli(runner, 'systemctl', ['status', name, '--no-pager', '-l'], { timeoutMs: 10_000 });
  if (sysActive.code === 0 || sysStatus.code === 0) {
    result.found = true;
    result.systemd_system = {
      active: sysActive.stdout.trim() || sysActive.stderr.trim(),
      status: [sysStatus.stdout, sysStatus.stderr].filter(Boolean).join('\n').slice(0, 4000),
    };
  }

  // systemd user
  const usrActive = await cli(runner, 'systemctl', ['--user', 'is-active', name], { timeoutMs: 10_000 });
  const usrStatus = await cli(runner, 'systemctl', ['--user', 'status', name, '--no-pager', '-l'], {
    timeoutMs: 10_000,
  });
  if (usrActive.code === 0 || usrStatus.code === 0) {
    result.found = true;
    result.systemd_user = {
      active: usrActive.stdout.trim() || usrActive.stderr.trim(),
      status: [usrStatus.stdout, usrStatus.stderr].filter(Boolean).join('\n').slice(0, 4000),
    };
  }

  // PM2
  if (await toolAvailable(runner, 'pm2')) {
    const j = await cli(runner, 'pm2', ['jlist'], { timeoutMs: 30_000 });
    if (j.code === 0) {
      try {
        const list = JSON.parse(j.stdout) as Array<Record<string, unknown>>;
        const match = list.find(
          (p) => p.name === name || String(p.pm_id) === name || String(p.pid) === name
        );
        if (match) {
          result.found = true;
          result.pm2 = {
            pm_id: match.pm_id,
            name: match.name,
            status: match.pm2_env && typeof match.pm2_env === 'object'
              ? (match.pm2_env as Record<string, unknown>).status
              : null,
            pid: match.pid,
            restarts: match.pm2_env && typeof match.pm2_env === 'object'
              ? (match.pm2_env as Record<string, unknown>).restart_time
              : null,
          };
        }
      } catch {
        // jlist bukan JSON valid — abaikan
      }
    }
  }

  if (!result.found) {
    result.note = 'Tidak ada service systemd (system/user) maupun app PM2 dengan nama itu.';
  }
  return JSON.stringify(result, null, 2);
}

// ---------------------------------------------------------------------------
// Executor
// ---------------------------------------------------------------------------

export interface ServerOpsExecutorDeps {
  /** Injectable runner CLI (test). Default: execFile. */
  runner?: CliRunner;
  /** Path audit log; default ~/.omnigate/audit.log. */
  auditPath?: string;
  /** Gateway untuk auditInternal DENIED_PERMISSION. */
  gateway?: GatewayCore;
}

export function createServerOpsExecutor(deps: ServerOpsExecutorDeps = {}) {
  const runner = deps.runner ?? defaultRunner;
  const auditPath = deps.auditPath ?? path.join(getOmniGateDir(), 'audit.log');
  const toolByName = new Map(SERVER_OPS_TOOLS.map((t) => [t.name, t]));

  return async function opsExecutor(
    toolName: string,
    args: Record<string, unknown>,
    ctx: OpsAuditContext = {}
  ): Promise<string | StructuredToolOutput> {
    const def = toolByName.get(toolName);
    if (!def) throw new Error(`E_OPS_TOOL_UNKNOWN: '${toolName}' bukan tool server-ops.`);

    const auditArgs = { ...(args ?? {}) };
    let status = 'SUCCESS';
    let output: string | StructuredToolOutput;
    const start = Date.now();

    try {
      // Gate ADMIN fail-closed untuk tool mutasi: hanya isAdmin === true
      // yang lolos; undefined/non-admin ditolak.
      if (OPS_MUTATING_TOOLS.has(toolName) && opsRequireAdmin() && ctx.isAdmin !== true) {
        status = 'DENIED_PERMISSION';
        deps.gateway?.auditInternal(
          `${OPS_SERVER_ID}::${toolName}`,
          { denied: true, reason: 'OMNIGATE_OPS_REQUIRE_ADMIN' },
          'DENIED_PERMISSION',
          ctx.clientId ?? 'system',
          ctx.sessionId
        );
        throw new Error(
          `E_PERMISSION_DENIED: ${toolName} adalah operasi mutasi dan OMNIGATE_OPS_REQUIRE_ADMIN aktif; butuh permission ADMIN.`
        );
      }

      switch (toolName) {
        case 'system_info':
          output = await hSystemInfo();
          break;
        case 'exec_command':
          output = await hExecCommand(runner, args);
          break;
        case 'pm2_list':
          output = await hPm2List(runner);
          break;
        case 'pm2_logs':
          output = await hPm2Logs(runner, args);
          break;
        case 'pm2_restart':
          output = await hPm2Mutate(runner, 'restart', args);
          break;
        case 'pm2_stop':
          output = await hPm2Mutate(runner, 'stop', args);
          break;
        case 'pm2_start':
          output = await hPm2Start(runner, args);
          break;
        case 'docker_ps':
          output = await hDockerPs(runner);
          break;
        case 'docker_logs':
          output = await hDockerLogs(runner, args);
          break;
        case 'docker_restart':
          output = await hDockerRestart(runner, args);
          break;
        case 'file_list':
          output = await hFileList(args);
          break;
        case 'file_read':
          output = await hFileRead(args);
          break;
        case 'file_read_image':
          output = await hFileReadImage(args);
          break;
        case 'file_read_file':
          output = await hFileReadFile(args);
          break;
        case 'file_write':
          output = await hFileWrite(args);
          break;
        case 'file_delete':
          output = await hFileDelete(args);
          break;
        case 'service_status':
          output = await hServiceStatus(runner, args);
          break;
        default:
          throw new Error(`E_OPS_TOOL_UNKNOWN: '${toolName}'.`);
      }
    } catch (err) {
      if (status !== 'DENIED_PERMISSION') status = 'ERROR';
      auditOps(auditPath, toolName, auditArgs, status, ctx, {
        error: err instanceof Error ? err.message.slice(0, 500) : String(err),
        latency_ms: Date.now() - start,
      });
      throw err;
    }

    // Untuk output terstruktur, hash/ukur representasi JSON blocks-nya
    // (base64 termasuk) — tetap hanya metadata, konten tidak disimpan.
    const auditOut = typeof output === 'string' ? output : JSON.stringify(output.contentBlocks);
    auditOps(auditPath, toolName, auditArgs, status, ctx, {
      output_chars: auditOut.length,
      latency_ms: Date.now() - start,
      output_sha256: crypto.createHash('sha256').update(auditOut, 'utf8').digest('hex').slice(0, 16),
    });
    return output;
  };
}
