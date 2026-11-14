#!/usr/bin/env python3
"""Tests for scripts/token_count.py (A9 canonical token counter)."""

import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import token_count as tc  # noqa: E402

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REAL_PAYLOAD = os.path.join(REPO_ROOT, "benchmarks/sprint0/raw/raw_request_payload.json")
REAL_CACHE = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")


def make_fixture(tmpdir):
    """Tiny payload + cache exercising placeholders, unicode, ordering."""
    payload = {
        "model": "test",
        "mcp_tools_active": [
            {"server": "srvA", "name": "tool_one", "description": "dèsc—one",
             "inputSchema": {"type": "object", "properties": {"x": {"type": "string"}}}},
            {"server": "srvA", "name": None, "description": None, "inputSchema": None},
            {"server": "srvB", "name": None, "description": None, "inputSchema": None},
            {"server": "srvB", "name": "tool_two", "description": "", "inputSchema": None},
        ],
    }
    cache = {
        "srvA": {"utility_tools": [
            {"schema": {"name": "mcp__srvA__list_resources",
                        "description": "List A resources",
                        "parameters": {"type": "object", "properties": {}}},
             "handler_key": "list_resources"},
        ]},
        "srvB": {"utility_tools": [
            {"schema": {"name": "mcp__srvB__read_resource",
                        "description": "Read B resource",
                        "parameters": {"type": "object", "properties": {"uri": {"type": "string"}}}},
             "handler_key": "read_resource"},
        ]},
    }
    p_path = os.path.join(tmpdir, "payload.json")
    c_path = os.path.join(tmpdir, "cache.json")
    with open(p_path, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False)
    with open(c_path, "w", encoding="utf-8") as f:
        json.dump(cache, f, ensure_ascii=False)
    return p_path, c_path


class TestNormalization(unittest.TestCase):
    def test_wire_shape_and_placeholder_resolution(self):
        with tempfile.TemporaryDirectory() as td:
            p, c = make_fixture(td)
            res = tc.reconcile(p, c)
            self.assertEqual(res["total_tools"], 4)
            self.assertEqual(res["total_placeholders"], 2)
            self.assertEqual(res["placeholders_resolved"], 2)
            self.assertEqual(res["placeholders_unresolved"], 0)
            names = {r["name"] for r in res["resolved_names"]}
            self.assertEqual(names, {"mcp__srvA__list_resources", "mcp__srvB__read_resource"})

    def test_per_server_breakdown_sums(self):
        with tempfile.TemporaryDirectory() as td:
            p, c = make_fixture(td)
            res = tc.reconcile(p, c)
            self.assertEqual(sum(s["tool_count"] for s in res["per_server"]), 4)
            self.assertEqual(sum(s["tokens"] for s in res["per_server"]),
                             res["canonical_total_tokens"])
            self.assertGreater(res["canonical_total_tokens"], 0)

    def test_unresolved_placeholder_when_cache_missing(self):
        with tempfile.TemporaryDirectory() as td:
            p, _ = make_fixture(td)
            missing = os.path.join(td, "nope.json")
            res = tc.reconcile(p, missing)
            self.assertEqual(res["placeholders_unresolved"], 2)
            self.assertEqual(res["placeholders_resolved"], 0)

    def test_serialization_is_ascii_preserving(self):
        # ensure_ascii=False: unicode stays literal, not \uXXXX escaped.
        wire = [{"type": "function", "function": {"name": "t", "description": "—", "parameters": {}}}]
        ser = tc.canonical_serialize(wire)
        self.assertIn("—", ser)
        self.assertNotIn("\\u2014", ser)

    def test_count_tokens_label_consistent(self):
        self.assertEqual(tc.tokenizer_label().startswith("cl100k_base") or
                         tc.tokenizer_label().startswith("ESTIMATE"), True)
        # deterministic: same input -> same count
        self.assertEqual(tc.count_tokens("hello world"), tc.count_tokens("hello world"))


class TestRealPayload(unittest.TestCase):
    """Integration check against the real sprint0 payload (read-only)."""

    @unittest.skipUnless(os.path.exists(REAL_PAYLOAD), "real payload missing")
    def test_real_payload_22_placeholders_all_resolved(self):
        if not os.path.exists(REAL_CACHE):
            self.skipTest("mcp_schema_cache.json missing")
        res = tc.reconcile(REAL_PAYLOAD, REAL_CACHE)
        self.assertEqual(res["total_tools"], 314)
        self.assertEqual(res["total_placeholders"], 22)
        self.assertEqual(res["placeholders_resolved"], 22)
        self.assertEqual(res["placeholders_unresolved"], 0)
        # all resolved names follow mcp__<server>__<tool> convention
        for r in res["resolved_names"]:
            self.assertTrue(r["name"].startswith("mcp__"), r)


if __name__ == "__main__":
    unittest.main(verbosity=2)
