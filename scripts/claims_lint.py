#!/usr/bin/env python3
"""claims_lint.py — tandai angka inflated yang dikutip tanpa label wajib.

Scan docs/*.md dan benchmarks/**/*.md. Untuk setiap angka "terlarang"
(lihat docs/METRICS.md), pastikan minimal satu kata kunci konteks muncul
di baris yang sama atau baris tetangga (±1 baris).

Usage:
    python3 scripts/claims_lint.py [--strict] [path ...]

Exit code: 0 jika bersih, 1 jika ada pelanggaran (hanya dengan --strict).
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Setiap entri: (nama angka, regex angka, regex label wajib, catatan)
FORBIDDEN = [
    (
        "0,56% empty (by-construction empty_fallback)",
        re.compile(r"0[,.]56\s*%"),
        re.compile(r"by[- ]construction|empty_fallback|by design|by-design", re.I),
        "empty_fallback by-construction, bukan metrik kualitas",
    ),
    (
        "85,3% subset n=68 (post-hoc diagnostic)",
        re.compile(r"85[,.]3\s*%"),
        re.compile(r"post[- ]hoc|diagnostic|subset|n\s*=\s*68", re.I),
        "subset post-hoc n=68, bukan eval penuh",
    ),
    (
        "86,36% dev-44 Day-5 (label noisy)",
        re.compile(r"86[,.]36\s*%"),
        re.compile(r"dev[- ]?44|day[- ]?5|noisy|historis", re.I),
        "dev-44 Day-5 dengan label lama noisy",
    ),
    (
        "31,11% empty historis (runtime)",
        re.compile(r"31[,.]11\s*%"),
        re.compile(r"historis|runtime|state\.db", re.I),
        "empty rate runtime historis, beda konteks eval",
    ),
]

# Angka defensible — tidak ditandai, tapi dilaporkan opsional di summary.
SAFE_HINTS = re.compile(r"59[,.]3\s*%|64[,.]8\s*%|0[,.]419|12[.,]?817", re.I)

CONTEXT_LINES = 2  # baris sebelum & sesudah (agar header bullet/seksi ikut terbaca)


def iter_markdown_files(args):
    if args:
        for a in args:
            p = Path(a)
            if p.is_dir():
                yield from sorted(p.rglob("*.md"))
            elif p.suffix == ".md":
                yield p
        return
    yield from sorted((ROOT / "docs").glob("*.md"))
    benchmarks = ROOT / "benchmarks"
    if benchmarks.is_dir():
        yield from sorted(benchmarks.rglob("*.md"))


def scan_file(path):
    """Return list of (lineno, name, line_text) violations."""
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError as e:
        print(f"! cannot read {path}: {e}", file=sys.stderr)
        return []

    violations = []
    for i, line in enumerate(lines):
        for name, num_re, label_re, note in FORBIDDEN:
            if not num_re.search(line):
                continue
            # konteks: baris ini + tetangga
            lo, hi = max(0, i - CONTEXT_LINES), min(len(lines), i + CONTEXT_LINES + 1)
            context = "\n".join(lines[lo:hi])
            if not label_re.search(context):
                violations.append((i + 1, name, note, line.strip()))
    return violations


def main(argv):
    strict = "--strict" in argv
    paths = [a for a in argv if not a.startswith("--")]

    total_violations = 0
    total_hits = 0
    files_scanned = 0

    for path in iter_markdown_files(paths):
        files_scanned += 1
        rel = path.relative_to(ROOT) if path.is_absolute() else path
        try:
            rel = path.relative_to(ROOT)
        except ValueError:
            pass
        viols = scan_file(path)
        if viols:
            print(f"== {rel}")
            for lineno, name, note, text in viols:
                total_violations += 1
                print(f"  L{lineno}: {name}")
                print(f"       ({note})")
                print(f"       > {text[:160]}")
        # hitung angka terlarang yang sudah berlabel (untuk ringkasan)
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for _, num_re, _, _ in FORBIDDEN:
            total_hits += len(num_re.findall(text))

    print()
    print(f"Scanned {files_scanned} file(s). "
          f"{total_violations} violation(s) dari {total_hits} angka terlarang.")
    print("Kebijakan: docs/METRICS.md")

    if strict and total_violations:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
