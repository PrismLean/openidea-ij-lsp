#!/usr/bin/env bash
# 一次构建三样东西：
#   dist/plugin.wasm        —— OpenIDEA 插件本体（wasm32-wasip2）
#   dist/ij-lsp             —— Linux 版原生中转
#   dist/ij-lsp.exe         —— Windows 版原生中转
#
# 两个平台的原生程序都随插件分发，因为远程项目时插件跑在服务器上、本地项目
# 时跑在 Windows 桌面上，同一个包必须两者都能用。
#
# 顺序不能反：插件用 include_bytes! 把两份二进制收进 wasm，所以它们必须先在
# assets/bin/ 就位，插件才编得过。
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

mkdir -p assets/bin dist

cargo build -p ij-lsp --release
cargo build -p ij-lsp --release --target x86_64-pc-windows-gnu

cp -f target/release/ij-lsp assets/bin/ij-lsp-linux
cp -f target/x86_64-pc-windows-gnu/release/ij-lsp.exe assets/bin/ij-lsp-windows.exe
chmod 644 assets/bin/ij-lsp-linux assets/bin/ij-lsp-windows.exe

cargo build --release --target wasm32-wasip2

cp -f target/wasm32-wasip2/release/openidea_plugin_ij_lsp.wasm dist/plugin.wasm
cp -f target/release/ij-lsp dist/ij-lsp
cp -f target/x86_64-pc-windows-gnu/release/ij-lsp.exe dist/ij-lsp.exe
chmod 755 dist/ij-lsp

printf 'plugin.wasm    %s 字节\nij-lsp         %s 字节\nij-lsp.exe     %s 字节\n' \
  "$(stat -c%s dist/plugin.wasm)" "$(stat -c%s dist/ij-lsp)" "$(stat -c%s dist/ij-lsp.exe)"
