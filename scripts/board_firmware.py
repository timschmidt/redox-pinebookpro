#!/usr/bin/env python3
"""Rebuild the tested RK3399 boot files in a new directory using public inputs."""
import argparse
import hashlib
import json
import lzma
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent
MANJARO = ("https://github.com/manjaro-arm/pbpro-images/releases/download/22.02/"
           "Manjaro-ARM-minimal-pbpro-22.02.img.xz")
TFA = "https://github.com/ARM-software/arm-trusted-firmware.git"
REVISION = "87cc230066271910096e025cf07376dba6c361d8"
DTC = "https://git.kernel.org/pub/scm/utils/dtc/dtc.git"
DTC_REVISION = "8f48565e5cfedc74d3f7512f1e0188e9d85dc1de"
PREFIX_SIZE = 1 << 20
PREFIX_SHA = "0420264479cd7781fe9e75a43e122fd84fa0c6526764df5acbc5b23745aea882"
LOADER_START = 64 * 512
FIT_START = 0x4000 * 512
FIT_SIZE = 0x744 * 512
TRACE_FIT = "u-boot-wake-trace.itb"
TRACE_PATCH = ROOT / "upstream/external/trusted-firmware-a/001-rk3399-wake-trace.patch"
TRACE_PATCH_SHA = "f437342a378b8bf8ad73a6b1833dfc47b70084366d9020febd10c7c25dd6fe94"
# The first-stage file includes zero padding up to sector 0x4000.
FILES = {
    "loader.bin": (FIT_START - LOADER_START,
                   "21591c14219a3f3802ce7c7334c2fbbb9669514f35e9f173c5a06db5ef1a7fd8"),
    "factory.itb": (FIT_SIZE, "f1069aedb30f91907fa4367ed2b4450d31f265177f48c4b8d10bae710e0e2485"),
    "u-boot.itb": (FIT_SIZE, "e58acf553533f5c240a141fbd72ad49477bdb2895765db51a6ad62aea6bd133e"),
    TRACE_FIT: (FIT_SIZE, "36267138bfc06097e023f164f7524cb7d163d7a528fd3500a43ef43bb3cfe8b9"),
    "rk3399-pinebook-pro.dtb": (0x10fc8, "080e7eb23bea31e862c052748c2b334d81824f45d585223626474f51d48b4e6b"),
}


def checked(name, data, size, sha):
    if len(data) != size or hashlib.sha256(data).hexdigest() != sha:
        raise ValueError(f"{name} does not match the Pinebook Pro reference")
    return data


def read_firmware(directory, name):
    """Use only the pinned files, independently of any adjacent manifest."""
    size, sha = FILES[name]
    path = directory / name
    if not path.is_file():
        raise ValueError(f"Missing regular firmware file {path}")
    with path.open("rb") as f:
        return checked(name, f.read(size + 1), size, sha)


def extract(prefix):
    # This is an authenticated prefix by digest, not a complete XZ stream.
    # Bound both the decoder dictionary and output, and check each extent.
    checked("Manjaro release prefix", prefix, PREFIX_SIZE, PREFIX_SHA)
    raw = lzma.LZMADecompressor(format=lzma.FORMAT_XZ, memlimit=128 << 20).decompress(
        prefix, max_length=FIT_START + FIT_SIZE)
    return (checked("loader.bin", raw[LOADER_START:FIT_START], *FILES["loader.bin"]),
            checked("factory.itb", raw[FIT_START:], *FILES["factory.itb"]))


def repository(cache, name, url, revision, offline):
    source = cache / name
    if not source.exists() and not offline:
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            candidate = Path(tmp) / name
            subprocess.run(["git", "init", "--quiet", candidate], check=True)
            git = ["git", "-C", candidate]
            subprocess.run([*git, "fetch", "--quiet", "--depth=1", url, revision], check=True)
            subprocess.run([*git, "update-ref", "HEAD", revision], check=True)
            candidate.rename(source)
    if not (source / ".git").is_dir():
        raise ValueError(f"Missing cached source {source}")
    head = subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"], text=True).strip()
    if head != revision:
        raise ValueError(f"Expected {name} {revision}, found {head}")
    return source


def export(source, revision, tree):
    tree.mkdir(exist_ok=True)
    archive = tree.parent / (tree.name + ".tar")
    subprocess.run(["git", "-C", source, "archive", "--output", archive, revision], check=True)
    subprocess.run(["tar", "-xf", archive, "-C", tree], check=True)


def source_inputs(cache, offline):
    prefix = cache / "pbpro-22.02.img.xz.prefix"
    if not offline:
        cache.mkdir(parents=True, exist_ok=True)
        if not prefix.exists():
            with tempfile.NamedTemporaryFile(dir=cache) as f:
                subprocess.run(["curl", "--proto", "=https", "--fail", "--silent", "--show-error",
                                "--location", "--retry", "3", "--range", f"0-{PREFIX_SIZE - 1}",
                                "--max-filesize", str(PREFIX_SIZE), "--output", f.name, MANJARO],
                               check=True)
                checked("Manjaro release prefix", f.read(), PREFIX_SIZE, PREFIX_SHA)
                os.link(f.name, prefix)
    if not prefix.is_file():
        raise ValueError(f"Incomplete firmware input cache {cache}")
    with prefix.open("rb") as f:
        loader, factory = extract(f.read(PREFIX_SIZE + 1))
    return loader, factory, *tfa_sources(cache, offline)


def tfa_sources(cache, offline):
    source = repository(cache, "tf-a-v2.16.0", TFA, REVISION, offline)
    dtc = repository(cache, "dtc", DTC, DTC_REVISION, offline)
    gitlink = subprocess.check_output(
        ["git", "-C", source, "rev-parse", f"{REVISION}:contrib/dtc"], text=True)
    if gitlink.strip() != DTC_REVISION:
        raise ValueError("TF-A submodule differs from pinned dtc")
    return source, dtc


def compile_bl31(tree, build_dir, env, *, trace=False):
    if trace:
        patch = TRACE_PATCH.read_bytes()
        if hashlib.sha256(patch).hexdigest() != TRACE_PATCH_SHA:
            raise ValueError("Unexpected TF-A wake trace patch")
        # This is an archive inside a possible enclosing Git checkout.
        # Apply only to the exported TF-A tree.
        subprocess.run(["git", "apply", "--whitespace=error-all", "-"], cwd=tree,
                       env=env | {"GIT_CEILING_DIRECTORIES": str(tree.parent)},
                       input=patch, check=True)
    subprocess.run(["make", "-C", tree, "-j6", f"BUILD_BASE={build_dir}", "PLAT=rk3399",
                    "CROSS_COMPILE=aarch64-unknown-redox-", "M0_CROSS_COMPILE=arm-none-eabi-",
                    "BUILD_STRING=v2.16.0", 'BUILD_MESSAGE_TIMESTAMP="09:22:44, Dec 12 2026"',
                    *(["RK3399_PM_TRACE=1"] if trace else []), "bl31"], env=env, check=True)
    return build_dir / "rk3399/release/bl31/bl31.elf"


def build(args):
    output = args.output.resolve()
    if output.exists() or args.output.is_symlink():
        raise ValueError(f"Output must be a new directory: {args.output}")
    if not re.fullmatch(r"[/a-zA-Z0-9_.-]+", str(output)):
        raise ValueError("Use a simple build path without spaces or shell metacharacters")
    env = os.environ.copy()
    env["PATH"] = str(args.redox.resolve() / "prefix/aarch64-unknown-redox/sysroot/bin") + os.pathsep + env["PATH"]
    for tool in ("aarch64-unknown-redox-gcc", "arm-none-eabi-gcc", "make", "git", "tar", "dtc"):
        if not shutil.which(tool, path=env["PATH"]):
            raise ValueError(f"Missing host tool {tool}")
    loader, factory, source, dtc = source_inputs(args.cache.resolve(), args.offline)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        work = Path(tmp)
        tree = work / "tf-a"
        # git archive omits submodule contents. Export both pinned trees.
        export(source, REVISION, tree)
        export(dtc, DTC_REVISION, tree / "contrib/dtc")
        result = work / "out"
        result.mkdir()
        (result / "loader.bin").write_bytes(loader)
        (result / "factory.itb").write_bytes(factory)
        elf = result / "bl31.elf"
        shutil.copyfile(compile_bl31(tree, work / "build", env), elf)
        subprocess.run([ROOT / "scripts/rebuild-uboot-itb.py", "--require-reference",
                        "--extract-dtb", result / "rk3399-pinebook-pro.dtb",
                        result / "factory.itb", elf, result / "u-boot.itb"], env=env, check=True)
        if args.trace_wake:
            trace_elf = result / "bl31-wake-trace.elf"
            shutil.copyfile(compile_bl31(tree, work / "trace", env, trace=True), trace_elf)
            subprocess.run([ROOT / "scripts/rebuild-uboot-itb.py", result / "factory.itb",
                            trace_elf, result / TRACE_FIT], env=env, check=True)
        for name in FILES:
            if name != TRACE_FIT or args.trace_wake:
                read_firmware(result, name)
        manifest = dict(manjaro=MANJARO, prefix_bytes=PREFIX_SIZE, prefix_sha256=PREFIX_SHA,
                        tfa=TFA, revision=REVISION, dtc=DTC, dtc_revision=DTC_REVISION,
                        sha256={p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                                for p in sorted(result.iterdir())})
        if args.trace_wake:
            manifest["wake_trace_patch_sha256"] = TRACE_PATCH_SHA
        (result / "firmware.json").write_text(json.dumps(manifest, indent=2) + "\n")
        output.mkdir(mode=0o700)
        for path in result.iterdir():
            os.link(path, output / path.name)
    print(f"Verified boot files in {output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path, help="new directory for checked files")
    parser.add_argument("--redox", type=Path, default=ROOT / "redox", help="Redox build providing cross GCC")
    parser.add_argument("--cache", type=Path, default=ROOT / ".build/firmware-inputs")
    parser.add_argument("--offline", action="store_true", help="require all cached inputs")
    parser.add_argument("--trace-wake", action="store_true",
                        help="also build a separate diagnostic FIT with RK3399 PMU UART tracing")
    args = parser.parse_args()
    try:
        build(args)
    except (ValueError, OSError, lzma.LZMAError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"board_firmware: {exc}\n")


if __name__ == "__main__":
    main()
