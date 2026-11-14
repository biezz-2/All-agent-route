#!/usr/bin/env python3
"""Detect query overlap between dev and test eval splits.

Reads benchmarks/sprint0/eval_dev_clean_100.json and
eval_test_clean_50.json, normalizes each query (lowercase + strip
punctuation), then reports:

- exact matches (normalized string equality)
- near-duplicates via token Jaccard >= 0.6 OR difflib.SequenceMatcher
  ratio >= 0.75

Output: reports/overlap_dev_test.md
"""
import json
import re
import string
import sys
from collections import Counter
from difflib import SequenceMatcher
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEV = ROOT / "benchmarks/sprint0/eval_dev_clean_100.json"
TEST = ROOT / "benchmarks/sprint0/eval_test_clean_50.json"
OUT = ROOT / "reports/overlap_dev_test.md"

JACCARD_MIN = 0.6
SEQRATIO_MIN = 0.75

PUNCT = str.maketrans("", "", string.punctuation)


def norm(s: str) -> str:
    return re.sub(r"\s+", " ", s.lower().translate(PUNCT)).strip()


def tokens(s: str) -> set:
    return set(norm(s).split())


def jaccard(a: set, b: set) -> float:
    if not a and not b:
        return 1.0
    return len(a & b) / len(a | b) if (a | b) else 0.0


def load(path: Path) -> list[dict]:
    data = json.loads(path.read_text())
    return data["items"]


def main() -> int:
    dev = load(DEV)
    test = load(TEST)
    print(f"dev items: {len(dev)}, test items: {len(test)}")

    exact = []   # (dev_query, test_query, msg_ids)
    near = []    # (dev_query, test_query, jaccard, seqratio)

    seen_pairs = set()
    for d in dev:
        for t in test:
            dq = " ".join(d.get("merged_queries") or [d.get("query", "")])
            tq = " ".join(t.get("merged_queries") or [t.get("query", "")])
            nd, nt = norm(dq), norm(tq)
            if not nd or not nt:
                continue
            if nd == nt:
                exact.append((dq, tq, d.get("msg_id"), t.get("msg_id")))
            else:
                j = jaccard(tokens(dq), tokens(tq))
                r = SequenceMatcher(None, nd, nt).ratio()
                if j >= JACCARD_MIN or r >= SEQRATIO_MIN:
                    near.append((dq, tq, j, r, d.get("msg_id"), t.get("msg_id")))

    # dedupe identical (dev,test) query pairs keeping best score
    best = {}
    for dq, tq, j, r, dm, tm in near:
        key = (norm(dq), norm(tq))
        if key not in best or (j + r) > (best[key][2] + best[key][3]):
            best[key] = (dq, tq, j, r, dm, tm)
    near = sorted(best.values(), key=lambda x: -(x[2] + x[3]))

    n_unique_dev = len({norm(d.get("query", "")) for d in dev})
    n_unique_test = len({norm(t.get("query", "")) for t in test})
    exact_keys = {(norm(a), norm(b)) for a, b, _, _ in exact}
    overlap_keys = exact_keys | {(norm(a), norm(b)) for a, b, *_ in near}

    lines = []
    lines.append("# Dev–Test Query Overlap Report")
    lines.append("")
    lines.append(f"- Dev split: `eval_dev_clean_100.json` ({len(dev)} items, {n_unique_dev} unique normalized queries)")
    lines.append(f"- Test split: `eval_test_clean_50.json` ({len(test)} items, {n_unique_test} unique normalized queries)")
    lines.append("- Normalization: lowercase + strip punctuation + collapse whitespace")
    lines.append(f"- Fuzzy thresholds: token Jaccard >= {JACCARD_MIN} OR SequenceMatcher >= {SEQRATIO_MIN}")
    lines.append("")
    lines.append("## Summary")
    lines.append("")
    lines.append(f"- Exact normalized matches: **{len(exact)}**")
    lines.append(f"- Near-duplicate pairs (fuzzy): **{len(near)}**")
    lines.append(f"- Total overlapping dev↔test query pairs: **{len(overlap_keys)}**")
    lines.append(f"- Unique dev queries involved in overlap: **{len({a for a,_ in overlap_keys})}**")
    lines.append(f"- Unique test queries involved in overlap: **{len({b for _,b in overlap_keys})}**")
    lines.append("")

    def write_table(title, rows, extra_cols=False):
        lines.append(f"## {title}")
        lines.append("")
        if not rows:
            lines.append("_(none)_")
            lines.append("")
            return
        hdr = "| Dev query | Test query | Dev msg_id | Test msg_id |"
        if extra_cols:
            hdr = "| Dev query | Test query | Jaccard | SeqRatio | Dev msg_id | Test msg_id |"
        lines.append(hdr)
        lines.append("|" + "---|" * (hdr.count("|") - 1))
        for row in rows:
            dq, tq = row[0], row[1]
            if extra_cols:
                j, r, dm, tm = row[2], row[3], row[4], row[5]
                lines.append(f"| {dq} | {tq} | {j:.2f} | {r:.2f} | {dm} | {tm} |")
            else:
                dm, tm = row[2], row[3]
                lines.append(f"| {dq} | {tq} | {dm} | {tm} |")
        lines.append("")

    write_table("Exact Matches", exact)
    write_table("Near-Duplicates (fuzzy)", near, extra_cols=True)

    lines.append("## Recommendations")
    lines.append("")
    lines.append("- Dev/test overlap above ~10% of the test set suggests the clean split may leak; consider re-splitting by session_id rather than by message to prevent near-duplicates crossing splits.")
    lines.append("- For queries flagged as near-duplicates but not exact, decide whether they are acceptable paraphrases or should be de-duplicated (keep in dev, drop from test, or vice versa) before reporting retrieval metrics.")
    lines.append("- Exact matches should generally be removed from one side; they inflate eval scores and do not measure generalization.")
    lines.append("- Re-run `python3 scripts/detect_overlap.py` after any dataset change to keep this report current.")
    lines.append("")

    OUT.write_text("\n".join(lines))
    print(f"exact={len(exact)} near={len(near)} overlap_pairs={len(overlap_keys)}")
    print(f"wrote {OUT}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
