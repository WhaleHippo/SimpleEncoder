#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p logs
target=x86_64-pc-windows-msvc
flags=(--release --locked)

case "${1:-}" in
    linux)
        cargo build "${flags[@]}" 2>&1 | tee logs/build-linux.log
        ;;
    windows)
        cargo xwin build "${flags[@]}" --target "$target" 2>&1 | tee logs/build-windows.log
        if [[ -n "${FFMPEG_WINDOWS_DIR:-}" ]]; then
            python3 scripts/package_windows.py "${CARGO_TARGET_DIR:-target}/$target/release/simple-encoder.exe" \
                "$FFMPEG_WINDOWS_DIR" 2>&1 | tee logs/package-windows.log
        fi
        ;;
    test)
        cargo test "${flags[@]}" -- --nocapture 2>&1 | tee logs/test-release.log
        ;;
    test-windows)
        if [[ -n "${WSL_DISTRO_NAME:-}" ]]; then
            # Run the Windows test binary via WSL interop instead of Wine.
            export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER="${CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER:-env}"
        fi
        cargo xwin test "${flags[@]}" --target "$target" -- --nocapture 2>&1 | tee logs/test-windows-release.log
        ;;
    *)
        echo "사용법: $0 {linux|windows|test|test-windows}" >&2
        exit 2
        ;;
esac
