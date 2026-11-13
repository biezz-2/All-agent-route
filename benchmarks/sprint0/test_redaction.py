#!/usr/bin/env python3
"""
Unit test untuk modul redactor.py (Hari 6 - Butir 1).
Menguji seluruh pola secret/PII (regex) dan redaksi rekursif berbasis nama field.
Nilai uji dikonstruksi secara dinamis agar file tes sendiri tidak memicu false-positive scanner statis.
"""

import os
import sys

_PROJECT_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../.."))
if _PROJECT_ROOT not in sys.path:
    sys.path.insert(0, _PROJECT_ROOT)

from benchmarks.sprint0.redactor import redact_object, redact_text, scan_text_counts


def test_redact_github_pat_and_gh_tokens():
    fake_pat = "github_" + "pat_" + "11ABCDEFG0123456789_abcdefghijklmnop"
    fake_ghp = "ghp_" + "A" * 36
    fake_gho = "gho_" + "B" * 36
    sample = f"Token1: {fake_pat}, Token2: {fake_ghp}, Token3: {fake_gho}"

    counts_before = scan_text_counts(sample)
    assert counts_before.get("github_pat") == 1
    assert counts_before.get("ghp") == 1
    assert counts_before.get("gho") == 1

    redacted = redact_text(sample)
    assert fake_pat not in redacted
    assert fake_ghp not in redacted
    assert fake_gho not in redacted
    assert "[REDACTED_GITHUB_PAT]" in redacted
    assert "[REDACTED_GITHUB_KEY]" in redacted
    assert "[REDACTED_GITHUB_OAUTH]" in redacted
    assert scan_text_counts(redacted) == {}


def test_redact_sk_sbp_xox_akia_jwt_bearer():
    fake_sk = "sk-" + "proj_" + "X" * 24
    fake_sbp = "sbp_" + "c" * 32
    fake_xox = "xoxb-" + "1234567890-1234567890-abcdef123456"
    fake_akia = "AKIA" + "IOSFODNN7EXAMPLE"
    fake_jwt = "eyJhbGciOiJIUzI1NiJ9." + "eyJzdWIiOiIxMjM0NTY3ODkwIn0." + "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
    fake_bearer = "Bearer " + "tok_" + "Z" * 24

    sample = f"{fake_sk} | {fake_sbp} | {fake_xox} | {fake_akia} | {fake_jwt} | {fake_bearer}"
    counts_before = scan_text_counts(sample)
    assert counts_before["sk"] == 1
    assert counts_before["sbp"] == 1
    assert counts_before["xox"] == 1
    assert counts_before["akia"] == 1
    assert counts_before["jwt"] == 1
    assert counts_before["bearer"] == 1

    redacted = redact_text(sample)
    assert scan_text_counts(redacted) == {}
    assert "[REDACTED_OPENAI_KEY]" in redacted
    assert "[REDACTED_SUPABASE_KEY]" in redacted
    assert "[REDACTED_SLACK_TOKEN]" in redacted
    assert "[REDACTED_AWS_KEY]" in redacted
    assert "[REDACTED_JWT]" in redacted
    assert "Bearer [REDACTED_BEARER_TOKEN]" in redacted


def test_redact_pii_phone_discord_slack():
    fake_phone1 = "628" + "1234567890" + "@c.us"
    fake_phone2 = "+628" + "9876543210"
    fake_discord = "https://discord." + "gg/AbCdEf123"
    fake_slack1 = "<@U0" + "ABCDEF123>"
    fake_slack2 = "U0" + "9XYZ12345"

    sample = f"WA: {fake_phone1} or {fake_phone2}, join {fake_discord}, ping {fake_slack1} and {fake_slack2}"
    counts_before = scan_text_counts(sample)
    assert counts_before["phone_62"] == 2
    assert counts_before["discord_invite"] == 1
    assert counts_before["slack_user_id"] == 2

    redacted = redact_text(sample)
    assert scan_text_counts(redacted) == {}
    assert redacted.count("[REDACTED_PHONE_62]") == 2
    assert "[REDACTED_DISCORD_INVITE]" in redacted
    assert redacted.count("[REDACTED_SLACK_USER_ID]") == 2


def test_redact_object_by_field_name_and_nested_values():
    fake_pat = "github_" + "pat_" + "99ZZZZZZZZZZZZZZZZZZZZZZZZZZZZ"
    payload = {
        "user": "alice",
        "api_key": "plain-unprefixed-secret-value",
        "nested": {
            "user_password": "my_password_123",
            "whatsapp_jid": "12345@c.us",
            "query": f"please check {fake_pat} in repo",
        },
        "items": [
            {"client_secret": "top-secret-client"},
            "normal text",
        ],
    }

    cleaned = redact_object(payload)
    assert cleaned["user"] == "alice"
    assert cleaned["api_key"] == "[REDACTED_BY_FIELD_NAME]"
    assert cleaned["nested"]["user_password"] == "[REDACTED_BY_FIELD_NAME]"
    assert cleaned["nested"]["whatsapp_jid"] == "[REDACTED_BY_FIELD_NAME]"
    assert fake_pat not in cleaned["nested"]["query"]
    assert "[REDACTED_GITHUB_PAT]" in cleaned["nested"]["query"]
    assert cleaned["items"][0]["client_secret"] == "[REDACTED_BY_FIELD_NAME]"
    assert cleaned["items"][1] == "normal text"
