import crypto from 'node:crypto';
/**
 * RFC 8785 canonical JSON serializer implementation for deterministic hashing.
 */
export function canonicalizeJson(obj) {
    if (obj === null || typeof obj !== 'object') {
        return JSON.stringify(obj);
    }
    if (Array.isArray(obj)) {
        return '[' + obj.map((item) => canonicalizeJson(item)).join(',') + ']';
    }
    const sortedKeys = Object.keys(obj).sort();
    const pairs = sortedKeys.map((key) => {
        const val = obj[key];
        return JSON.stringify(key) + ':' + canonicalizeJson(val);
    });
    return '{' + pairs.join(',') + '}';
}
/**
 * Calculates SHA-256 hash using RFC 8785 Canonical JSON representation.
 */
export function computeCanonicalToolHash(tool) {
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
export function extractCompactDescription(description) {
    if (!description)
        return '';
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
 */
export function maskSensitiveArgs(args) {
    const sensitivePattern = /(key|token|secret|password|auth|credential|cert)/i;
    const result = {};
    for (const [k, v] of Object.entries(args)) {
        if (sensitivePattern.test(k)) {
            result[k] = '***REDACTED***';
        }
        else if (v && typeof v === 'object' && !Array.isArray(v)) {
            result[k] = maskSensitiveArgs(v);
        }
        else {
            result[k] = v;
        }
    }
    return result;
}
