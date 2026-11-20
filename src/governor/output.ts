import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { StringDecoder } from 'node:string_decoder';
import type Database from 'better-sqlite3';
import { getArtifactsDir } from '../db/schema.js';

export interface TruncationResult {
  isTruncated: boolean;
  content: string;
  artifactId?: string;
  charSize: number;
  byteSize: number;
  mimeType: string;
}

export const OUTPUT_CHAR_LIMIT = 12000; // ~3000 tokens
const READ_CHUNK_BYTES = 64 * 1024; // streaming read window for readArtifact

export class OutputGovernor {
  private artifactsDir: string;
  private db?: Database.Database;

  constructor(artifactsDir?: string, db?: Database.Database) {
    this.artifactsDir = artifactsDir || getArtifactsDir();
    this.db = db;
  }

  /**
   * Save content to artifact file with strict chmod 600 permissions.
   * Bila db diberikan, metadata artefak dicatat ke tabel `artifacts`
   * (expires_at = +24 jam) agar TTL enforcement dan FK audit_logs valid.
   */
  private saveArtifact(
    content: string,
    mimeType: string,
    isBinary: boolean = false,
    meta?: { toolId?: string; charSize?: number; byteSize?: number }
  ): { id: string; filePath: string } {
    if (!fs.existsSync(this.artifactsDir)) {
      fs.mkdirSync(this.artifactsDir, { recursive: true, mode: 0o700 });
    } else {
      fs.chmodSync(this.artifactsDir, 0o700);
    }

    const id = crypto.randomUUID();
    const filePath = path.join(this.artifactsDir, `${id}.dat`);

    fs.writeFileSync(filePath, content, { mode: 0o600, encoding: isBinary ? 'binary' : 'utf8' });

    if (this.db) {
      try {
        this.db
          .prepare(
            `INSERT INTO artifacts (id, tool_id, content_path, byte_size, char_size, mime_type, is_binary, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, datetime('now', '+24 hours'))`
          )
          .run(
            id,
            meta?.toolId ?? '',
            filePath,
            meta?.byteSize ?? Buffer.byteLength(content),
            meta?.charSize ?? content.length,
            mimeType,
            isBinary ? 1 : 0
          );
      } catch (err) {
        // Metadata gagal tercatat -> FK audit_logs.artifact_id akan gagal juga.
        // Hapus file yatim agar tidak ada artefak tak terlacak, lalu lanjut
        // tanpa artifactId (caller tetap dapat summary teks).
        try {
          fs.unlinkSync(filePath);
        } catch {
          // abaikan
        }
        process.stderr.write(
          `[omnigate:governor] artifact metadata insert failed (${id}): ${err instanceof Error ? err.message : String(err)}\n`
        );
        return { id: '', filePath: '' };
      }
    }
    return { id, filePath };
  }

  /**
   * Process raw output from tool execution, enforcing limit and format-aware truncation
   */
  public govern(
    output: string,
    mimeTypeHint: string = 'text/plain',
    meta?: { toolId?: string }
  ): TruncationResult {
    const charSize = output.length;
    const byteSize = Buffer.byteLength(output, 'utf8');

    if (charSize <= OUTPUT_CHAR_LIMIT) {
      return {
        isTruncated: false,
        content: output,
        charSize,
        byteSize,
        mimeType: mimeTypeHint,
      };
    }

    // Attempt JSON truncation if mimeType or structure looks like JSON
    let isJson = false;
    let isJsonArray = false;
    let parsed: unknown = null;
    const trimmed = output.trim();
    const looksLikeJsonObject = trimmed.startsWith('{') && trimmed.endsWith('}');
    const looksLikeJsonArray = trimmed.startsWith('[') && trimmed.endsWith(']');
    if (
      mimeTypeHint === 'application/json' ||
      looksLikeJsonObject ||
      looksLikeJsonArray
    ) {
      try {
        parsed = JSON.parse(output);
        isJson = true;
        isJsonArray = Array.isArray(parsed);
      } catch {
        isJson = false;
        isJsonArray = false;
      }
    }

    const { id, filePath } = this.saveArtifact(output, isJson ? 'application/json' : mimeTypeHint, false, {
      toolId: meta?.toolId,
      charSize,
      byteSize,
    });
    const artifactUsable = id !== '';

    let summaryText = '';
    if (isJson && parsed && typeof parsed === 'object') {
      if (isJsonArray && Array.isArray(parsed)) {
        const items = parsed as unknown[];
        const preview = items.slice(0, 15).map((item) => {
          try {
            return JSON.parse(JSON.stringify(item));
          } catch {
            return String(item);
          }
        });
        // Return a 100% valid parseable JSON metadata envelope for arrays
        const envelope = {
          _omnigate_status: 'TRUNCATED_JSON_ARRAY',
          char_size: charSize,
          byte_size: byteSize,
          array_length: items.length,
          item_preview: preview,
          preview_items: Math.min(preview.length, 15),
          artifact_id: artifactUsable ? id : null,
          message: artifactUsable
            ? 'JSON array output exceeds 12,000 characters limit. Use read_artifact to fetch full payload chunked.'
            : 'JSON array output exceeds 12,000 characters limit (artifact unavailable).',
        };
        summaryText = JSON.stringify(envelope, null, 2);
      } else {
      const keys = Object.keys(parsed as Record<string, unknown>);
      // Return a 100% valid parseable JSON metadata envelope rather than broken raw text
      const envelope = {
        _omnigate_status: 'TRUNCATED_JSON',
        char_size: charSize,
        byte_size: byteSize,
        root_keys: keys.slice(0, 15),
        total_keys: keys.length,
        artifact_id: artifactUsable ? id : null,
        message: artifactUsable
          ? 'JSON output exceeds 12,000 characters limit. Use read_artifact to fetch full payload chunked.'
          : 'JSON output exceeds 12,000 characters limit (artifact unavailable).',
      };
      summaryText = JSON.stringify(envelope, null, 2);
      }
    } else {
      const head = output.slice(0, 2000);
      const tail = output.slice(-2000);
      const artifactNote = artifactUsable
        ? `Full artifact ID: ${id} saved at ${filePath}. Use read_artifact(artifact_id="${id}", offset=2000, limit=12000) to read remaining chunks.`
        : 'Full artifact unavailable (metadata store error).';
      summaryText = `${head}\n\n[... OmniGate Output Governor: Truncated ${charSize - 4000} characters. ${artifactNote} ...]\n\n${tail}`;
    }

    return {
      isTruncated: true,
      content: summaryText,
      artifactId: artifactUsable ? id : undefined,
      charSize,
      byteSize,
      mimeType: isJson ? 'application/json' : mimeTypeHint,
    };
  }

  /**
   * Read artifact chunk up to 12,000 characters
   */
  public readArtifact(id: string, offset: number = 0, limit: number = OUTPUT_CHAR_LIMIT): { content: string; totalChars: number; remainingChars: number } {
    const uuidRegex = /^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
    if (!uuidRegex.test(id)) {
      throw new Error(`E_INVALID_ARTIFACT_ID: ID must be a valid UUID. Path traversal attempt rejected.`);
    }

    const resolvedBase = path.resolve(this.artifactsDir);
    const filePath = path.join(resolvedBase, `${id}.dat`);
    const resolvedPath = path.resolve(filePath);

    if (!resolvedPath.startsWith(resolvedBase + path.sep)) {
      throw new Error(`E_SECURITY_PATH_TRAVERSAL: Access outside artifacts directory denied.`);
    }

    // TTL enforcement: bila metadata ada di tabel artifacts, hormati expires_at.
    // Baris tidak ada = artefak legacy (pra-persistence) -> diizinkan dibaca.
    if (this.db) {
      const row = this.db
        .prepare('SELECT expires_at FROM artifacts WHERE id = ?')
        .get(id) as { expires_at: string } | undefined;
      if (row?.expires_at) {
        const expMs = Date.parse(`${row.expires_at.replace(' ', 'T')}Z`);
        if (Number.isFinite(expMs) && Date.now() > expMs) {
          try {
            fs.unlinkSync(resolvedPath);
          } catch {
            // abaikan
          }
          try {
            this.db.prepare('DELETE FROM artifacts WHERE id = ?').run(id);
          } catch {
            // abaikan
          }
          throw new Error(`E_ARTIFACT_EXPIRED: Artifact '${id}' telah melewati TTL 24 jam.`);
        }
      }
    }

    if (!fs.existsSync(resolvedPath)) {
      throw new Error(`Artifact with ID '${id}' not found or expired.`);
    }

    const stat = fs.lstatSync(resolvedPath);
    if (!stat.isFile() || stat.isSymbolicLink()) {
      throw new Error(`E_SECURITY_INVALID_FILE: Artifact target is not a regular file.`);
    }

    // Offset must be a finite number; negative/fractional values are clamped
    // so that slice(-n)-style tail-of-file leaks cannot occur.
    if (!Number.isFinite(offset)) {
      throw new Error(`E_INVALID_OFFSET: offset must be a finite number. Received: ${offset}`);
    }
    const effectiveOffset = Math.max(0, Math.floor(offset));

    if (!Number.isFinite(limit)) {
      throw new Error(`E_INVALID_LIMIT: limit must be a finite number. Received: ${limit}`);
    }
    const effectiveLimit = Math.min(Math.max(1, Math.floor(limit)), OUTPUT_CHAR_LIMIT);
    const windowEnd = effectiveOffset + effectiveLimit;

    // Stream the file in fixed-size chunks instead of loading it fully into
    // memory. UTF-8 decoding is incremental so multi-byte characters and
    // surrogate pairs are never split across chunk boundaries.
    const fd = fs.openSync(resolvedPath, 'r');
    let totalChars = 0;
    let chunk = '';
    try {
      const decoder = new StringDecoder('utf8');
      const buf = Buffer.allocUnsafe(READ_CHUNK_BYTES);
      let position = 0;
      for (;;) {
        const bytesRead = fs.readSync(fd, buf, 0, buf.length, position);
        if (bytesRead === 0) break;
        const text = decoder.write(buf.subarray(0, bytesRead));
        const chunkStart = totalChars;
        totalChars += text.length;
        const lo = Math.max(effectiveOffset, chunkStart);
        const hi = Math.min(windowEnd, totalChars);
        if (hi > lo) {
          chunk += text.slice(lo - chunkStart, hi - chunkStart);
        }
        position += bytesRead;
      }
      const tail = decoder.end();
      if (tail.length > 0) {
        const chunkStart = totalChars;
        totalChars += tail.length;
        const lo = Math.max(effectiveOffset, chunkStart);
        const hi = Math.min(windowEnd, totalChars);
        if (hi > lo) {
          chunk += tail.slice(lo - chunkStart, hi - chunkStart);
        }
      }
    } finally {
      fs.closeSync(fd);
    }

    const remainingChars = Math.max(0, totalChars - (effectiveOffset + chunk.length));

    return {
      content: chunk,
      totalChars,
      remainingChars,
    };
  }

  /**
   * Clean expired artifacts based on TTL (24 hours)
   */
  public cleanExpiredArtifacts(ttlHours: number = 24): number {
    if (!fs.existsSync(this.artifactsDir)) return 0;
    const resolvedBase = path.resolve(this.artifactsDir);
    const files = fs.readdirSync(resolvedBase);
    const now = Date.now();
    const maxAgeMs = ttlHours * 3600 * 1000;
    let deleted = 0;

    // 1) Artefak terekam di DB: hapus row + file berdasarkan expires_at.
    if (this.db) {
      try {
        const expired = this.db
          .prepare(`SELECT id, content_path FROM artifacts WHERE expires_at < datetime('now')`)
          .all() as Array<{ id: string; content_path: string }>;
        for (const row of expired) {
          try {
            const p = path.resolve(row.content_path);
            if (p.startsWith(resolvedBase + path.sep) && fs.existsSync(p)) {
              fs.unlinkSync(p);
            }
          } catch {
            // abaikan
          }
          try {
            this.db.prepare('DELETE FROM artifacts WHERE id = ?').run(row.id);
          } catch {
            // abaikan
          }
          deleted++;
        }
      } catch {
        // tabel artifacts mungkin belum ada di DB lama — lanjut ke sweep file
      }
    }

    // 2) Sweep file yatim / legacy berdasarkan mtime ( TTL yang sama ).
    const tracked = new Set<string>();
    if (this.db) {
      try {
        for (const r of this.db.prepare('SELECT id FROM artifacts').all() as Array<{ id: string }>) {
          tracked.add(`${r.id}.dat`);
        }
      } catch {
        // abaikan
      }
    }

    for (const file of files) {
      if (!file.endsWith('.dat')) continue;
      if (tracked.has(file)) continue; // sudah ditangani via expires_at DB
      const filePath = path.join(resolvedBase, file);
      const resolvedFile = path.resolve(filePath);
      if (!resolvedFile.startsWith(resolvedBase + path.sep)) continue;

      try {
        const stat = fs.lstatSync(resolvedFile);
        if (stat.isSymbolicLink() || !stat.isFile()) continue;
        if (now - stat.mtimeMs > maxAgeMs) {
          fs.unlinkSync(resolvedFile);
          deleted++;
        }
      } catch {
        // ignore errors during cleanup
      }
    }

    return deleted;
  }
}
