# git-workflow — .gitignore patterns and the command reference

## .gitignore Patterns

```gitignore
# Dependencies
node_modules/
venv/
__pycache__/

# Build outputs
dist/
build/
*.pyc
*.o
*.exe

# IDE
.vscode/
.idea/
*.swp

# Secrets
.env
*.key
*.pem
secrets.yml

# OS
.DS_Store
Thumbs.db

# Logs
*.log
logs/
```

## Quick Command Reference

```bash
# Status and diff
git status
git diff
git diff --staged

# Commit
git add .
git commit -m "message"
git push

# Branch
git branch
git checkout -b branch-name
git merge branch-name

# Update
git pull
git fetch

# Undo
git reset HEAD~1
git checkout -- file
git revert commit-hash

# History
git log
git log --oneline
git show commit-hash
```

<!-- #13060: moved verbatim from the version-control agent body, which a
     resident budget governs; the body keeps a pointer here. -->

## Pre-PR Scripts

Check `command -v tm` first; if `tm` is absent, run these scripts directly before `gh pr create`.

| Step | Script | Nonzero exit means |
|---|---|---|
| Before `gh pr create` | `bash scripts/check_changelog_fragment.sh` | Review-gate failure if crate `src/**` changed with no fragment, same tier as a failing test; `tm pr open` runs this itself, so this covers only the hand-assembled fallback |
| Before `gh pr create` (a version was bumped) | `bash scripts/check-pr-version-bump.sh` | The version bump does not match what the PR's changes require — fix before opening |
