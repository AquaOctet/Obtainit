#!/usr/bin/env bash
# Cut a release in two steps, with a reviewed pull request in between.
#   scripts/release.sh prepare [patch|minor|major|1.2.3]   bump on a branch
#   scripts/release.sh tag                                 tag merged main
# The tag makes GitHub Actions build and draft the release. Installed copies
# see it once you publish the draft.
set -euo pipefail
cd "$(dirname "$0")/.."
git diff --quiet HEAD || { echo "Commit or stash your changes first." >&2; exit 1; }
case "${1:-}" in
  prepare)
    git fetch origin main
    git switch --detach origin/main
    v=$(node scripts/bump-version.mjs "${2:-patch}")
    cargo update --workspace --quiet
    git switch -c "release/v$v"
    git commit -am "Release v$v"
    echo "Push release/v$v and open a pull request. After merging: scripts/release.sh tag"
    ;;
  tag)
    git fetch origin main
    v=$(git show origin/main:src-tauri/tauri.conf.json | node -p 'JSON.parse(require("fs").readFileSync(0)).version')
    git tag -s "v$v" -m "Obtainit v$v" origin/main
    git push origin "v$v"
    echo "Pushed v$v. Build: https://github.com/AquaOctet/Obtainit/actions"
    ;;
  *)
    sed -n '2,6p' "$0" >&2
    exit 2
    ;;
esac
