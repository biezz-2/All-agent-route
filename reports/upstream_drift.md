# B1: Upstream Drift Report — hermes-agent tool_search

Date: 2026-11-XX · Agent: B1 · Upstream: `~/.hermes/hermes-agent` (READ-ONLY, untouched)

## Commands run
`git log b200f5bc..origin/main -- tools/tool_search{,_catalog,_validation}.py` · `git diff b200f5bc origin/main` (stat) · rev-parse/merge-base/rev-list/git grep (read-only)

## Findings
- **Range `b200f5bc..origin/main` is EMPTY (0 commits).** `git rev-list --count` = 0.
- `origin/main` tip `d4d2ab7` (2026-10-10) is a **direct ancestor** of base `b200f5bc` (2026-11-03); our base is **10,486 commits ahead** of `origin/main`.
- All three target files exist at `origin/main` (blobs ba59457 / d46ab15 / c2e45e2).
- `git grep` at `origin/main` and `HEAD`: none of `relaxed_gate`, `name_weight`, `server_routing`, `consistent_stemming`, `empty_fallback` — **upstream has NOT adopted our fixes**.
- Upstream commits touching these files are all already in our ancestry (079b38cd07, 95505c60e9, 5f95fac626, 4388913e20, f62ad7f676, 55d558b45d, eb2edce53a, ceaef9ad59, 3bf97898ac) — no overlap.

## Adoption status
| Fix | Upstream |
|---|---|
| relaxed_gate | NOT adopted |
| name_weight | NOT adopted |
| server_routing | NOT adopted |
| consistent_stemming | NOT adopted |
| empty_fallback | NOT adopted |

## Rebase conflict risk
- **Currently ZERO** — nothing to rebase onto; range empty.
- Caveat: `origin/main` may be a stale ref (no fetch; network disallowed). If upstream later
  lands commits on `tools/tool_search*.py` after `b200f5bc`, our flag-gated additions
  (a4b6a39→a1e6cb5 on `agent/B1`) would conflict only in shared scoring/search hunks — small.
- Upstream checkout has unrelated pre-existing local mods (`pm/package.py`,
  `tools/environments/local_env_policy.py`) — ignored, not ours.
