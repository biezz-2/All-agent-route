# Secrets Policy

Per spec v2.2 §2.4, all secrets must be handled strictly as follows.

## Where secrets live

- Secrets are **only** sourced from environment variables or
  `~/.omnigate/secrets.env`.
- `~/.omnigate/secrets.env` must have permissions `chmod 600` (owner read/write only).
- Example:

  ```bash
  mkdir -p ~/.omnigate
  chmod 700 ~/.omnigate
  # ~/.omnigate/secrets.env
  export GITHUB_TOKEN=...
  export OPENAI_API_KEY=...
  chmod 600 ~/.omnigate/secrets.env
  ```

  ```bash
  set -a; source ~/.omnigate/secrets.env; set +a
  ```

## Forbidden

- **Never commit `.env` files or any file containing secret values** (tokens, API keys,
  private keys, passwords) to git.
- No secrets in code, config defaults, docs examples with real values, or commit messages.
- The repository `.gitignore` must ignore `.env`, `.env.*`, and `secrets.env`.

## Pre-commit hook

`hooks/pre-commit-secret-scan.sh` blocks commits that introduce secret-looking patterns
(GitHub/GitLab tokens, OpenAI `sk-`, Slack `xox*`, AWS `AKIA`/`ASIA`, JWTs, PEM private
keys). It scans added lines of staged files via `git diff --cached`.

### Manual activation

Git does not auto-load hooks from a `hooks/` folder; set `core.hooksPath` once per
worktree (or repo-wide):

```bash
git config core.hooksPath hooks
```

To verify:

```bash
git config core.hooksPath   # -> hooks
git config --get core.hooksPath || git config core.hooksPath hooks
```

The hook file must be executable:

```bash
chmod +x hooks/pre-commit-secret-scan.sh
```

To run the scan manually without committing:

```bash
git add <files>
bash hooks/pre-commit-secret-scan.sh
# or stage everything staged and check output; exit 1 = secrets found
```

Manual scan of the whole working tree for a pattern (optional):

```bash
git grep -nE 'github_pat_|ghp_|sk-[A-Za-z0-9]{16,}|AKIA[0-9A-Z]{16}|BEGIN [A-Z ]*PRIVATE KEY' -- . ':!node_modules'
```

## If a secret was committed

1. **Rotate first.** Assume the secret is compromised the moment it is pushed or
   shared. Revoke/reissue the credential at the provider *before* anything else.
   Do not delay rotation while cleaning history.
2. Then remove it from history, e.g.:
   - `git filter-repo --replace-text` or `git filter-branch` / BFG to scrub the value.
   - Force-push the rewritten history (coordinate with all collaborators).
   - Ensure the secret is also absent from forks/clones; rotation is the real fix —
     history rewriting only reduces exposure.
3. Update `~/.omnigate/secrets.env` with the new value (still `chmod 600`).
4. Report the incident to the team lead and log it.

## False positives

If the hook blocks a legitimate string (e.g., a placeholder like `sk-EXAMPLE` used in
tests), either use an obviously fake value that doesn't match the length requirements,
or commit with `git commit --no-verify` — only after confirming it is not a real secret.
