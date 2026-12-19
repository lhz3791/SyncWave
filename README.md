<img src="src-tauri/icons/128x128.png" alt="SyncWave" width="80">

# SyncWave · 同频

**一处复制，处处粘贴。** Copy here. Paste anywhere.

文本和图片自动同步，文件和文件夹按需下载。设备间直接传输，不需要注册账号或搭建中转服务器。

应用常驻托盘。**Windows、Linux、macOS 都使用系统原生控件**，不需要 WebView、Node.js 或 JavaScript 运行时。`src-tauri/` 仅沿用旧目录名。

[使用](#使用) · [在线更新](#在线更新) · [从源码构建](#构建) · [安全与隐私](SECURITY.md) · [参与贡献](CONTRIBUTING.md)

![Linux 剪贴板历史，使用模拟数据](design/clipboard.png)

| 平台 | 托盘与窗口 | 剪贴板变化检测 | 自启动 |
|---|---|---|---|
| Windows 10/11 | Shell_NotifyIcon、Win32 标准控件 | `WM_CLIPBOARDUPDATE` | 当前用户 HKCU Run |
| Linux | D-Bus StatusNotifierItem / DBusMenu、GTK 3 | Wayland data-control，X11 XFixes 兜底 | XDG Autostart |
| macOS | AppKit NSStatusItem、NSWindow | 后台只比对 `NSPasteboard.changeCount` | LaunchAgent |

## 使用

从 [SyncWave Releases](https://github.com/lhz3791/SyncWave/releases) 选择匹配平台和架构的安装包：Linux 用 Debian 包，Windows x64 用安装器或便携版，macOS 打开 DMG 后把应用拖入「应用程序」。未发布对应产物时请[从源码构建](#构建)。目前 Linux 已进行本机验证；Windows 和 macOS 的原生界面、安装及更新仍需实机验证。

> 剪贴板可能包含密码、验证码等敏感信息。仅配对可信设备。**暂停自动同步不会停止本机历史记录**；不希望记录时请从托盘退出。历史和接收文件未加密存储。

1. 在两台电脑上启动 SyncWave，打开托盘菜单 **设置**。Linux 点击顶部的设备名称即可改名，按 Enter 或点击对勾保存，Esc 取消。Windows 和 macOS 直接编辑设备名称后点击「保存」。
2. 在「设备与配对」中选择对方，点击「配对」。双方核对同一个 6 位 PIN 后再确认。可随时解除配对。
3. 打开自动同步后，**文本、截图和图片内容**会自动写入已连接设备的剪贴板，传输完成即可用 Ctrl+V / ⌘V 粘贴，不用打开窗口。图片使用现有分块协议自动拉取，接收端需更新；失败时可在历史里重试。文件和文件夹（包括从文件管理器复制的图片文件）仍需在对端打开 **剪贴板**，点击「下载并复制」。
4. 历史保留最近 50 条。可复制、再次同步、打开文件所在目录或删除记录。删除历史不会删除已下载到接收目录的文件。Linux 可按类型筛选，按 Ctrl+F 搜索摘要或设备名，点击记录复制，点击右侧「⋯」或右键打开更多操作。路径字符串属于文本，只有真正的文件才在「文件」分类中显示。Windows 先选择列表项，再用下方按钮操作，也可以双击复制或拉取。

设置支持自动同步、系统通知、开机启动、Tailscale 发现和打开接收目录。关闭同步不会主动断开连接。配对通知不受普通通知开关限制。

默认每个用户只运行一份。重复运行 `syncwave --history` / `syncwave --settings` 会唤醒现有进程的窗口。单实例通过系统数据目录的文件锁实现，与自定义数据目录、安装位置和监听端口无关；转发只通过本机回环 UDP 发送随机实例标识及窗口类型，不传剪贴板数据。**升级前请先从托盘退出旧版。**

### 从 DataShare 升级

首次改名升级需要手动安装 SyncWave。检测到旧版身份或单实例锁，且新目录尚无身份时，会直接沿用原来的 `datashare` 数据目录（macOS 为 `DataShare`），不复制私钥、不清空配对和历史。已配置的接收路径不变；尚未指定路径时，若只有旧的 `~/DataShare/received`，也会继续使用。新安装默认使用下表中的 SyncWave 目录。

新旧版本使用相同的设备发现服务和传输协议，可以互相同步。运行期的 `SYNCWAVE_HOME`、`SYNCWAVE_PORT`、`SYNCWAVE_NAME`、`SYNCWAVE_MULTI_INSTANCE`、`SYNCWAVE_NO_MDNS` 和 `SYNCWAVE_TAILSCALE_CLI` 优先于对应的 `DATASHARE_` 旧变量。发布签名和 E2E 开关只读取新名称。

## 在线更新

在托盘或设置窗口选择 **检查更新**。只有主动检查时才访问 GitHub Releases，无定时检查。检查会发送常规 HTTPS 请求，不上传剪贴板、配对列表或设备身份。系统需要提供 `curl`。

1. 验证内置发布公钥签署的更新清单，仅提示更高的正式版本。确认后下载当前平台的安装包，校验大小和 SHA-256；取消或校验失败不会运行安装程序。
2. 再次确认后，Linux 系统安装版通过 `pkexec` 请求授权调用 `dpkg`，成功后可选择重启；Windows 安装版启动安装器并退出；macOS 打开 DMG 并退出，由你拖放替换。Windows 便携版、Linux 非标准路径或缺少安装工具时只提供已校验文件的位置，需手动安装。安装前请等待传输结束。
3. 首次安装或从没有可信更新源的旧版升级时，需要手动安装一次绑定仓库及公钥的发行版。源码构建默认不信任任何更新服务器，不会猜测仓库或自动接受新密钥。构建、签名和发布步骤见[发布指南](docs/RELEASING.md)。

## 构建

需要 Rust 1.89+ 和对应系统的原生工具链。所有命令从仓库根目录执行：

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
src-tauri/target/release/syncwave --settings
```

- **Linux**：Debian / Ubuntu 安装 `sudo apt install build-essential pkg-config libgtk-3-dev xdg-utils curl ca-certificates`。运行时需要 GTK 3、会话 D-Bus 和支持 StatusNotifierItem 的桌面托盘（GNOME 可使用 AppIndicator / KStatusNotifierItem 扩展）。仅托盘模式不初始化 GTK，首次开窗再加载图形界面。Wayland 需要合成器支持 data-control，否则尝试 X11。
- **Windows**：Visual Studio Build Tools 的 C++ 桌面工具、Windows SDK、Rust MSVC 工具链。可直接运行 `src-tauri\target\release\syncwave.exe`，打安装包另需 NSIS 3。
- **macOS**：Xcode Command Line Tools。建议运行打包后的 `.app`，按提示允许本地网络、通知和文件访问。打包脚本默认生成当前架构，未提供开发者证书时只做本地 ad-hoc 签名，不等同于公证。

### 本机打包

```sh
scripts/package-linux.sh       # Debian / Ubuntu → dist/*.deb
scripts/package-macos.sh       # macOS → dist/SyncWave.app 和 dist/*.dmg
```

```powershell
# Windows PowerShell → dist/SyncWave_portable.exe、dist/SyncWave_*_x64-setup.exe
.\scripts\package-windows.ps1
```

Windows 安装器按当前用户安装到 `%LOCALAPPDATA%\SyncWave`，支持 `/S` 静默安装。未签名的安装包首次运行可能触发 SmartScreen。可选 SSH 构建需自行设置 `WIN_HOST`，提前核验主机指纹，可设置 `SSH_KEY`。`scripts/build-windows.sh` 只构建；`scripts/deploy-windows.sh` 会停止目标应用并修改自启和防火墙，仅供管理员在确认无传输后显式授权使用，不属于在线更新流程。

GitHub Actions 的 `build` 工作流使用三种系统分别测试、构建和打包；可手动触发，推送匹配版本的 `vX.Y.Z` 标签时验证产物、签名并创建待审核的 Release 草稿。跨平台 `cargo check` 只能检查类型，不能替代对相应系统的窗口、托盘、权限和安装包进行实机验证。

图标唯一源为 `scripts/logo.svg`。运行 `scripts/generate-icons.py`（需 `rsvg-convert` 和 Python Pillow）生成内嵌 PNG、ICO、ICNS 和 `design/logo-1024.png`。手工安装 Linux 版还可运行 `scripts/install-linux-icon.sh` 更新系统主题缓存（需 sudo）。

## 配置与网络

| 平台 | 用户数据目录 |
|---|---|
| Linux | `~/.local/share/syncwave/` |
| Windows | `%APPDATA%\syncwave\` |
| macOS | `~/Library/Application Support/SyncWave/` |

目录内含 `identity.json`、`peers.json`、`settings.json`、`history/` 和 `syncwave.log`。接收目录默认为用户主目录下的 `SyncWave/received`，可通过 `receive_dir` 修改。历史和接收文件是本地明文，请保护用户数据目录。

- **接收目录**默认上限 **5 GB**（1 GB 按 1024³ 字节计）。在「设置 → 文件接收 → 容量上限」输入正整数并保存，对新下载立即生效。Linux 点击当前容量或铅笔图标进入编辑，按 Enter 或点对勾保存。`receive_limit_gb` 限制整个目录，包含子目录和已有文件，下载前检查并为并行批次预留空间。超过上限不删除已有文件，可移出旧文件或调高上限后重试。已开始的传输不受调整影响。
- **历史缓存**按 50 条、256 MiB 双重上限自动裁剪，统计索引、长文本、原图和缩略图。修改 `history_limit_mb` 后重启生效。单张图片自动接收上限为 100 MiB，且不能超过历史缓存上限。日志 `syncwave.log` 达到 2 MiB 后重新写入。
- 默认 TCP `41830`，mDNS 使用 UDP `5353`。防火墙应只对所需网络放行。跨网络可启用 Tailscale：通过 `tailscale status --json` 枚举在线节点再做 TCP 身份探测，不依赖组播转发。
- 优先直连 `peers.json` 的 `last_addrs`，重连失败时指数退避。平时只常驻 mDNS 注册；打开设置立即发现，窗口存活期间每 12 秒请求一轮，关闭后取消。重连失败也会触发发现，退避拉满后每 10 分钟最多一轮。
- 心跳 `heartbeat_secs` 默认 30 秒，范围 5~300 秒，超时为 `2 × 周期 + 15 秒`。剪贴板没有可用原生通知源时才使用 `poll_interval_ms` 兜底。
- 图片和文件宣告最多缓存 64 条、24 小时；目录变化、源文件移动、过期或历史清理可能使拉取失败。传输使用 512 KiB 分块、SHA-256 校验及 `TransferAck` / `ClipCancel` 回执。
- 内容指纹抑制写回后的重复广播。较早的图片传输完成时，若已复制其他内容，只保留图片历史，不覆盖当前剪贴板。

### 安全与兼容

首次启动生成 Ed25519 身份密钥，配对通过双方确认 PIN 和 SPAKE2 完成，保存对端可信公钥。会话使用临时 X25519 ECDH 和 HKDF-SHA256 派生双向密钥。双方都支持时用 AES-256-GCM，否则回退 ChaCha20-Poly1305。控制帧和二进制帧区分 AAD，收发计数器独立。原生迁移未更改线上协议或握手签名材料。

## 联调与性能

Linux 原生冒烟测试（先构建 Release，需要 Xvfb、xauth、x11-utils、xclip、dbus-daemon、python3-dbus、python3-gi）：

```sh
xvfb-run -a dbus-run-session -- /usr/bin/python3 scripts/test-linux-native.py src-tauri/target/release/syncwave
```

```sh
cd src-tauri
# 在两个终端分别执行，显式允许多实例
SYNCWAVE_MULTI_INSTANCE=1 SYNCWAVE_HOME=/tmp/ds-a SYNCWAVE_PORT=41830 SYNCWAVE_NAME=A cargo run -- --settings
SYNCWAVE_MULTI_INSTANCE=1 SYNCWAVE_HOME=/tmp/ds-b SYNCWAVE_PORT=41831 SYNCWAVE_NAME=B cargo run -- --settings

cargo build --example e2e_clip
timeout 8 target/debug/examples/e2e_clip set-text hello
target/debug/examples/e2e_clip get
cargo test --release --offline perf_ -- --ignored --nocapture --test-threads=1
```

多实例共用系统剪贴板，文件路径改写可能产生额外回声；请用两台机器验证真实同步。`SYNCWAVE_NO_MDNS=1` 可隔离测试 Tailscale。仅在 `--features e2e` 构建并开启多实例模式时，`SYNCWAVE_E2E_INITIATE=1` 和 `SYNCWAVE_E2E_AUTOPAIR=1` 才能分别自动发起和自动确认配对。**仅限隔离测试环境，严禁分发此类构建。**多实例模式不修改系统自启动项。

Release 使用 `opt-level=3`、LTO、单代码生成单元、`panic=abort` 和符号剥离。不要为了减小体积改用 `z`，这会显著降低传输吞吐。旧版构建缓存不会自动清除，如需回收可进入 `src-tauri/` 执行 `cargo clean`（下次全量重编译）。

## 代码入口

- `src-tauri/src/lib.rs`：单实例、生命周期与 Tokio 运行时。
- `src-tauri/src/native/`：原生窗口、系统托盘、通知、登录项和主线程事件投递。
- `src-tauri/src/commands.rs`：三端共用的历史、设备列表、设置与配对操作。
- `src-tauri/src/core.rs`、`state.rs`：同步、重连和传输状态。
- `src-tauri/src/clipboard/`、`net/`：平台剪贴板后端、协议、会话与文件传输。
- `src-tauri/src/update.rs`、`scripts/release.py`：客户端更新与发布清单签名。

## 许可证

项目原创代码和图标采用 [MIT 许可证](LICENSE)。[第三方许可、署名和源码下载地址](THIRD-PARTY-NOTICES.txt) 随安装包分发，Windows 便携版将项目和第三方许可嵌入 RCDATA 资源 102、103。再分发时请遵守对应许可证，详见[发布指南](docs/RELEASING.md)。
