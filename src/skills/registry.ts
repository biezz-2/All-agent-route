/**
 * SkillRegistry — memindai direktori skill (Hermes/Claude/agents) dan
 * mendaftarkan tiap SKILL.md sebagai tool Tier-0 read-only di gateway.
 *
 * Skills adalah paket instruksi (prompt), bukan eksekusi langsung — tool
 * `skill::<name>` mengembalikan konten SKILL.md (via output governor,
 * terpotong + artifact bila >12K char) agar klien bisa memuat instruksinya.
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type Database from 'better-sqlite3';
import { GatewayCore } from '../core/gateway.js';

export const SKILLS_SERVER_ID = 'local-skills';

export interface SkillEntry {
  serverId: string;
  toolName: string; // sudah disanitasi ke charset identifier
  skillId: string; // <source>:<relpath> unik
  filePath: string;
  name: string;
  description: string;
}

const DEFAULT_SKILL_DIRS = [
  path.join(os.homedir(), '.hermes', 'skills'),
  path.join(os.homedir(), '.claude', 'skills'),
  path.join(os.homedir(), '.agents', 'skills'),
];

function parseFrontmatter(content: string): { name?: string; description?: string } {
  const m = content.match(/^---\s*\n([\s\S]*?)\n---/);
  if (!m) return {};
  const out: Record<string, string> = {};
  for (const line of m[1].split('\n')) {
    const kv = line.match(/^(\w+)\s*:\s*(.*)$/);
    if (kv) out[kv[1]] = kv[2].trim().replace(/^["']|["']$/g, '');
  }
  return { name: out.name, description: out.description };
}

function sanitizeToolName(raw: string): string {
  const cleaned = raw.replace(/[^a-zA-Z0-9._-]/g, '-').replace(/-{2,}/g, '-').replace(/^-|-$/g, '');
  return (cleaned || 'skill').slice(0, 100);
}

/** Pindai `dirs` (rekursif) untuk SKILL.md; return daftar skill ditemukan. */
export function scanSkills(dirs: string[] = DEFAULT_SKILL_DIRS): SkillEntry[] {
  const skills: SkillEntry[] = [];
  const seenToolNames = new Set<string>();

  for (const dir of dirs) {
    if (!fs.existsSync(dir)) continue;
    const source = path.basename(path.dirname(dir)).replace(/^\./, '') || path.basename(dir);
    const walk = (d: string) => {
      let entries: fs.Dirent[];
      try {
        entries = fs.readdirSync(d, { withFileTypes: true });
      } catch {
        return;
      }
      for (const e of entries) {
        const full = path.join(d, e.name);
        if (e.isDirectory()) {
          walk(full);
        } else if (e.isFile() && e.name === 'SKILL.md') {
          try {
            const content = fs.readFileSync(full, 'utf8');
            const fm = parseFrontmatter(content);
            const rel = path.relative(dir, path.dirname(full));
            const rawName = fm.name || rel || path.basename(path.dirname(full));
            let toolName = sanitizeToolName(rawName);
            // hindari tabrakan nama tool antar sumber
            if (seenToolNames.has(toolName)) toolName = sanitizeToolName(`${source}-${toolName}`);
            let suffix = 2;
            while (seenToolNames.has(toolName)) toolName = `${sanitizeToolName(rawName)}-${suffix++}`;
            seenToolNames.add(toolName);
            skills.push({
              serverId: SKILLS_SERVER_ID,
              toolName,
              skillId: `${source}:${rel || rawName}`,
              filePath: full,
              name: rawName,
              description: fm.description || `Skill: ${rawName}`,
            });
          } catch {
            // file tak terbaca -> lewati
          }
        }
      }
    };
    walk(dir);
  }
  return skills;
}

/**
 * Register semua skill ke gateway + upsert baris `servers`.
 * Return jumlah skill terdaftar.
 */
export function registerSkills(
  gateway: GatewayCore,
  db: Database.Database,
  dirs?: string[]
): { registered: number; skills: SkillEntry[] } {
  const skills = scanSkills(dirs);

  db.prepare(
    `INSERT INTO servers (id, display_name, transport, status)
     VALUES (?, 'Local Skills (SKILL.md registry)', 'local', 'ACTIVE')
     ON CONFLICT(id) DO UPDATE SET status = 'ACTIVE', updated_at = CURRENT_TIMESTAMP`
  ).run(SKILLS_SERVER_ID);

  for (const s of skills) {
    gateway.registerTool(
      SKILLS_SERVER_ID,
      {
        name: s.toolName,
        description: `${s.description} [skill: ${s.skillId}]`,
        inputSchema: { type: 'object', properties: {}, additionalProperties: false },
        annotations: { readOnlyHint: true },
      },
      { tier: 0, autoApprove: true }
    );
  }
  gateway.reloadIndex();
  return { registered: skills.length, skills };
}

/** Executor untuk tool skill: kembalikan konten SKILL.md apa adanya. */
export function skillExecutor(skills: SkillEntry[]) {
  const byTool = new Map(skills.map((s) => [s.toolName, s]));
  return async (_serverId: string, toolName: string): Promise<string> => {
    const s = byTool.get(toolName);
    if (!s) throw new Error(`E_SKILL_NOT_FOUND: skill '${toolName}' tidak terdaftar.`);
    return fs.readFileSync(s.filePath, 'utf8');
  };
}
