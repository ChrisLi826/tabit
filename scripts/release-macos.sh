#!/bin/bash
# The Mac's part of a release, on the Mac that has the signing key:
#   scripts/release-macos.sh v3.1.3           all of it
#   scripts/release-macos.sh v3.1.3 --draft   add the files, do not show it yet
#   scripts/release-macos.sh v3.1.3 --show    only check the files and show it
# After the Release workflow has made the draft with the Linux files. Builds
# the tag in a clean folder, packs it, adds the files to the draft, checks
# that all are there, and shows the release. macOS asks for the Mac's password
# once, to sign: choose "Allow".
[ "$(uname)" = Darwin ] || { echo "run this one on the Mac with the key" >&2; exit 1; }
set -eu
tag=$1
how=${2:-}
cd "$(dirname "$0")/.."
repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
gh release view "$tag" --json tagName > /dev/null
if [ "$how" != --show ]; then
    git fetch --quiet origin tag "$tag"
    work=$(mktemp -d /tmp/tabit-release.XXXX)
    trap 'git worktree remove --force "$work/src" 2> /dev/null || true; rm -rf "$work"' EXIT
    git worktree add --quiet --detach "$work/src" "$tag"
    # the pack must not name the folders of who made it
    export RUSTFLAGS="--remap-path-prefix=$work/src=/tabit --remap-path-prefix=$HOME/.cargo=/cargo"
    export MACOSX_DEPLOYMENT_TARGET=15.0
    cargo build --release --locked --manifest-path "$work/src/rust/Cargo.toml" --workspace
    bash "$work/src/scripts/package-macos.sh"
    "$work/src/dist/tabit-macos-arm64/tabit.app/Contents/MacOS/tabit" --version | grep -qF "$tag " || { echo "this is not $tag" >&2; exit 1; }

    p=$work/src/dist/tabit-macos-arm64
    gh release upload "$tag" "$p.dmg" "$p.tar.gz" "$p.tar.gz.sha256" --clobber --repo "$repo"
fi
have=$(gh release view "$tag" --json assets --jq '.assets[].name')
for f in tabit-linux-x86_64.tar.gz SHA256SUMS tabit-macos-arm64.dmg tabit-macos-arm64.tar.gz tabit-macos-arm64.tar.gz.sha256; do
    grep -qxF "$f" <<< "$have" || { echo "$f is not in the release: it stays a draft" >&2; exit 1; }
done
[ "$how" != --draft ] || { echo "$tag has all its files and is still a draft"; exit 0; }
# packed again for a release that is out already: an old one must not become
# the newest
if [ "$(gh release view "$tag" --json isDraft --jq .isDraft)" = true ]; then
    if [ "$(gh release view "$tag" --json isPrerelease --jq .isPrerelease)" = true ]; then
        gh release edit "$tag" --draft=false
    else
        gh release edit "$tag" --draft=false --latest
    fi
fi
echo "$tag is out, with the Mac's files"
