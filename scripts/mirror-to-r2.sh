#!/bin/sh
# Mirror a release's three packages to the R2 bucket behind dl.ducklocal.app,
# which ducklocal.app links to: GitHub's download host is slow or unreachable
# for many visitors in mainland China.
#
#   scripts/mirror-to-r2.sh v0.1.2 [package ...]
#
# With packages given (the release workflow passes the files it just
# published), those are uploaded; without, the three are fetched from the
# GitHub release of that tag first, which backfills an older release.
#
# Each package goes to <tag>/<name>, and — unless the tag is a prerelease
# (it holds a "-") — to latest/<name> as well. Versioned copies never change;
# latest/ is revalidated every few minutes so a new release shows up soon.
#
# A release also writes latest/latest.json, what the app's update check reads:
# the tag, and each package's SHA-256 and size. It goes up last, so it never
# names a package that is not there yet; the app downloads <tag>/<name>.
#
# Needs CLOUDFLARE_API_TOKEN (R2 Storage:Edit) and CLOUDFLARE_ACCOUNT_ID, or a
# `wrangler login`. R2_BUCKET overrides the bucket name.
set -eu

tag=${1:?usage: mirror-to-r2.sh <tag> [package ...]}
shift
# Validate tag format before interpolating it into URLs, object keys, or JSON.
if ! printf '%s' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
  echo "invalid release tag: $tag" >&2
  exit 1
fi
bucket=${R2_BUCKET:-ducklocalapp}
wrangler_version=${WRANGLER_VERSION:-4.169.0}
names="ducklocal-macos-arm64.dmg ducklocal-linux-x86_64.tar.gz ducklocal-windows-x86_64.zip"

manifest=$(mktemp)
trap 'rm -f "$manifest"; [ -n "${dir:-}" ] && rm -rf "$dir"' EXIT
if [ $# -eq 0 ]; then
  dir=$(mktemp -d)
  for name in $names; do
    echo "fetching $name from the GitHub release $tag"
    curl -fsSL -o "$dir/$name" \
      "https://github.com/JetSquirrel/DuckLocal/releases/download/$tag/$name"
  done
  set -- "$dir"/*
fi

put() {
  if command -v wrangler >/dev/null 2>&1; then
    wrangler r2 object put "$bucket/$1" --remote \
      --file "$2" --content-type "$3" --cache-control "$4"
  elif [ -z "${CI:-}" ]; then
    npx --yes "wrangler@${wrangler_version}" r2 object put "$bucket/$1" --remote \
      --file "$2" --content-type "$3" --cache-control "$4"
  else
    echo "mirror-to-r2.sh: wrangler must be pre-installed in CI without R2 credentials in env" >&2
    exit 1
  fi
}

sha256() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

entries=""
for file in "$@"; do
  name=$(basename "$file")
  case "$name" in
    *.dmg)    type=application/x-apple-diskimage ;;
    *.tar.gz) type=application/gzip ;;
    *.zip)    type=application/zip ;;
    *) echo "not a package: $file" >&2; exit 1 ;;
  esac
  put "$tag/$name" "$file" "$type" "public, max-age=31536000, immutable"
  case "$tag" in
    *-*) ;;
    *) put "latest/$name" "$file" "$type" "public, max-age=300" ;;
  esac
  size=$(wc -c < "$file" | tr -d ' ')
  entries="$entries${entries:+,}
    \"$name\": {\"sha256\": \"$(sha256 "$file")\", \"size\": $size}"
done

case "$tag" in
  *-*) ;;
  *)
    printf '{\n  "version": "%s",\n  "packages": {%s\n  }\n}\n' "$tag" "$entries" > "$manifest"
    cat "$manifest"
    put latest/latest.json "$manifest" application/json "public, max-age=300"
    ;;
esac
