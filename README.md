# IntelliJ LSP for OpenIDEA

把 JetBrains 官方 `intellij-server` 接到 OpenIDEA 上。装一次插件，Java/Kotlin 就有补全、
诊断、重命名、跳转，**包括跳到 jar 里的类**。

## 两个产物，分工固定

| 文件 | 是什么 | 装到哪 |
|---|---|---|
| `dist/intellij-lsp/` | OpenIDEA 插件包（`plugin.toml` + `dist/plugin.wasm` + `icon.svg` + `settings.schema.json`） | IDE 里「Install Plugin from Disk…」 |
| `ij-lsp` | 原生中转，**同时**是部署器与控制面 | 由插件写到 `~/.openidea-ij-lsp/bin/ij-lsp` |

`ij-lsp` 的两个平台版本都 `include_bytes!` 进了 wasm：远程开发时插件跑在服务器上，
那是它唯一能到达的机器。插件只做三件事——把二进制落盘、`chmod`、启动控制面；
**部署、写语言定义、起服务端、许可，全部在原生 `ij-lsp` 里**。

为什么不让插件自己干：wasm 的 `host::fs` 没有 `chmod`，`MAX_WRITE_BYTES = 16 MiB`
装不下 390 MB 的归档，`process:` 的 pin 机制还要求程序在授权时就已存在。原生程序没有这些约束。

## 为什么是现在这个形状

四件事决定了架构，都是实测出来的：

1. **插件不能注册 LSP server，也不能接管内置语言**。`contributes` 下没有 `languageServers`；
   官方文档写明插件不得复用内置定义的 id 与扩展名，`LanguageRegistry::build` 里
   `if languages.iter().any(|l| l.id == cfg.id) { continue }` 直接把撞名的插件语言扔掉。
   → 接管 Java/Kotlin 的只能是**用户级语言定义**
   `$OPENIDEA_SERVER_HOME/config/languages/{java,kotlin}.toml`（默认 `~/.openidea/config/languages/`）。
   **这是 server 的目录，不是 desktop 的**：远程开发时 desktop 在你自己的机器上，
   只有 server 跑在这台机器上，它读 `server_home().join("config").join("languages")`。
   写到 desktop 的 `~/.config/ai.l0ng.openidea` 会被一个根本没在跑的进程读。

2. **多个窗口不能各起一个 server**。`--system-path` 一个目录只许一个实例，而索引库路径由
   workspace 决定、与 `--system-path` 无关，换目录也躲不开 RocksDB 的 LOCK。
   → 所有窗口共用一个 server：`--socket=127.0.0.1:64399 --multi-client`。

3. **jar 内跳转靠一次 didOpen**。server 通过 `workspace/textDocumentContent` 把 jar 里的类变成
   反编译文本交给客户端，OpenIDEA 显示它、却从不给这份虚拟文档发 `textDocument/didOpen`；
   server 侧没有 PSI 就对 definition/hover 一律返回空。
   → 必须在**客户端自己那条连接里**补这一帧。插件做不到（拿不到那条连接：
   `language-servers` 只放行服务端自有方法，`ipc` 只能连 Unix socket，`net` 只有 HTTP），
   所以放一个中转进程在中间。

4. **语言定义被读一次就缓存**。改完必须重启 IDE，否则还是旧定义在跑。

```
OpenIDEA 窗口 A ──stdio──> ij-lsp ──TCP──┐
                                          ├──> intellij-server（唯一，--multi-client）
OpenIDEA 窗口 B ──stdio──> ij-lsp ──TCP──┘
```

## 构建与打包

```bash
scripts/build.sh      # 编两个平台的 ij-lsp → 收进 assets/bin → 编 wasm
scripts/package.sh    # 拼出 dist/intellij-lsp/
```

顺序不能反：插件用 `include_bytes!` 收编两个平台的代理。需要 Rust、
`wasm32-wasip2` 与 `x86_64-pc-windows-gnu` 两个 target，Windows 交叉编译还要
`gcc-mingw-w64-x86-64`。

## 装好之后

首次用插件命令 `IntelliJ LSP: 配置并启用`（`ij-lsp.setup`）：

1. 把 `ij-lsp` 写到 `~/.openidea-ij-lsp/bin/`，`chmod 755`，跑一次 `--version` 验身；
2. 启动控制面（`ij-lsp serve`，绑 `127.0.0.1:64400`，token 在 `control.token`）；
3. 通过控制面 `POST /actions/setup`，由 `ij-lsp` 下载/复用 `intellij-server`、
   写两份语言定义、起共享服务端、没许可就自动开试用；
4. **重启 IDE**（语言定义只在启动时读一次）。

其余命令：状态、打开面板、重启服务端、清索引、撤销、
许可（试用/登录/激活码/许可证服务器）、设置、授权。

## 只装一次，装在桌面

插件只从桌面装一次（`Install Plugin from Disk…` 选 `dist/intellij-lsp-<version>.zip`）。
打开远程项目时，桌面会用自己的包把插件推到 `openidea-server` 的
`data/remote-plugins/`，并在那里记下你授予的权限 —— 那份是**镜像**，由桌面同步，
既不需要也不应该手工落盘（`plugin_sync_packages` 会把不在同步列表里的包卸掉）。

为什么非推不可：wasm 跑在项目所在的机器上（`crates/ide-host/src/plugins/remote_host.rs`
开头那句 "Wasm runs where the project is"），远程窗口的 `plugin_run_command` 也路由到
服务器。所以「服务器上一点代码都没有」和「远程窗口里能用面板」不可兼得。

两个 shell 权限都要勾：本地 Windows 用 `cmd`，远程项目的插件在 Linux 上跑、只有 `bash`。
在 Windows 上勾 `process:bash` 即使本机没有 bash 也无害 —— 授权会记下来，落到服务器上
才真正解析出可执行文件。

## 界面只有一处：IDE 里的工具窗口

`ij-lsp` 的 HTTP 控制面**只给人以外的东西看**：它回 JSON，连 `GET /` 也只列接口。
所有画面由插件渲染——`assets/panel.html` 跑在 IDE 的沙箱 frame 里（无网络、无 IDE API，
只有 `openidea.postMessage` / `openidea.onMessage`），插件把每条消息翻译成一次控制面请求，
再把结果 post 回去。

这么分是因为它同时解决三个问题：
- **远程开发**：frame 跑在插件跑的那台机器上，和 `ij-lsp` 同一台，所以永远连 `127.0.0.1`。
  不需要把控制面开放到网络，也不需要你从 Windows 浏览器去够服务器上的端口。
- **设置只有一份**：端口、region、堆、KMP 导入这些旋钮都在 `ij-lsp` 的 `settings.json`，
  面板是它的编辑框。插件设置页只有一个「随 IDE 启动中转程序」。
- **长任务不会断**：面板发来的「配置并启用」直接复用命令实现，那些已经跑在 task 里，
  390 MB 下载和 Gradle 重导入能续期，不会被 5 秒预算切断。

命令 `IntelliJ LSP: 打开面板` 或 Tools 菜单同一项可以把它叫出来（工具窗口在右侧）。

## 踩过的坑（改代码前先看）

- **`activate` 里不能有 `host::fetch`**。它跑在 `Host::startup_finished` 的
  `Runtime::block_on` 主线程上，宿主 `fetch` 内部再 `block_on` 一次就是 runtime 里起 runtime，
  tokio 直接 panic，整个 `openidea-server` 退出——桌面表现是「点项目打不开」，且没有任何提示。
  控制面一律懒启动，`activate` 只读文件。
- **视图事件只有 5 秒**。`plugin_view_event` 的预算与命令相同，冷启动守护进程要等端口，
  一口气等满就会 `timed out after 5s` → `crashed (1), restarting in 1s`。
  所以面板走「先起进程、立刻回 waiting、600ms 后重试」。
- **语言定义要写 server 的目录，不是 desktop 的**。远程开发时这两台机器不是同一台；
  写到 desktop 路径表面上「写成功了」，实际没有进程会读，表现就是「装完了却还是 jdtls」。
- **`~` 在引号里不会被 shell 展开**。交给 shell 的路径要先展开成绝对路径；
  而交给 `host::fs` 的路径必须留 `~/…`，因为 `fs.read:`/`fs.write:` 按文本前缀比对。
- **`pgrep -f` 会匹配到自己**。找 server 进程扫 `/proc`，并且要按 `--system-path` 认领——
  只按端口匹配会杀掉别的 app 目录用同一默认端口的服务端。
- **归档顶层目录名与 build 号对不上**（`intellij-server-2027.1` vs `271.3588.0`）。
  解压要解到暂存目录、再按 `bin/<server entry>` 把产品目录找出来，不能猜名字。
- **`PATCH /settings` 收到未知键必须报错**。serde 默认忽略未知字段，UI 会显示成功而设置没变。
- **改设置要重启服务端**。启动指纹（`server.launch`）记着上一次的 binary/地址/region/
  共享级别/空闲超时/JVM 参数；不比对就会让服务端跑在过期的 import 选项上——
  看起来一切正常，只是永远解析不到符号。
- **JVM 的 `user.home` 取自 passwd，不是 `$HOME`**。清索引要同时清两处。
- **索引库只看目录在不在**决定复用，从不校验是不是用当前 KMP 开关建的。
- **KMP 源集默认不导入**：`-Dcom.jetbrains.ls.imports.gradle.kmp.import=true`
  （注意是 `imports`）。不开，`.kt` 永远不进索引，Java 里引用 Kotlin 全报红。
- **`workspace/textDocumentContent` 请求前绝不能补 didOpen**，否则 server 不再生成反编译骨架。
- **测 definition 坐标要对在标识符上**。`@` 本身不是可解析引用；算错一列就得到空数组，
  然后误判成「能力没生效」——这个错栽过四次。

## 许可

本仓库以 Apache-2.0 发布，见 `LICENSE`。

`vendor/openidea-plugin/` 是 OpenIDEA 官方插件 SDK 的副本（同样是 Apache-2.0），
按原样 vendored 进来是为了让 `cargo build` 在离线机器上也能跑；它不属于本项目的
改动范围，升级时整体替换即可。
