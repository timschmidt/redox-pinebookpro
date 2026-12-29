#!/usr/bin/env bash
# Runs on the full Redox system. Everything, including Cargo's home,
# lives in a disposable directory. No network or registry is needed.
set -eu
work=$(mktemp -d "${TMPDIR:-/tmp}/pbp-tools.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$work"
export CARGO_HOME="$work/cargo" CARGO_TARGET_DIR="$work/target"

echo PBP_TOOLS_START
clang --version
c++ --version
rustc --version
cargo --version

cat > thread.c <<'C'
#include <pthread.h>
#include <stdio.h>

static void *double_it(void *ptr) {
    *(int *)ptr *= 2;
    return ptr;
}

int main(void) {
    int n = 21;
    pthread_t thread;
    void *answer = NULL;
    if (pthread_create(&thread, NULL, double_it, &n) ||
        pthread_join(thread, &answer) || answer != &n || n != 42) return 1;
    puts("PBP_C_OK");
    return 0;
}
C
cc -pthread thread.c -o thread
./thread

cat > unwind.cpp <<'CPP'
#include <cstdio>
#include <stdexcept>
#include <string>

int main() {
    try {
        throw std::runtime_error("redox");
    } catch (const std::exception &e) {
        if (std::string(e.what()) != "redox") return 1;
        std::puts("PBP_CXX_OK");
        return 0;
    }
    return 2;
}
CPP
c++ -std=c++17 unwind.cpp -o unwind
if ! ./unwind; then
    # Keep the link and program headers for diagnosis before the VM exits.
    c++ -### -std=c++17 unwind.cpp -o unwind
    readelf -l -d unwind
    exit 1
fi

mkdir src
cat > Cargo.toml <<'TOML'
[package]
name = "pbp-tools"
version = "0.1.0"
edition = "2021"
TOML
echo 'int from_c(int x) { return x + 2; }' > bridge.c
cat > build.rs <<'RS'
use std::{env, process::Command};

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let obj = format!("{out}/bridge.o");
    let lib = format!("{out}/libbridge.a");
    assert!(Command::new("cc").args(["-c", "bridge.c", "-o", &obj])
        .status().unwrap().success());
    assert!(Command::new("ar").args(["rcs", &lib, &obj])
        .status().unwrap().success());
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static=bridge");
}
RS
cat > src/main.rs <<'RS'
extern "C" {
    fn from_c(value: i32) -> i32;
}
fn main() {
    assert!(std::thread::available_parallelism().is_ok());
    let worker = std::thread::spawn(|| unsafe { from_c(40) });
    assert_eq!(worker.join().unwrap(), 42);
    println!("PBP_RUST_OK");
}
RS
cargo run --offline
echo PBP_TOOLS_DONE
