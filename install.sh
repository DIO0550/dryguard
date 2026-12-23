#!/bin/sh
# Rust ツールチェーンを使わずに配布版の dryguard を導入する。
set -eu

fail() {
    printf 'dryguard: %s\n' "$*" >&2
    exit 1
}

usage='Usage: sh install.sh [--version vX.Y.Z] [--bin-dir DIR] [--release-dir DIR]'
route=latest/download
bin_dir="$HOME/.local/bin"
mirror=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --help|-h) printf '%s\n' "$usage"; exit 0 ;;
    esac
    [ "$#" -ge 2 ] && [ -n "$2" ] || fail "$usage"
    case "$1" in
        --version)
            case "$2" in *[!v0-9.]*) fail "$usage" ;; esac
            printf '%s\n' "$2" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail "$usage"
            route="download/$2" ;;
        --bin-dir) bin_dir=$2 ;;
        --release-dir) mirror=$2 ;;
        *) fail "$usage" ;;
    esac
    shift 2
done

system=$(uname -s)
if [ "$system" = Linux ]; then
    # Linux 向けの配布物は glibc 用。判定できない場合も既存の CLI を保護する。
    libc=$(getconf GNU_LIBC_VERSION 2>/dev/null) ||
        fail 'Cannot verify glibc with getconf. Linux releases require glibc (musl is unsupported).'
    case "$libc" in
        'glibc '[0-9]*) ;;
        *) fail 'Unsupported libc. Linux releases require glibc. musl is not supported.' ;;
    esac
fi

case "$system/$(uname -m)" in
    Linux/x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux/aarch64|Linux/arm64) target=aarch64-unknown-linux-gnu ;;
    Darwin/x86_64) target=x86_64-apple-darwin ;;
    Darwin/arm64) target=aarch64-apple-darwin ;;
    *) fail 'Unsupported platform. Use Linux or macOS on x86_64 or ARM64.' ;;
esac
case "$bin_dir" in /*) ;; *) bin_dir="$PWD/$bin_dir" ;; esac
case "$mirror" in ''|/*) ;; *) mirror="$PWD/$mirror" ;; esac

mkdir -p "$bin_dir"
dest="$bin_dir/dryguard"
if [ -L "$dest" ] || { [ -e "$dest" ] && [ ! -f "$dest" ]; }; then
    fail "Refusing to replace $dest"
fi
stage=$(mktemp -d "$bin_dir/.dryguard.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
cd -P "$stage"

fetch_asset() {
    if [ -n "$mirror" ]; then
        cp "$mirror/$route/$1" "$1"
        return
    fi
    curl -q --fail --silent --show-error --location --proto '=https' \
        --connect-timeout 15 --max-time 180 --output "$1" \
        "https://github.com/DIO0550/dryguard/releases/$route/$1" ||
        fail "Cannot download $route/$1. Check the published release and network."
}

archive="dryguard-$target.tar.gz"
fetch_asset "$archive"
fetch_asset "$archive.sha256"
if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$archive" > actual.sha256
else
    shasum -a 256 "$archive" > actual.sha256
fi
cmp -s actual.sha256 "$archive.sha256" || fail "SHA-256 verification failed for $archive"

# 指定した通常ファイルだけを固定の出力先に取り出し、ほかのパスは展開しない。
members=$(tar -tzf "$archive" dryguard) || fail 'Cannot read dryguard archive'
[ "$members" = dryguard ] || fail 'Expected a single dryguard executable'
listing=$(tar -tvzf "$archive" dryguard) || fail 'Cannot inspect dryguard'
case "$listing" in -*) ;; *) fail 'Expected a regular dryguard executable' ;; esac
tar -xOzf "$archive" dryguard > dryguard
[ -s dryguard ] || fail 'Empty dryguard executable'
chmod 755 dryguard
mv -f dryguard "$dest"
printf 'Installed %s\nAdd %s to PATH to run dryguard.\n' "$dest" "$bin_dir"
