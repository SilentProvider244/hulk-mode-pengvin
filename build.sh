#!/bin/sh
# Builds the mod into dist/hulk-mode.
set -e
cd "$(dirname "$0")"
RUSTFLAGS="--remap-path-prefix=$PWD=hulk-mode --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo --remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=rustup" cargo build --release --locked
rm -rf dist && mkdir -p dist/hulk-mode/licenses
cp mod.toml icon.svg README.md LICENSE dist/hulk-mode/
cp licenses/*.txt sounds/SOURCES.txt dist/hulk-mode/licenses/
strip --strip-debug -o dist/hulk-mode/libhulk_mode.so "${CARGO_TARGET_DIR:-target}/release/libhulk_mode.so"
echo "done: dist/hulk-mode"
