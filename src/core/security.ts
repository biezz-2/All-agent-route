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

/**
 * Masks sensitive parameters in arguments (API keys, passwords, tokens) for Tier >= 1 audit log.
 * Evaluates both field names and known sensitive value formats (sk-..., ghp_..., sb_...).
 */
export function maskSensitiveArgs(args: Record<string, unknown>): Record<string, unknown> {
  const sensitiveKeyPattern = /^(.*_)?(token|key|secret|password|passwd|auth|authorization|credential|cert|api_key|access_token|private_key)(_.*)?$/i;
  const sensitiveValuePattern = /^(sk-[a-zA-Z0-9_-]{20,}|ghp_[a-zA-Z0-9]{30,}|sbp_[a-zA-Z0-9]{30,}|Bearer\s+[a-zA-Z0-9._-]{20,})/i;

  const result: Record<string, unknown> = {};

  for (const [k, v] of Object.entries(args)) {
    if (sensitiveKeyPattern.test(k)) {
      result[k] = '***REDACTED***';
    } else if (typeof v === 'string' && sensitiveValuePattern.test(v)) {
      result[k] = '***REDACTED_BY_VALUE***';
    } else if (v && typeof v === 'object' && !Array.isArray(v)) {
      result[k] = maskSensitiveArgs(v as Record<string, unknown>);
    } else if (Array.isArray(v)) {
      result[k] = v.map((item) =>
        item && typeof item === 'object' ? maskSensitiveArgs(item as Record<string, unknown>) : item
      );
    } else {
      result[k] = v;
    }
  }

  return result;
}
