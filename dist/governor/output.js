import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { getArtifactsDir } from '../db/schema.js';
export const OUTPUT_CHAR_LIMIT = 12000; // ~3000 tokens
export class OutputGovernor {
    artifactsDir;
    constructor(artifactsDir) {
        this.artifactsDir = artifactsDir || getArtifactsDir();
    }
    /**
     * Save content to artifact file with strict chmod 600 permissions
     */
    saveArtifact(content, mimeType, isBinary = false) {
        const id = crypto.randomUUID();
        const filePath = path.join(this.artifactsDir, `${id}.dat`);
        fs.writeFileSync(filePath, content, { mode: 0o600, encoding: isBinary ? 'binary' : 'utf8' });
        return { id, filePath };
    }
    /**
     * Process raw output from tool execution, enforcing limit and format-aware truncation
     */
    govern(output, mimeTypeHint = 'text/plain') {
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
        let parsed = null;
        if (mimeTypeHint === 'application/json' || (output.trim().startsWith('{') && output.trim().endsWith('}'))) {
            try {
                parsed = JSON.parse(output);
                isJson = true;
            }
            catch {
                isJson = false;
            }
        }
        const { id, filePath } = this.saveArtifact(output, isJson ? 'application/json' : mimeTypeHint);
        let summaryText = '';
        if (isJson && parsed && typeof parsed === 'object') {
            const keys = Object.keys(parsed);
            summaryText = `[OmniGate Output Governor: JSON output truncated (${charSize} chars, ${byteSize} bytes). Root keys: ${keys.slice(0, 10).join(', ')}${keys.length > 10 ? ` and ${keys.length - 10} more` : ''}. Full output saved to artifact ID: ${id}. Use read_artifact(artifact_id="${id}", offset=0, limit=12000) to inspect.]`;
        }
        else {
            const head = output.slice(0, 2000);
            const tail = output.slice(-2000);
            summaryText = `${head}\n\n[... OmniGate Output Governor: Truncated ${charSize - 4000} characters. Full artifact ID: ${id} saved at ${filePath}. Use read_artifact(artifact_id="${id}", offset=2000, limit=12000) to read remaining chunks ...]\n\n${tail}`;
        }
        return {
            isTruncated: true,
            content: summaryText,
            artifactId: id,
            charSize,
            byteSize,
            mimeType: isJson ? 'application/json' : mimeTypeHint,
        };
    }
    /**
     * Read artifact chunk up to 12,000 characters
     */
    readArtifact(id, offset = 0, limit = OUTPUT_CHAR_LIMIT) {
        const filePath = path.join(this.artifactsDir, `${id}.dat`);
        if (!fs.existsSync(filePath)) {
            throw new Error(`Artifact with ID '${id}' not found or expired.`);
        }
        const effectiveLimit = Math.min(Math.max(1, limit), OUTPUT_CHAR_LIMIT);
        const content = fs.readFileSync(filePath, 'utf8');
        const totalChars = content.length;
        const chunk = content.slice(offset, offset + effectiveLimit);
        const remainingChars = Math.max(0, totalChars - (offset + chunk.length));
        return {
            content: chunk,
            totalChars,
            remainingChars,
        };
    }
    /**
     * Clean expired artifacts based on TTL (24 hours)
     */
    cleanExpiredArtifacts(ttlHours = 24) {
        if (!fs.existsSync(this.artifactsDir))
            return 0;
        const files = fs.readdirSync(this.artifactsDir);
        const now = Date.now();
        const maxAgeMs = ttlHours * 3600 * 1000;
        let deleted = 0;
        for (const file of files) {
            const filePath = path.join(this.artifactsDir, file);
            try {
                const stats = fs.statSync(filePath);
                if (now - stats.mtimeMs > maxAgeMs) {
                    fs.unlinkSync(filePath);
                    deleted++;
                }
            }
            catch {
                // ignore errors during cleanup
            }
        }
        return deleted;
    }
}
