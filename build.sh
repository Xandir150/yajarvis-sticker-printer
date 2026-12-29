#!/bin/sh
# Builds dist/jarvis-plugin-arm64.zip and dist/jarvis-plugin-armv7.zip. Needs rustup with its two musl targets, and LLVM (clang, llvm-ar).
set -eu
cd "$(dirname "$0")"
mkdir -p dist target/logs
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld
export CC_aarch64_unknown_linux_musl=clang CC_armv7_unknown_linux_musleabihf=clang
export AR_aarch64_unknown_linux_musl=llvm-ar AR_armv7_unknown_linux_musleabihf=llvm-ar
pack() {
    cargo build --release --locked --target "$1" --target-dir "target/$2" > "target/logs/build-$2.log" 2>&1
    dir="target/pack-$2"
    mkdir -p "$dir"
    cp "target/$2/$1/release/sticker-printer" "$dir/"
    sed "s/\"arch\": \"[a-z0-9]*\"/\"arch\": \"$2\"/" plugin.json > "$dir/plugin.json"
    zip -qjFS "dist/jarvis-plugin-$2.zip" "$dir/sticker-printer" "$dir/plugin.json" LICENSE
}
pack aarch64-unknown-linux-musl arm64 & a=$!
pack armv7-unknown-linux-musleabihf armv7 & b=$!
wait $a; wait $b
# The speaker checks an archive installed from the repository against this file.
cd dist
if command -v sha256sum > /dev/null; then sha256sum jarvis-plugin-*.zip; else shasum -a 256 jarvis-plugin-*.zip; fi > SHA256SUMS
ls -l
