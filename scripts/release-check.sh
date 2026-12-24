#!/usr/bin/env bash
# Stops unless the checkout can be released as this tag: the version in Cargo.toml, a current
# Cargo.lock, an entry in RELEASE_NOTES.md and a commit on origin/main. Usage: scripts/release-check.sh v<version>
set -euo pipefail
cd "$(dirname "$0")/.."
fail() { echo "$1" >&2; exit 1; }

tag=${1:-}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "not a release tag: '$tag' (v<major>.<minor>.<patch>)"
version=${tag#v}
built=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
[ "$built" = "$version" ] || fail "tag $tag, but Cargo.toml has version $built"
python3 -I scripts/release-notes.py "$version" >/dev/null
cargo metadata --locked --format-version 1 >/dev/null
git merge-base --is-ancestor HEAD origin/main || fail "the commit of $tag is not on origin/main"
echo "$tag can be released: $(git rev-parse --short HEAD)"
