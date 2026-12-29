"""Build the same AArch64 Redox runtime probes for physical and virtual tests."""
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-unknown-redox"
PROBES = ("static", "dynamic", "unwind", "cxx")
# Always separate from the diagnostics accepted by pbp-status on a board.
QEMU_PROBES = ("irq", "inhibit", "input", "fork")


def build_report(redox, directory):
    """Build the standalone, read-only report tool for a diagnostic slot."""
    prefix = redox / "prefix" / TARGET / "sysroot/bin"
    env = dict(os.environ, PATH=str(prefix) + os.pathsep + os.environ["PATH"])
    binary = directory / "pbp-report"
    subprocess.run([prefix / "rustc", "--edition=2024", "--target", TARGET,
                    "-Ctarget-feature=+crt-static", "-Cpanic=abort", "-Copt-level=s",
                    "-Cstrip=symbols", f"-Clinker={prefix / (TARGET + '-gcc')}",
                    "-Clink-arg=-lgcc", ROOT / "tools/pbp-report.rs", "-o", binary],
                   env=env, check=True)
    return binary


def build_go_probe(redox, directory):
    """Use Cookbook's host compiler with the Redox port, never the system Go."""
    goroot = (redox / "recipes/wip/dev/lang/go/target/x86_64-unknown-linux-gnu"
              / "stage/usr/lib/golang")
    compiler = goroot / "bin/go"
    if not compiler.is_file():
        raise ValueError("Build the full profile or make r.host:go CONFIG_NAME=full first")
    env = dict(os.environ, GOENV="off", GOFLAGS="", GOTOOLCHAIN="local", CGO_ENABLED="0",
               GOOS="redox", GOARCH="arm64", GOROOT=str(goroot), GOCACHE=str(directory / "cache"))
    binary = directory / "go-probe"
    subprocess.run([compiler, "build", "-trimpath", "-ldflags=-s -w", "-o", binary,
                    ROOT / "tests/aarch64-go-probe.go"], env=env, check=True)
    return binary


def build_probe(redox, kind, directory):
    if kind not in PROBES + QEMU_PROBES:
        raise ValueError(f"Unknown runtime probe {kind}")
    env = os.environ.copy()
    prefix = redox / "prefix" / TARGET / "sysroot/bin"
    env["PATH"] = str(prefix) + os.pathsep + env["PATH"]
    cc = prefix / (TARGET + "-gcc")
    binary = directory / kind
    if kind == "unwind" or kind in QEMU_PROBES:
        panic = "unwind" if kind == "unwind" else "abort"
        command = [prefix / "rustc", "--edition=2024", "--target", TARGET,
                   "-Ctarget-feature=+crt-static", f"-Cpanic={panic}", "-Copt-level=2",
                   "-Cforce-frame-pointers=yes", f"-Clinker={cc}", "-Clink-arg=-lgcc",
                   ROOT / f"tests/aarch64-{kind}-probe.rs"]
    elif kind == "cxx":
        # Some cross Clang releases select the x86_64 loader for
        # AArch64. Use the same interpreter as the native driver.
        command = [prefix / (TARGET + "-clang++"), "-std=c++17", "-Wall", "-Wextra", "-Werror",
                   "-Wl,--dynamic-linker=/lib/ld.so.1", ROOT / "tests/aarch64-cxx-probe.cpp"]
    else:
        command = [cc, "-Wall", "-Wextra", "-Werror"]
        if kind == "static":
            command.append("-static")
        command.append(ROOT / "sources/relibc/tests/link/dl-iterate-phdr.c")
    subprocess.run([*command, "-o", binary], env=env, check=True)
    return binary
