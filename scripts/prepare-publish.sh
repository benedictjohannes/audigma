#!/usr/bin/env bash
# Package or publish the workspace to crates.io, with the generated inputs the tarballs need.
#
#   scripts/prepare-publish.sh package [cargo args]   # build every .crate, verify it compiles
#   scripts/prepare-publish.sh publish [cargo args]   # verify every .crate, then upload crate by crate (needs a token)
#
# What it does, in order:
#   1. Refuses to run on a dirty tree, so the uploaded sources are exactly a commit.
#   2. Builds the web configurator (`crates/audigma-configurator/web`) so the real page is embedded.
#      `AUDIGMA_REQUIRE_UI=1` makes `build.rs` fail rather than fall back to the stub page.
#   3. Generates `crates/audigma/README.md` from the root `README.md`, turning relative links into
#      absolute GitHub links (crates.io does not resolve them reliably for a nested crate).
#   4. Drops every `# release:remove` line AND the line below it from the `.gitignore` files, so
#      cargo packages the generated files above. The originals are restored on exit.
#   5. `package`: `cargo package --workspace` (excluding `audigma-measurements`: `publish = false`
#      but `package` still checks it) with `--allow-dirty` (the generated files are untracked, which
#      cargo counts as dirty; step 1 already proved nothing else is).
#      `publish`: first the same `cargo package --workspace` as `package`, so every crate is
#      verified before the first upload (a crate failing verification mid-way would otherwise
#      leave a half-published release; published versions are permanent); `--no-verify` skips
#      it, for a tree already verified by `package` (CI). Then the crates one at a time in
#      dependency order with `--no-verify`, skipping those already on crates.io and waiting out
#      crates.io rate limits (HTTP 429) up to `AUDIGMA_PUBLISH_BUDGET_SECS` (default 1500). If
#      the budget runs out it exits 75; run it again later and it resumes. `cargo publish` itself
#      waits for each crate to appear in the index before the next one starts. Extra cargo args
#      go to `cargo publish` only.
#
# Generated files are listed in `.gitignore` files under a `# release:remove` marker.
set -euo pipefail

mode="${1:-}"
case "$mode" in
package | publish) shift ;;
*)
    echo "usage: $0 package|publish [cargo args]" >&2
    exit 2
    ;;
esac

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

branch="${AUDIGMA_RELEASE_BRANCH:-master}"
repo="$(sed -n 's/^repository = "\(.*\)"$/\1/p' Cargo.toml | head -n1)"
[ -n "$repo" ] || { echo "no workspace repository URL in Cargo.toml" >&2; exit 1; }

if [ -n "$(git status --porcelain)" ]; then
    echo "working tree is not clean; commit or stash first" >&2
    git status --short >&2
    exit 1
fi

backup="$(mktemp -d)"
generated_readme=crates/audigma/README.md
restore() {
    # Restore every .gitignore we rewrote, then remove the generated README.
    if [ -f "$backup/list" ]; then
        while IFS= read -r f; do
            cp "$backup/$(printf '%s' "$f" | tr '/' '_')" "$f"
        done <"$backup/list"
    fi
    rm -f "$generated_readme"
    rm -rf "$backup"
}
trap restore EXIT

echo "==> building the web configurator"
(
    cd crates/audigma-configurator/web
    bun install --frozen-lockfile
    bun run build
)
[ -s crates/audigma-configurator/web/dist/index.html ] || {
    echo "web build produced no dist/index.html" >&2
    exit 1
}

echo "==> generating $generated_readme"
# `](path)` -> `](<repo>/blob/<branch>/path)`; leaves `#anchor`, `scheme:` and `/abs` targets alone.
sed -E "s#\]\(([^#):/][^):]*)\)#](${repo}/blob/${branch}/\1)#g" README.md >"$generated_readme"

echo "==> removing release:remove entries from .gitignore files"
: >"$backup/list"
while IFS= read -r f; do
    grep -q '^# release:remove$' "$f" || continue
    echo "$f" >>"$backup/list"
    cp "$f" "$backup/$(printf '%s' "$f" | tr '/' '_')"
    awk '/^# release:remove$/ { skip = 1; next } skip { skip = 0; next } { print }' "$backup/$(printf '%s' "$f" | tr '/' '_')" >"$f"
done < <(find . -name .gitignore -not -path '*/node_modules/*' -not -path './target/*' -not -path './scratchpad/*' -not -path './references/*')

publishable() {
    # Publishable workspace crates, dependencies first.
    cargo metadata --no-deps --format-version 1 | jq -r '
        [.packages[] | select(.publish != []) | .name] as $names
        | .packages[] | select(.name as $n | $names | index($n))
        | .name as $p | (.dependencies[] | select(.name as $d | $names | index($d)) | select(.name != $p) | "\(.name) \($p)"),
          "\($p) \($p)"' | tsort
}

on_registry() {
    # 200 once crates.io serves this exact version; the API requires a User-Agent.
    [ "$(curl -s -o /dev/null -w '%{http_code}' -A "audigma-release ($repo)" "https://crates.io/api/v1/crates/$1/$2")" = 200 ]
}

publish_args=("$@")
if [ "$mode" = package ] || ! [[ " $* " == *" --no-verify "* ]]; then
    echo "==> cargo package"
    package_args=()
    [ "$mode" = package ] && package_args=("$@")
    AUDIGMA_REQUIRE_UI=1 cargo package --workspace --exclude audigma-measurements --allow-dirty "${package_args[@]}"
    [ "$mode" = package ] && exit 0
    publish_args+=(--no-verify) # just verified above
fi

# Publish one crate at a time. `cargo publish --workspace` is not resumable (it fails on the first
# crate that already exists), and crates.io rate-limits new crates (HTTP 429 with a retry time).
# So: skip crates already on the registry, wait out a 429 within a total budget, and otherwise stop
# with exit code 75; running the script again carries on where it stopped.
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n1)"
budget="${AUDIGMA_PUBLISH_BUDGET_SECS:-1500}" # stay under the 30 minute limit of the agent harness
deadline=$((SECONDS + budget))
for crate in $(publishable); do
    if on_registry "$crate" "$version"; then
        echo "==> $crate $version already on crates.io, skipping"
        continue
    fi
    while :; do
        echo "==> cargo publish -p $crate"
        log="$backup/publish.log"
        if cargo publish -p "$crate" --allow-dirty "${publish_args[@]}" 2>&1 | tee "$log"; then
            break
        fi
        on_registry "$crate" "$version" && break # uploaded, but the follow-up wait failed
        if grep -q '429' "$log"; then
            # "...Please try again after Tue, 08 Dec 2026 19:05:30 GMT and see https://..."
            retry_at="$(sed -n 's/.*try again after \([A-Za-z]*, [0-9]* [A-Za-z]* [0-9]* [0-9:]* GMT\).*/\1/p' "$log" | head -n1)"
            retry_epoch="$(date -d "$retry_at" +%s 2>/dev/null || true)"
            if [ -n "$retry_epoch" ]; then
                wait_secs=$((retry_epoch - $(date +%s) + 5))
            else
                wait_secs=605 # no parsable time: the new-crate limit refills one crate per 10 minutes
            fi
            [ "$wait_secs" -ge 0 ] || wait_secs=0
            if [ $((SECONDS + wait_secs)) -le "$deadline" ]; then
                echo "==> rate limited; waiting ${wait_secs}s"
                sleep "$wait_secs"
                continue
            fi
            echo "==> rate limited until ${retry_at:-later}; run this script again then" >&2
            exit 75
        fi
        echo "==> publishing $crate failed" >&2
        exit 1
    done
done
echo "==> all crates are on crates.io"
