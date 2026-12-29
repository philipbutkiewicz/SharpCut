#!/usr/bin/env bash
# Publishes the GitHub release of a tag with the packages in a folder, SHA256SUMS.txt and the entry
# of RELEASE_NOTES.md. Changes nothing if the release exists. Needs gh (logged in) and the tag on
# origin. Usage: scripts/release-publish.sh v<version> <folder>
set -euo pipefail
tag=$1
version=${tag#v}
packages=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."
fail() { echo "$1" >&2; exit 1; }

if found=$(gh release view "$tag" --json isDraft --jq .isDraft 2>&1); then
	[ "$found" = false ] || fail "a draft release for $tag exists: delete it on GitHub and run again"
	echo "the release $tag exists: nothing changed"
	exit 0
fi
[[ $found == *"release not found"* ]] || fail "$found"

# SOURCE.txt in the packages names this commit: the tag must not have moved since.
tagged=$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}" | tail -n 1 | cut -f 1)
[ "$tagged" = "$(git rev-parse HEAD)" ] || fail "$tag on origin is not the commit that was built"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
names=()
for file in \
	"SharpCut-$version-macos-arm64.dmg" \
	"SharpCut-$version-windows-x64.zip" \
	"SharpCut-$version-windows-x64-setup.exe" \
	"SharpCut-$version-windows-arm64.zip" \
	"SharpCut-$version-windows-arm64-setup.exe" \
	"SharpCut-$version-linux-x86_64.AppImage" \
	"SharpCut-$version-linux-arm64.AppImage" \
	"sharpcut_$version~ubuntu24.04_amd64.deb" \
	"sharpcut_$version~ubuntu24.04_arm64.deb" \
	"sharpcut_$version~ubuntu26.04_amd64.deb" \
	"sharpcut_$version~ubuntu26.04_arm64.deb"; do
	[ -s "$packages/$file" ] || fail "missing package: $file"
	# GitHub renames `~` in an asset name to `.`: the checksums must name what gets downloaded.
	name=${file//"~"/.}
	cp "$packages/$file" "$stage/$name"
	names+=("$name")
done
(cd "$stage" && sha256sum "${names[@]}" >SHA256SUMS.txt)
notes=$stage/notes.md
python3 -I scripts/release-notes.py "$version" >"$notes"

assets=()
for name in "${names[@]}" SHA256SUMS.txt; do assets+=("$stage/$name"); done
# gh keeps it a draft until every file is up, and deletes the draft if one fails.
gh release create "$tag" "${assets[@]}" --verify-tag --title "SharpCut $version" --notes-file "$notes"
