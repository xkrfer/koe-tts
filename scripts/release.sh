#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
case "${1:-$(uname -m)}" in
    amd64|x86_64) arch=amd64; target=x86_64-unknown-linux-gnu ;;
    arm64|aarch64) arch=arm64; target=aarch64-unknown-linux-gnu ;;
    *) echo 'usage: scripts/release.sh [amd64|arm64]' >&2; exit 1 ;;
esac
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --release --target "$target"
mkdir -p dist
stage=$(mktemp -d "$PWD/dist/build.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
name=koe-tts-linux-$arch
dir=$stage/$name
mkdir "$dir"
cp "target/$target/release/koe-tts" "$dir/"
cp -R deploy scripts .env.example README.md TESTING.md Cargo.toml Cargo.lock src "$dir/"
python3 scripts/runtime.py "linux-$arch" "$dir/runtime"
python3 scripts/notices.py "$target" > "$dir/THIRD_PARTY.txt"
export COPYFILE_DISABLE=1
tar -czf "dist/$name.tar.gz" -C "$stage" "$name"
cd dist
if command -v sha256sum >/dev/null; then
    sha256sum koe-tts-linux-*.tar.gz > SHA256SUMS
else
    shasum -a 256 koe-tts-linux-*.tar.gz > SHA256SUMS
fi
