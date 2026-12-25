#!/usr/bin/env bash
# Builds the Debian/Ubuntu package: the application, the worker sources, the schemas and a
# pinned uv. The result is target/installer/blah-blah-bot_<version>_amd64.deb.
#
# Needs the packages in docs/LINUX.md, Rust and Node.js 22. Everything is written under target/.
# The Windows counterpart is scripts/build-installer.ps1.
set -euo pipefail

UV_VERSION="0.11.15"
UV_ARCHIVE="uv-x86_64-unknown-linux-gnu"
UV_SHA256="b03e572f010bea94a4a52d42671ba72981e12894f71576181a1d26ff68546da7"
UV_URL="https://github.com/astral-sh/uv/releases/download/$UV_VERSION/$UV_ARCHIVE.tar.gz"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="${CARGO_TARGET_DIR:-$repo/target}"
# tauri.bundle.conf.json names this folder, so it does not follow CARGO_TARGET_DIR.
stage="$repo/target/installer-stage"
downloads="$repo/target/installer-download"
out="$repo/target/installer"

stage_resources() {
    rm -rf "$stage"
    mkdir -p "$stage/worker" "$stage/schemas" "$stage/bin"
    cp "$repo"/worker/{pyproject.toml,uv.lock,.python-version} "$stage/worker/"
    # The sources without tests and caches.
    tar -C "$repo/worker" --exclude=__pycache__ --exclude='*.py[co]' -cf - src |
        tar -C "$stage/worker" -xf -
    cp "$repo"/schemas/*.json "$stage/schemas/"
    cp "$repo/NOTICE" "$stage/NOTICE.txt"
    cp "$repo/LICENSE" "$stage/LICENSE.txt"
}

stage_uv() {
    mkdir -p "$downloads"
    local archive="$downloads/$UV_ARCHIVE.tar.gz"
    if ! echo "$UV_SHA256  $archive" | sha256sum --check --status 2>/dev/null; then
        curl --fail --silent --show-error --location --output "$archive" "$UV_URL"
        echo "$UV_SHA256  $archive" | sha256sum --check --quiet
    fi
    tar -xzf "$archive" -C "$stage/bin" --strip-components=1 "$UV_ARCHIVE/uv"
}

build_ui() {
    cd "$repo/ui"
    npm ci
    npm run build
}

build_package() {
    cd "$repo/crates/app"
    # No paths of this computer in the program.
    export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$repo=/src \
--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo \
--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup"
    BBB_INSTALLER_BUILD=1 "$repo/ui/node_modules/.bin/tauri" build --ci --bundles deb \
        --config tauri.bundle.conf.json
}

stage_resources
stage_uv
build_ui
build_package

mkdir -p "$out"
version="$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$repo/crates/app/tauri.conf.json")"
package="$out/blah-blah-bot_${version}_amd64.deb"
cp "$target"/release/bundle/deb/*_"${version}"_amd64.deb "$package"
echo "built $package"
