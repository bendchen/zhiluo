#!/bin/sh
# 交叉编译 wiz-ohos（含 wiz-core）到 aarch64-unknown-linux-ohos，并把产物放进 HAP 的 libs。
# 用法：ohos/build-ohos.sh [debug|release]
# 前置：DevEco Studio SDK 自带 cmake（aws-lc-sys 需要）、rustup target aarch64-unknown-linux-ohos。
set -e
MODE="${1:-debug}"
HERE="$(cd "$(dirname "$0")" && pwd)"
WORKSPACE="$(cd "$HERE/.." && pwd)"
# 鸿蒙工程独立在工作区根目录 .../wiz/harmony，不再位于 zhiluo/ 内（2026-11-23）
HARMONY="$(cd "$WORKSPACE/../.." && pwd)/harmony"
NDK="${OHOS_NDK_HOME:-/Applications/DevEco-Studio.app/Contents/sdk/default/openharmony/native}"
SYSROOT="$NDK/sysroot"

export CMAKE="$NDK/build-tools/cmake/bin/cmake"
export CMAKE_aarch64_unknown_linux_ohos="$CMAKE"
export PATH="$NDK/build-tools/cmake/bin:$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER="$HERE/ohos-linker.sh"
export CC_aarch64_unknown_linux_ohos="$NDK/llvm/bin/clang --target=aarch64-linux-ohos --sysroot=$SYSROOT"
export CXX_aarch64_unknown_linux_ohos="$NDK/llvm/bin/clang++ --target=aarch64-linux-ohos --sysroot=$SYSROOT"
export AR_aarch64_unknown_linux_ohos="$NDK/llvm/bin/llvm-ar"
export CFLAGS_aarch64_unknown_linux_ohos="--target=aarch64-linux-ohos --sysroot=$SYSROOT"
export CXXFLAGS_aarch64_unknown_linux_ohos="--target=aarch64-linux-ohos --sysroot=$SYSROOT"

cd "$WORKSPACE"
FLAGS=""
if [ "$MODE" = "release" ]; then FLAGS="--release"; fi
cargo build --offline --target aarch64-unknown-linux-ohos -p wiz-ohos $FLAGS

SO="$WORKSPACE/target/aarch64-unknown-linux-ohos/$MODE/libwiz_ohos.so"
echo "=== DT_NEEDED（必须含 libace_napi.z.so）==="
"$NDK/llvm/bin/llvm-readelf" -d "$SO" | grep NEEDED
mkdir -p "$HARMONY/entry/libs/arm64-v8a"
cp "$SO" "$HARMONY/entry/libs/arm64-v8a/libwiz_ohos.so"
echo "=== 已复制到 $HARMONY/entry/libs/arm64-v8a/libwiz_ohos.so ==="
