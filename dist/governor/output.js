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
        if (!fs.existsSync(this.artifactsDir)) {
            fs.mkdirSync(this.artifactsDir, { recursive: true, mode: 0o700 });
        }
        else {
            fs.chmodSync(this.artifactsDir, 0o700);
        }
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
            // Return a 100% valid parseable JSON metadata envelope rather than broken raw text
            const envelope = {
                _omnigate_status: 'TRUNCATED_JSON',
                char_size: charSize,
                byte_size: byteSize,
                root_keys: keys.slice(0, 15),
                total_keys: keys.length,
                artifact_id: id,
                message: 'JSON output exceeds 12,000 characters limit. Use read_artifact to fetch full payload chunked.',
            };
            summaryText = JSON.stringify(envelope, null, 2);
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
        if (!fs.existsSync(resolvedPath)) {
            throw new Error(`Artifact with ID '${id}' not found or expired.`);
        }
        const stat = fs.lstatSync(resolvedPath);
        if (!stat.isFile() || stat.isSymbolicLink()) {
            throw new Error(`E_SECURITY_INVALID_FILE: Artifact target is not a regular file.`);
        }
        const effectiveLimit = Math.min(Math.max(1, limit), OUTPUT_CHAR_LIMIT);
        const content = fs.readFileSync(resolvedPath, 'utf8');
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
        const resolvedBase = path.resolve(this.artifactsDir);
        const files = fs.readdirSync(resolvedBase);
        const now = Date.now();
        const maxAgeMs = ttlHours * 3600 * 1000;
        let deleted = 0;
        for (const file of files) {
            if (!file.endsWith('.dat'))
                continue;
            const filePath = path.join(resolvedBase, file);
            const resolvedFile = path.resolve(filePath);
            if (!resolvedFile.startsWith(resolvedBase + path.sep))
                continue;
            try {
                const stat = fs.lstatSync(resolvedFile);
                if (stat.isSymbolicLink() || !stat.isFile())
                    continue;
                if (now - stat.mtimeMs > maxAgeMs) {
                    fs.unlinkSync(resolvedFile);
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
