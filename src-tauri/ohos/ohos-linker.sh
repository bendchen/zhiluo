#!/bin/sh
# OHOS 交叉链接包装器（cargo 的 linker 字段只收单个可执行文件）。
# 必须带 --target / --sysroot / -fuse-ld=lld，且必须显式链接 libace_napi.z.so：
# 不链的话 .so 的 DT_NEEDED 只有 libc.so，真机 dlopen 时
# "relocating failed: symbol not found: napi_get_value_string_utf8"（P2 实测 2026-11-06）。
set -e
NDK="${OHOS_NDK_HOME:-/Applications/DevEco-Studio.app/Contents/sdk/default/openharmony/native}"
exec "$NDK/llvm/bin/clang" \
  --target=aarch64-linux-ohos \
  --sysroot="$NDK/sysroot" \
  -fuse-ld=lld \
  "$@" \
  -L"$NDK/sysroot/usr/lib/aarch64-linux-ohos" \
  -l:libace_napi.z.so
