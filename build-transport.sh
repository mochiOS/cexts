#!/usr/bin/env bash
# Build a self-contained PIE. Only relative relocations are admitted by mnu.
set -euo pipefail
root=$1
output=$2
project=$(cd "$(dirname "$0")" && pwd)
toolchain=$(sed -n 's/^KERNEL_RUST_TOOLCHAIN=//p' "$root/.config" | tr -d '"' | tail -n1)
target=x86_64-unknown-none
bundle=$output/virtqueue.cext
mkdir -p "$bundle"
export RUSTFLAGS="-C relocation-model=pic -C link-arg=-pie -C link-arg=--no-dynamic-linker -C link-arg=--export-dynamic-symbol=mcx_entry_v1 -C link-arg=--entry=mcx_entry_v1 -C link-arg=-z -C link-arg=separate-code"
cargo "+$toolchain" build --manifest-path "$project/Cargo.toml" --release \
    --target "$target" --target-dir "$output/target" -Z build-std=core,compiler_builtins -p virtqueue
install -m 0644 "$project/modules/virtqueue/manifest.toml" "$bundle/manifest.toml"
python3 "$root/scripts/mmake/pack-cext-v1.py" package "$bundle/manifest.toml" \
    "$output/target/$target/release/virtqueue" "$bundle/entry.mcx"
