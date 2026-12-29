# Redox build inputs

## Autotools target names

The isolated builder sets `COOKBOOK_CONFIG_SUB` to the unmodified
[config.sub](gnu-config/config.sub) from
[Redox GNU config at ff53d915](https://gitlab.redox-os.org/redox-os/gnu-config/-/blob/ff53d915cadc22c1029c93e434c652e19b46355e/config.sub).
It recognizes `aarch64-redox` as `aarch64-unknown-redox`. See the
[GPLv3 license](gnu-config/COPYING) and the exception in the file.
Cookbook checks the same SHA-256 for a local copy and a direct download.
Run `python3 tests/test_recipe_inputs.py` to exercise the local path.

## Host build tools

The full profile needs Autoconf 2.69 and four X.Org macro sets.
`scripts/build-host-tools.sh` installs them under the build directory's
`.build/`. The [archive helper](../scripts/host-archive.sh) checks
SHA-256 before publishing a download and again on reuse. It tries
alternate HTTPS mirrors on a failed or corrupt transfer. To reuse
the archives in another build, copy just the five `.tar.xz` files into
its `.build/` after setup. A damaged cache entry stops the build. Move
the named file aside before resuming to fetch a new copy.

## Go bootstrap

The full image builds a host compiler for lazygit and an AArch64 Redox
compiler for the laptop. The [recipe](../sources/redox/recipes/wip/dev/lang/go/recipe.toml)
checks the Linux bootstrap archive against the
[Go 1.27.3 release hashes](https://go.dev/dl/#go1.27.3).
Both builds use one archive in the recipe's `target/` directory and
unpack separate copies inside their build directories. If a download
is interrupted or corrupted, check the file reported by `sha256sum`.
A development build can set `GOROOT_BOOTSTRAP` to an existing host
Go tree. The isolated builder clears this override.

## Binary lock

The [SHA-256 lock](redox/sha256.json) covers the files used to build on
x86-64 Linux for AArch64 Redox. The [repository index](redox/repo.toml)
and [public key](redox/id_ed25519.pub.toml) are the public copies from
static.redox-os.org for the locked package set. The build never needs a
copy of someone else's signing key. Each new builder creates its own
key pair under `redox/build`.

| Profile | Binary packages including split packages |
| --- | ---: |
| minimal | 14 |
| desktop | 26 |
| full | 68 |
| Union | 77 |

## Restore

After [setup](../README.md#building-an-image), run these commands from
the repository root. Default preparation downloads about 634 MiB from
Redox. It checks every file and copies the pinned compiler archives
into the new checkout. Cookbook checks signed package headers against
the repository index when it imports the packages.

```sh
python3 scripts/image_inputs.py prepare
python3 scripts/image_inputs.py verify
export COOKBOOK_BINARY_REPO="$PWD/.build/image-inputs/pkg"
```

Keep the export in effect for every Make or Cookbook invocation. Without
it, Cookbook uses its ordinary remote repository. The pinned index matters
even for source packages. It determines when Cookbook falls back to a
source build because a binary is unavailable.

To download just one profile, build the host tool first. Additional
`--profile` options extend the selection. Providing all three also
checks that there are no unused entries in the lock.

```sh
(cd redox && make build/fstools.tag CONFIG_NAME=minimal)
python3 scripts/image_inputs.py prepare --profile minimal
export COOKBOOK_BINARY_REPO="$PWD/.build/image-inputs/pkg"
```

Retain a copy of `.build/image-inputs/` with the source revision used
to create the images. The cache layout mirrors the public server.
`prepare --offline` restores from a saved cache. Use `--cache PATH`
to point at another copy and export the absolute path to its `pkg/`
directory. Use `--redox PATH` for a separate generated build tree.
`verify` reads the complete cache without modifying it or using the
network. For a partial cache use `prepare --offline --profile minimal`
or the corresponding profiles. Existing bytes that disagree with the
lock stop preparation. Restore the matching cache or use a fresh directory
if Redox has replaced the objects at their original URLs.

The cache covers Redox binary inputs only. The host Rust toolchain,
host build dependencies, Cargo crates, Git sources, source archives and
board firmware have separate fetch steps. A cache restoration does not
make the entire source build offline. Use a fresh checkout to avoid
mixing previously compiled outputs or installed compilers into a build.

## Refresh for a new upstream snapshot

Use a separate, freshly generated Redox tree without earlier recipe
outputs. Run `make prefix CONFIG_NAME=minimal` in it to obtain the
intended compiler archives and build the host tools. Review their hashes
against the corresponding toolchain SHA256SUM on static.redox-os.org.
Use the same checkout throughout. Starting from the repository root,
prefetch the resolved binary inputs without building source packages.

```sh
(
    cd redox
    unset COOKBOOK_BINARY_REPO
    export TARGET=aarch64-unknown-redox
    for profile in minimal desktop full; do
        target/release/repo fetch --only-binaries --repo-binary \
            --with-package-deps \
            --filesystem="config/aarch64/pinebookpro/$profile.toml" || exit 1
    done
)
python3 scripts/image_inputs.py capture --cache .build/next-cache --lock .build/next-lock
python3 scripts/image_inputs.py prepare --offline --cache .build/next-cache \
    --lock .build/next-lock --profile minimal --profile desktop --profile full
```

For a capture from an existing local mirror supply `--binary-repo PATH`
or keep `COOKBOOK_BINARY_REPO` set. Capture visits only the source
archives of tracked recipes, excluding locally signed build outputs.
Check the index, public key, package changes and all three builds before
replacing the tracked lock. Keep prior caches with their respective
commits. Never publish a builder's `redox/build/` or a running disk.

## Regression checks

```sh
python3 tests/test_image_inputs.py
# After building minimal with the export above
python3 scripts/test-package-cache.py
```

The second command runs the real Cookbook in temporary offline trees.
It checks a source fallback, a valid cached package, missing files,
a mismatched metadata record, a different signed package and a missing
index.

The board's source-built package manager and the host build both use
the pkgar reader in `sources/pkgutils`. After preparing the desktop
inputs, run `python3 scripts/compare-pkgar.py` with GNU time installed.
It reverses the [decoder patch](../upstream/downstream/pkgutils/)
in a temporary source tree, builds both versions, extracts the same
signed libxcb archive and compares file contents, modes and symlink
targets. Timings and peak RSS apply to the host running the comparison.
