#!/usr/bin/env python3
"""
Modul Redaksi Terpadu untuk Dataset & Benchmark Sprint 0 (Hari 6 - Butir 1).
Mencakup:
1. Redaksi berbasis regex untuk seluruh format token/secret & PII:
   - github_pat_, ghp_, gho_, ghu_/ghs_/ghr_
   - sk-, sbp_, xox[baprs]-, AKIA/ASIA
   - Bearer token & JWT (eyJ...)
   - Nomor telepon Indonesia (+628..., 628..., 08..., termasuk JID WhatsApp @c.us / @s.whatsapp.net)
   - Undangan Discord (discord.gg/..., discord.com/invite/...)
   - Slack User ID (<@U0...> maupun U0...)
   - Pasangan key=value / key: value untuk password/secret/api_key/token
2. Redaksi rekursif berbasis nama field (key JSON/dict) untuk struktur bersarang.
"""

import re
from typing import Any

SCAN_PATTERNS: dict[str, re.Pattern[str]] = {
    "github_pat": re.compile(r"\bgithub_pat_[A-Za-z0-9_]{10,}\b"),
    "ghp": re.compile(r"\bghp_[A-Za-z0-9]{15,}\b"),
    "gho": re.compile(r"\bgho_[A-Za-z0-9]{15,}\b"),
    "gh_other": re.compile(r"\bgh[usr]_[A-Za-z0-9]{15,}\b"),
    "sk": re.compile(r"\bsk-[A-Za-z0-9_-]{16,}\b"),
    "sbp": re.compile(r"\bsbp_[A-Za-z0-9]{15,}\b"),
    "xox": re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b"),
    "akia": re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
    "jwt": re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b"),
    "bearer": re.compile(r"(?i)\bBearer\s+(?!\[REDACTED)[A-Za-z0-9_.\-~+/=]{12,}"),
    "phone_62": re.compile(
        r"(?<![0-9A-Za-z.])(?:\+?62|0)8[0-9]{7,13}(?:@(?:c\.us|s\.whatsapp\.net))?\b"
        r"|\b62[0-9]{8,14}@(?:c\.us|s\.whatsapp\.net|g\.us)\b"
    ),
    "discord_invite": re.compile(
        r"(?:https?://)?(?:www\.)?(?:discord\.gg|discord(?:app)?\.com/invite)/[A-Za-z0-9-]{2,32}"
    ),
    "slack_user_id": re.compile(r"<@U[A-Z0-9]{8,12}>|\bU[0-9][A-Z0-9]{7,11}\b"),
}

REPLACEMENT_RULES: list[tuple[re.Pattern[str], str]] = [
    (SCAN_PATTERNS["github_pat"], "[REDACTED_GITHUB_PAT]"),
    (SCAN_PATTERNS["ghp"], "[REDACTED_GITHUB_KEY]"),
    (SCAN_PATTERNS["gho"], "[REDACTED_GITHUB_OAUTH]"),
    (SCAN_PATTERNS["gh_other"], "[REDACTED_GITHUB_TOKEN]"),
    (SCAN_PATTERNS["sk"], "[REDACTED_OPENAI_KEY]"),
    (SCAN_PATTERNS["sbp"], "[REDACTED_SUPABASE_KEY]"),
    (SCAN_PATTERNS["xox"], "[REDACTED_SLACK_TOKEN]"),
    (SCAN_PATTERNS["akia"], "[REDACTED_AWS_KEY]"),
    (SCAN_PATTERNS["jwt"], "[REDACTED_JWT]"),
    (
        re.compile(r"(?i)\b(Bearer\s+)(?!\[REDACTED)[A-Za-z0-9_.\-~+/=]{12,}"),
        r"\1[REDACTED_BEARER_TOKEN]",
    ),
    (SCAN_PATTERNS["phone_62"], "[REDACTED_PHONE_62]"),
    (SCAN_PATTERNS["discord_invite"], "[REDACTED_DISCORD_INVITE]"),
    (SCAN_PATTERNS["slack_user_id"], "[REDACTED_SLACK_USER_ID]"),
    (
        re.compile(
            r"(?i)\b((?:password|passwd|secret|api[-_]?key|access[-_]?token|auth[-_]?token|private[-_]?key|client[-_]?secret)\s*[:=]\s*)(?!\[REDACTED)[^\s,;\"'\])}]+"
        ),
        r"\1[REDACTED_SECRET]",
    ),
]

SENSITIVE_FIELD_NAME_RE = re.compile(
    r"^(?:"
    r"password|passwd|user_password|secret|secret_val|client_secret|webhook_secret|"
    r"api_key|apikey|api-key|access_token|refresh_token|auth_token|bearer_token|"
    r"private_key|supabase_key|github_pat|github_token|slack_token|openai_key|"
    r"phone|phone_number|whatsapp_jid|Authorization|Cookie|Set-Cookie"
    r")$|"
    r"(?:_password|_secret|_api_key|_access_token|_refresh_token|_private_key|^api_key_|^secret_)",
    re.IGNORECASE,
)


def scan_text_counts(text: str) -> dict[str, int]:
    """Pindai teks dan kembalikan HANYA jumlah temuan per kategori (tanpa nilai secret)."""
    if not text:
        return {}
    counts: dict[str, int] = {}
    for name, pattern in SCAN_PATTERNS.items():
        matches = pattern.findall(text)
        if matches:
            counts[name] = len(matches)
    return counts


def redact_text(text: str) -> str:
    """Redaksi seluruh pola secret dan PII di dalam string."""
    if not text or not isinstance(text, str):
        return text
    out = text
    for pattern, repl in REPLACEMENT_RULES:
        out = pattern.sub(repl, out)
    return out


def is_sensitive_field_name(field_name: str) -> bool:
    """Periksa apakah nama field JSON/dict tergolong rahasia/sensitif."""
    if not isinstance(field_name, str):
        return False
    return bool(SENSITIVE_FIELD_NAME_RE.search(field_name.strip()))


def redact_object(obj: Any) -> Any:
    """Redaksi rekursif berdasarkan nama field (dict key) dan pola nilai string."""
    if isinstance(obj, str):
        return redact_text(obj)
    if isinstance(obj, list):
        return [redact_object(item) for item in obj]
    if isinstance(obj, dict):
        out: dict[Any, Any] = {}
        for k, v in obj.items():
            if is_sensitive_field_name(str(k)):
                if isinstance(v, (str, int, float)) and v != "":
                    out[k] = "[REDACTED_BY_FIELD_NAME]"
                elif isinstance(v, (dict, list)):
                    out[k] = "[REDACTED_BY_FIELD_NAME]"
                else:
                    out[k] = v
            else:
                out[k] = redact_object(v)
        return out
    return obj
