#!/usr/bin/env bash
# Puts the recipe for NixOS with the version and checksum of the .deb file in `dist` into the
# branch `nix`. The Release workflow runs it: publish.sh REPOSITORY_URL
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\([0-9.]*\)"$/\1/p' "$root/Cargo.toml")
hash=$(openssl dgst -sha256 -binary "$root/dist/Dustterm-$version-x64.deb" | base64)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ -n "$(git ls-remote --heads "$1" nix)" ]; then
  git clone -q --branch nix --single-branch "$1" "$work/nix"
else
  git init -q -b nix "$work/nix"
fi
cp "$here/default.nix" "$here/flake.nix" "$work/nix/"
printf '{\n  "version": "%s",\n  "hash": "sha256-%s"\n}\n' "$version" "$hash" > "$work/nix/release.json"

cd "$work/nix"
git add -A
if git diff --cached --quiet; then
  echo "The branch nix is up to date"
  exit 0
fi
git -c user.name="github-actions[bot]" \
  -c user.email="41898282+github-actions[bot]@users.noreply.github.com" \
  commit -q -m "Dustterm $version"
git push -q "$1" nix
