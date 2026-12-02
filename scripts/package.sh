#!/usr/bin/env bash
# Assembles the installable plugin package.
#
# The IDE installs a plugin from a *folder* ("Install Plugin from Disk…"), so the
# deliverable is a directory holding exactly what the manifest names and nothing
# else: the two native proxies are not here because they travel inside the wasm.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/dist/intellij-lsp"

rm -rf "$out"
mkdir -p "$out/dist"

cp "$root/plugin.toml" "$out/plugin.toml"
cp "$root/icon.svg" "$out/icon.svg"
cp "$root/settings.schema.json" "$out/settings.schema.json"
cp "$root/dist/plugin.wasm" "$out/dist/plugin.wasm"

echo "打包完成：$out"
find "$out" -type f -printf '  %-28P %8s 字节\n' | sort
