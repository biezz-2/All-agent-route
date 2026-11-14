import Database from 'better-sqlite3';
import path from 'node:path';
import fs from 'node:fs';
import os from 'node:os';

export interface DatabaseConfig {
  dbPath?: string;
  inMemory?: boolean;
}

export function getOmniGateDir(): string {
  const dir = path.join(os.homedir(), '.omnigate');
  if (!fs.existsSync(dir)) {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  }
  return dir;
}

export function getArtifactsDir(): string {
  const dir = path.join(getOmniGateDir(), 'artifacts');
  if (!fs.existsSync(dir)) {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  }
  return dir;
}

export function initDatabase(config: DatabaseConfig = {}): Database.Database {
  const defaultPath = path.join(getOmniGateDir(), 'omnigate.db');
  const targetPath = config.inMemory ? ':memory:' : (config.dbPath || defaultPath);

  const db = new Database(targetPath);

  // WAL mode for concurrency and performance
  db.pragma('journal_mode = WAL');
  db.pragma('synchronous = NORMAL');
  db.pragma('foreign_keys = ON');

  // Skema v2.1
  db.exec(`
    CREATE TABLE IF NOT EXISTS client_tokens (
      id TEXT PRIMARY KEY,
      client_name TEXT NOT NULL,
      token_hash TEXT NOT NULL,
      permissions TEXT DEFAULT 'AGENT',
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
      last_used_at DATETIME
    );

    CREATE TABLE IF NOT EXISTS servers (
      id TEXT PRIMARY KEY,
      display_name TEXT NOT NULL,
      transport TEXT NOT NULL,
      command TEXT,
      command_hash TEXT,
      args TEXT,
      env_var_names TEXT,
      url TEXT,
      status TEXT DEFAULT 'ACTIVE',
      is_stateful INTEGER DEFAULT 0,
      idle_timeout_seconds INTEGER DEFAULT 900,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
      updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE TABLE IF NOT EXISTS tools (
      id TEXT PRIMARY KEY,
      server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
      name TEXT NOT NULL,
      description_full TEXT NOT NULL,
      description_compact TEXT NOT NULL,
      schema_json TEXT NOT NULL,
      annotations_json TEXT,
      approved_hash TEXT NOT NULL,
      pending_hash TEXT,
      pending_schema_json TEXT,
      pending_description_full TEXT,
      pending_description_compact TEXT,
      pending_annotations_json TEXT,
      schema_diff_json TEXT,
      tier INTEGER DEFAULT 1,
      is_pinned INTEGER DEFAULT 0,
      is_enabled INTEGER DEFAULT 0,
      status TEXT DEFAULT 'PENDING_APPROVAL',
      embedding BLOB,
      updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE TABLE IF NOT EXISTS skills (
      id TEXT PRIMARY KEY,
      name TEXT NOT NULL,
      description TEXT NOT NULL,
      file_path TEXT NOT NULL,
      content_hash TEXT NOT NULL,
      is_offloaded INTEGER DEFAULT 1,
      embedding BLOB,
      updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE TABLE IF NOT EXISTS artifacts (
      id TEXT PRIMARY KEY,
      tool_id TEXT NOT NULL,
      session_id TEXT,
      content_path TEXT NOT NULL,
      byte_size INTEGER NOT NULL,
      char_size INTEGER NOT NULL,
      mime_type TEXT NOT NULL,
      is_binary INTEGER DEFAULT 0,
      expires_at DATETIME NOT NULL,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE TABLE IF NOT EXISTS audit_logs (
      id TEXT PRIMARY KEY,
      session_id TEXT,
      client_id TEXT REFERENCES client_tokens(id),
      tool_id TEXT,
      action_tier TEXT NOT NULL,
      args_hash TEXT NOT NULL,
      masked_args_json TEXT,
      status TEXT NOT NULL,
      latency_ms REAL NOT NULL,
      output_chars INTEGER,
      artifact_id TEXT REFERENCES artifacts(id),
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE INDEX IF NOT EXISTS idx_tools_server ON tools(server_id);
    CREATE INDEX IF NOT EXISTS idx_tools_tier ON tools(tier);
    CREATE INDEX IF NOT EXISTS idx_artifacts_expires ON artifacts(expires_at);
    CREATE INDEX IF NOT EXISTS idx_audit_created ON audit_logs(created_at);
  `);

  // Migration: add pending_* columns to pre-existing tools tables (v2.1 -> v2.2)
  const pendingColumns = [
    'pending_schema_json TEXT',
    'pending_description_full TEXT',
    'pending_description_compact TEXT',
    'pending_annotations_json TEXT',
  ];
  const existingCols = new Set(
    (db.prepare("PRAGMA table_info(tools)").all() as Array<{ name: string }>).map((c) => c.name)
  );
  for (const colDef of pendingColumns) {
    const colName = colDef.split(' ')[0];
    if (!existingCols.has(colName)) {
      db.exec(`ALTER TABLE tools ADD COLUMN ${colDef}`);
    }
  }

  return db;
}
