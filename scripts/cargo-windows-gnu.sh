#!/usr/bin/env bash
# Build without MSVC using Rust's GNU host, LLVM linker and verified MinGW libraries.
set -euo pipefail

workspace_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
target=x86_64-pc-windows-gnu
mingw_version=1.91.1
toolchain="$mingw_version-$target"
mingw_sha256=c49afd694fc4e276662de7f6edf3ff0c21f91c7c03ad81c3006f287ccd1d1079
if ! command -v cygpath >/dev/null 2>&1; then
    printf '%s\n' 'Run this helper in Git Bash on Windows; other platforms can use cargo directly.' >&2
    exit 1
fi

# GCC response files use GNU quoting, while LLD reads Windows quoting here.
# Keep linker inputs outside workspace paths containing spaces, e.g. Program Files.
cache_root="${XIANGQIFORGE_BUILD_CACHE:-$USERPROFILE/.xiangqiforge-build-tools}"
tool_cache="$(cygpath -u "$cache_root")/$toolchain"
if [[ "$tool_cache" == *" "* ]]; then
    printf 'Choose a cache path without spaces using XIANGQIFORGE_BUILD_CACHE: %s\n' "$tool_cache" >&2
    exit 1
fi
cache_dir="$tool_cache"
lib_dir="$cache_dir/native-libs"
legacy_lib_dir="$workspace_dir/.build-tools/rust-mingw-$mingw_version/lib"

# A GNU target alone still uses the MSVC host for build scripts and proc macros.
# Require the pinned GNU host without changing rustup's default toolchain.
if ! rust_sysroot=$(rustup run "$toolchain" rustc --print sysroot); then
    printf 'Install the GNU host toolchain, then retry:\n  RUSTUP_USE_CURL=1 timeout --kill-after=5s 180s rustup toolchain install %s --profile minimal --component llvm-tools-preview --no-self-update\n' "$toolchain" >&2
    exit 1
fi
rust_sysroot=${rust_sysroot%$'\r'}

if [[ ! -f "$lib_dir/libkernel32.a" ]]; then
    mkdir -p -- "$cache_dir"
    if [[ -e "$lib_dir" ]]; then
        printf 'Incomplete cache at %s; inspect it before retrying.\n' "$lib_dir" >&2
        exit 1
    fi
    if [[ -f "$legacy_lib_dir/libkernel32.a" ]]; then
        cp -R -- "$legacy_lib_dir" "$lib_dir"
    else
        archive_dir=$(mktemp -d "$cache_dir/archive.XXXXXX")
        extracted_dir=$(mktemp -d "$cache_dir/extracted.XXXXXX")
        archive="$archive_dir/rust-mingw.tar.xz"
        curl --fail --location --retry 2 --connect-timeout 20 --max-time 300 \
            --output "$archive" \
            "https://static.rust-lang.org/dist/2025-11-10/rust-mingw-$mingw_version-$target.tar.xz"
        printf '%s  %s\n' "$mingw_sha256" "$archive" | sha256sum --check --status
        tar --extract --file "$archive" --directory "$extracted_dir"
        source_libs="$extracted_dir/rust-mingw-$mingw_version-$target/rust-mingw/lib/rustlib/$target/lib/self-contained"
        cp -R -- "$source_libs" "$lib_dir"
    fi
fi

# Retain GCC's DLL entry-point rules, but select LLD to merge raw-dylib imports.
host_bin="$(cygpath -m "$rust_sysroot")/lib/rustlib/$target/bin"
gnu_bin="$host_bin/self-contained"
lld_bin="$host_bin/gcc-ld"
linker="$gnu_bin/x86_64-w64-mingw32-gcc.exe"
if [[ ! -f "$linker" || ! -f "$lld_bin/ld.lld.exe" ]]; then
    printf 'Rust GNU linker tools not found under: %s\n' "$host_bin" >&2
    exit 1
fi

# GNU dlltool invokes an external assembler, which may be an unrelated 32-bit as.
# LLVM's dlltool writes import libraries directly; llvm-ar selects this mode by name.
llvm_ar="$host_bin/llvm-ar.exe"
if [[ ! -f "$llvm_ar" ]]; then
    printf 'Install the official LLVM tools, then retry:\n  RUSTUP_USE_CURL=1 timeout --kill-after=5s 180s rustup component add llvm-tools-preview --toolchain %s\n' "$toolchain" >&2
    exit 1
fi
mkdir -p -- "$tool_cache"
dlltool="$(cygpath -m "$tool_cache")/llvm-dlltool.exe"
if ! cmp --silent -- "$llvm_ar" "$dlltool"; then
    cp -- "$llvm_ar" "$dlltool"
fi

# Rust's stripped GCC has no collect2, so -fuse-ld alone still invokes GNU ld.
lld_specs="$(cygpath -m "$tool_cache")/lld-linker.specs"
printf '%s\n' '*linker:' 'ld.lld' > "$lld_specs"

# Prioritize the official GNU tools and their DLLs only in this process.
export PATH="$(cygpath -u "$gnu_bin"):$(cygpath -u "$host_bin"):$(cygpath -u "$rust_sysroot")/bin:$PATH"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$linker"
export CARGO_TARGET_DIR="$(cygpath -m "$tool_cache")/target"
# Encoded flags preserve individual linker arguments across host and target crates.
printf -v CARGO_ENCODED_RUSTFLAGS '%s\x1f%s\x1f%s\x1f%s\x1f%s\x1f%s\x1f%s\x1f%s\x1f%s\x1f%s\x1f%s\x1f%s' \
    -C linker-flavor=gcc -C link-self-contained=yes -C "dlltool=$dlltool" \
    -C "link-arg=-specs=$lld_specs" -C "link-arg=-B$lld_bin/" \
    -L "native=$(cygpath -m "$lib_dir")"
export CARGO_ENCODED_RUSTFLAGS
export CARGO_ENCODED_RUSTDOCFLAGS="$CARGO_ENCODED_RUSTFLAGS"

if [[ $# -eq 0 ]]; then
    set -- test --workspace
fi
cargo_command=$1
shift
# Native GNU builds apply encoded flags to build scripts and proc macros too.
# Passing --target would restrict these flags to target crates only.
exec rustup run "$toolchain" cargo "$cargo_command" --manifest-path "$workspace_dir/Cargo.toml" "$@"
