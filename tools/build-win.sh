#!/bin/sh
# Builds dist/Wisp-x64.exe and dist/Wisp-arm64.exe. Works from any OS; needs only rustup:
#   rustup target add x86_64-pc-windows-msvc aarch64-pc-windows-msvc
set -e
cd "$(dirname "$0")/.."
cargo build --release --locked --target x86_64-pc-windows-msvc --target aarch64-pc-windows-msvc
mkdir -p dist
cp target/x86_64-pc-windows-msvc/release/wisp.exe dist/Wisp-x64.exe
cp target/aarch64-pc-windows-msvc/release/wisp.exe dist/Wisp-arm64.exe
ls -l dist/Wisp-*.exe
