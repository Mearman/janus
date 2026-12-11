#!/usr/bin/env bash
# Stop hook: if code, scripts or packaging changed since README.md was last
# touched and README.md has no pending edit, send Claude back to update it.
in=$(cat)
# Already continued once because of this hook: don't loop.
[ "$(printf '%s' "$in" | jq -r '.stop_hook_active // false')" = "true" ] && exit 0
cd "${CLAUDE_PROJECT_DIR:-.}" || exit 0
git rev-parse --git-dir >/dev/null 2>&1 || exit 0
[ -f README.md ] || exit 0

watched=(crates scripts packaging Cargo.toml)

# README.md edited but not yet committed counts as up to date.
git status --porcelain -- README.md | grep -q . && exit 0

last=$(git log -1 --format=%H -- README.md)
if [ -n "$last" ]; then
  committed=$(git diff --name-only "$last"..HEAD -- "${watched[@]}")
else
  committed=$(git ls-files -- "${watched[@]}")
fi
pending=$(git status --porcelain -- "${watched[@]}" | cut -c4-)
changed=$(printf '%s\n%s\n' "$committed" "$pending" | sed '/^$/d' | sort -u)
[ -z "$changed" ] && exit 0

files=$(printf '%s' "$changed" | head -20 | tr '\n' ' ')
jq -n --arg f "$files" '{decision:"block",
  reason:("README.md is out of date: these files changed since it was last updated: " + $f + ". " +
  "Review them and update README.md (architectures, options, tests, requirements) if anything user-visible changed, or confirm nothing needs changing. Commit the README change with the other work.")}'
