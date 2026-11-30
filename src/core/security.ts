import crypto from 'node:crypto';

export type ToolTier = 0 | 1 | 2; // 0 = READ, 1 = WRITE, 2 = DESTRUCTIVE

export interface ToolDefinition {
  name: string;
  description?: string;
  inputSchema?: Record<string, unknown>;
  annotations?: Record<string, unknown>;
}

/**
 * RFC 8785 canonical JSON serializer implementation for deterministic hashing.
 */
export function canonicalizeJson(obj: unknown): string {
  if (obj === null || typeof obj !== 'object') {
    return JSON.stringify(obj);
  }

  if (Array.isArray(obj)) {
    return '[' + obj.map((item) => canonicalizeJson(item)).join(',') + ']';
  }

  const sortedKeys = Object.keys(obj as Record<string, unknown>).sort();
  const pairs = sortedKeys.map((key) => {
    const val = (obj as Record<string, unknown>)[key];
    return JSON.stringify(key) + ':' + canonicalizeJson(val);
  });

  return '{' + pairs.join(',') + '}';
}

/**
 * Calculates SHA-256 hash using RFC 8785 Canonical JSON representation.
 */
export function computeCanonicalToolHash(tool: ToolDefinition): string {
  const normalized = {
    name: tool.name || '',
    description: tool.description || '',
    inputSchema: tool.inputSchema || {},
    annotations: tool.annotations || {},
  };
  const canonicalJson = canonicalizeJson(normalized);
  return crypto.createHash('sha256').update(canonicalJson, 'utf8').digest('hex');
}

/**
 * Extracts compact description deterministically (first sentence, max 180 chars).
 */
export function extractCompactDescription(description?: string): string {
  if (!description) return '';
  const cleaned = description
    .replace(/[#*`_[\]()]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  const match = cleaned.match(/^([^.?!]+[.?!])/);
  let sentence = match ? match[1].trim() : cleaned;
  if (sentence.length > 180) {
    sentence = sentence.slice(0, 177) + '...';
  }
  return sentence;
}

const SENSITIVE_KEY_SEGMENTS = new Set([
  'token', 'key', 'secret', 'password', 'passwd', 'auth',
  'authorization', 'credential', 'cert', 'apikey',
]);

const SENSITIVE_VALUE_PATTERN = new RegExp(
  [
    'sk-[a-zA-Z0-9_-]{20,}',
    'gh[pousr]_[a-zA-Z0-9]{20,}',
    'github_pat_[a-zA-Z0-9_]{20,}',
    'sbp_[a-zA-Z0-9]{20,}',
    'xox[baprs]-[a-zA-Z0-9-]{10,}',
    '(?:AKIA|ASIA)[A-Z0-9]{16}',
    'eyJ[a-zA-Z0-9_-]{10,}\\.[a-zA-Z0-9_-]{10,}\\.[a-zA-Z0-9_-]{5,}',
    'Bearer\\s+[a-zA-Z0-9._-]{20,}',
  ].join('|'),
  'i'
);

const MAX_MASK_DEPTH = 20;

function isSensitiveKey(key: string): boolean {
  const normalized = key
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .toLowerCase();
  return normalized
    .split(/[_\-.\s]+/)
    .some((segment) => SENSITIVE_KEY_SEGMENTS.has(segment));
}

function maskValue(
  value: unknown,
  seen: WeakSet<object>,
  depth: number
): unknown {
  if (typeof value === 'string') {
    return SENSITIVE_VALUE_PATTERN.test(value) ? '***REDACTED_BY_VALUE***' : value;
  }
  if (!value || typeof value !== 'object') {
    return value;
  }
  if (seen.has(value)) {
    return '[Circular]';
  }
  if (depth >= MAX_MASK_DEPTH) {
    return '[DepthLimit]';
  }
  seen.add(value);
  try {
    if (Array.isArray(value)) {
      return value.map((item) => maskValue(item, seen, depth + 1));
    }
    return maskSensitiveArgsInternal(value as Record<string, unknown>, seen, depth + 1);
  } finally {
    seen.delete(value);
  }
}

function maskSensitiveArgsInternal(
  args: Record<string, unknown>,
  seen: WeakSet<object>,
  depth: number
): Record<string, unknown> {
  const result: Record<string, unknown> = {};

  for (const [k, v] of Object.entries(args)) {
    if (isSensitiveKey(k)) {
      result[k] = '***REDACTED***';
    } else {
      result[k] = maskValue(v, seen, depth);
    }
  }

  return result;
}

/**
 * Masks sensitive parameters in arguments (API keys, passwords, tokens) for Tier >= 1 audit log.
 * Evaluates both field names and known sensitive value formats (sk-..., ghp_..., sb_...).
 * Hardened: cycle-safe (WeakSet), depth-capped, masks secrets inside arrays, and detects
 * apikey/api-key/apiKey/accessToken style keys plus additional token formats
 * (github_pat_, gho_/gh[usr]_, xox*, AKIA/ASIA, JWT) via substring scan.
 */
export function maskSensitiveArgs(args: Record<string, unknown>): Record<string, unknown> {
  return maskSensitiveArgsInternal(args, new WeakSet<object>(), 0);
}
