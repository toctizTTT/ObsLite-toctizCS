#!/bin/sh
# Builds the website into OUT_DIR: one page per language, with the latest release's version, file
# sizes and SHA-256 hashes filled in so the download buttons always point at the current files,
# and the repository's star count.
# Needs `gh` and `perl` (with JSON::PP, part of Perl since 5.14).
set -eu
out=${1:?usage: site/build.sh OUT_DIR}
src=$(dirname "$0")
repo=25Dark25/ObsLite

release=$(gh release view -R "$repo" --json tagName,publishedAt,assets \
  -q '[.tagName, .publishedAt[:10]] + [.assets[] | .name + " " + (.size|tostring) + " " + (.digest // "" | ltrimstr("sha256:"))] | .[]')
VERSION=$(echo "$release" | sed -n 1p | sed 's/^v//')
DATE=$(echo "$release" | sed -n 2p)

# Prints "size-in-MB sha256" of the release file ending in $1, or fails.
asset() {
  line=$(echo "$release" | grep "^obs-lite-$VERSION-$1 ") || { echo "missing release file: $1" >&2; exit 1; }
  echo "$line" | awk '{ if ($3 == "") exit 1; printf "%.1f %s\n", $2 / 1048576, $3 }' \
    || { echo "no SHA-256 for $1" >&2; exit 1; }
}
msi=$(asset windows-x64.msi); MSI_MB=${msi% *} MSI_SHA=${msi#* }
zip=$(asset portable-windows-x64.zip); ZIP_MB=${zip% *} ZIP_SHA=${zip#* }
flatpak=$(asset linux-x86_64.flatpak); FLATPAK_MB=${flatpak% *} FLATPAK_SHA=${flatpak#* }
# Stars shown next to the GitHub button: the exact number below 1000, then 1.2k like GitHub.
# On its own line, so that a failed request stops the build instead of leaving the count empty.
stars=$(gh api "repos/$repo" --jq .stargazers_count)
STARS=$(echo "$stars" | awk '{ if ($1 < 1000) print $1; else { s = sprintf("%.1f", $1 / 1000); sub(/\.0$/, "", s); print s "k" } }')
# When the pages last changed, for the sitemap: the last commit to site/ or the release, whichever
# is newer. Not today's date: the site is also rebuilt every few hours for the star count alone.
commit=$(gh api "repos/$repo/commits?path=site&per_page=1" --jq '.[0].commit.committer.date[:10]')
CHANGED=$(printf '%s\n' "$commit" "$DATE" | sort | tail -n 1)
export VERSION DATE CHANGED MSI_MB MSI_SHA ZIP_MB ZIP_SHA FLATPAK_MB FLATPAK_SHA STARS

mkdir -p "$out"
cp "$src/favicon.svg" "$src/favicon.png" "$src/apple-touch-icon.png" "$src/og.png" "$src/robots.txt" "$out/"
perl "$src/build.pl" "$out"
echo "Built $out for $VERSION ($DATE)"
