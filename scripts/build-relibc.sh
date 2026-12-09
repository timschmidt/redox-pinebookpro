#!/usr/bin/env bash
# Build the pinned, patched AArch64 runtime with the host LLVM tools.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
source_dir="$root/.build/relibc"
revision=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["relibc"]["revision"])' "$root/upstream-revisions.json")
if [[ $(git -C "$source_dir" rev-parse HEAD) != "$revision" ]]; then
    echo "Expected relibc source at $revision in $source_dir" >&2
    exit 1
fi
if [[ ! -f "$root/.build/relibc-offline.toml" ]]; then
    echo 'Run scripts/vendor-deps.py --include-relibc first' >&2
    exit 1
fi
if [[ -x "$root/.build/toolchain/bin/cargo" ]]; then
    cargo_cmd="$root/.build/toolchain/bin/cargo"
    export RUSTC="$root/.build/toolchain/bin/rustc"
else
    cargo_cmd='rustup run nightly-2026-05-24 cargo'
fi
export CCACHE_DISABLE=1
export CARGO_TARGET_DIR="$root/.build/relibc-target"
export RUSTFLAGS='-C relocation-model=pic -C force-frame-pointers=yes'
"$root/scripts/export-relibc-patch.sh"
make -C "$source_dir" -j2 libs TARGET=aarch64-unknown-redox \
    USE_RUST_LIBM=1 CARGO="$cargo_cmd" \
    CARGOFLAGS="--target=aarch64-unknown-redox -Z build-std=core,alloc,compiler_builtins --locked --offline --config $root/.build/relibc-offline.toml" \
    CC='clang --target=aarch64-unknown-linux-gnu -fuse-ld=lld' \
    AR=llvm-ar NM=llvm-nm OBJCOPY=llvm-objcopy LINKFLAGS='-Wl,--no-undefined' CFLAGS='-fPIC'
output="$root/.build/relibc-build"
mkdir -p "$output"
cp "$CARGO_TARGET_DIR/aarch64-unknown-redox/release/libc.so" "$output/libc.so.all"
llvm-objcopy --strip-debug "$output/libc.so.all" "$output/libc.so"
python3 - "$root" <<'PY'
import hashlib
import json
from pathlib import Path
import subprocess
import sys

root = Path(sys.argv[1])
source = root / '.build/relibc'
output = root / '.build/relibc-build'
def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()
metadata = {
    'source': json.loads((root / 'upstream-revisions.json').read_text())['relibc'],
    'source_patch_sha256': sha(root / 'redox/recipes/core/relibc/aarch64-signal-registers.patch'),
    'cargo_lock_sha256': sha(source / 'Cargo.lock'),
    'dlmalloc_revision': subprocess.check_output(['git', '-C', str(source / 'dlmalloc-rs'), 'rev-parse', 'HEAD'], text=True).strip(),
    'target': 'aarch64-unknown-redox',
    'math_backend': 'upstream math_libm feature',
    'linker': 'host LLVM lld via AArch64 Linux clang driver with -nostdlib; no host libc or GCC runtime',
    'libc_sha256': sha(output / 'libc.so'),
    'physical_pinebookpro_verified': False,
}
(output / 'provenance.json').write_text(json.dumps(metadata, indent=2) + '\n')
PY
