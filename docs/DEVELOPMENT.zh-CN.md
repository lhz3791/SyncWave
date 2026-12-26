# SyncWave · 使用与开发细节

[回到首页](../README.zh-CN.md) · [发布指南](RELEASING.md)

## 从 DataShare 升级

首次改名升级需要手动安装 SyncWave。检测到旧版身份或单实例锁，且新目录尚无身份时，会直接沿用原来的 `datashare` 数据目录（macOS 为 `DataShare`），不复制私钥、不清空配对和历史。已配置的接收路径不变；尚未指定路径时，若只有旧的 `~/DataShare/received`，也会继续使用。新安装默认使用下表中的 SyncWave 目录。

新旧版本使用相同的设备发现服务和传输协议，可以互相同步。运行期的 `SYNCWAVE_HOME`、`SYNCWAVE_PORT`、`SYNCWAVE_NAME`、`SYNCWAVE_MULTI_INSTANCE`、`SYNCWAVE_NO_MDNS` 和 `SYNCWAVE_TAILSCALE_CLI` 优先于对应的 `DATASHARE_` 旧变量。发布签名和 E2E 开关只读取新名称。

## 构建和联调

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

- **接收目录**默认上限 **5 GB**（1 GB 按 1024³ 字节计）。退出 SyncWave 后，在数据目录下的 `settings.json` 中修改 `receive_limit_gb`，重新启动后生效。该字段需为正整数，缺失或无效时使用默认值 5。上限适用于整个目录，包含子目录和已有文件，下载前检查并为并行批次预留空间。超过上限不删除已有文件，可移出旧文件或调高上限后重试。
- **历史缓存**按 50 条、256 MiB 双重上限自动裁剪，统计索引、长文本、原图和缩略图。修改 `history_limit_mb` 后重启生效。单张图片自动接收上限为 100 MiB，且不能超过历史缓存上限。日志 `syncwave.log` 达到 2 MiB 后重新写入。
- 默认 TCP `41830`，mDNS 使用 UDP `5353`。防火墙应只对所需网络放行。跨网络可启用 Tailscale：通过 `tailscale status --json` 枚举在线节点再做 TCP 身份探测，不依赖组播转发。
- 优先直连 `peers.json` 的 `last_addrs`，重连失败时指数退避。平时只常驻 mDNS 注册；展开完整托盘菜单后立即发现，展开期间每 12 秒请求一轮，收起后取消。重连失败也会触发发现，退避拉满后每 10 分钟最多一轮。
- 心跳 `heartbeat_secs` 默认 30 秒，范围 5~300 秒，超时为 `2 × 周期 + 15 秒`。剪贴板没有可用原生通知源时才使用 `poll_interval_ms` 兜底。
- 图片和文件宣告最多缓存 64 条、24 小时；目录变化、源文件移动、过期或历史清理可能使拉取失败。传输使用 512 KiB 分块、SHA-256 校验及 `TransferAck` / `ClipCancel` 回执。
- 内容指纹抑制写回后的重复广播。较早的图片传输完成时，若已复制其他内容，只保留图片历史，不覆盖当前剪贴板。

### 安全与兼容

首次启动生成 Ed25519 身份密钥，配对通过双方确认 PIN 和 SPAKE2 完成，保存对端可信公钥。会话使用临时 X25519 ECDH 和 HKDF-SHA256 派生双向密钥。双方都支持时用 AES-256-GCM，否则回退 ChaCha20-Poly1305。控制帧和二进制帧区分 AAD，收发计数器独立。原生迁移未更改线上协议或握手签名材料。

## 联调与性能

Linux 原生冒烟测试（先构建 Release，需要 Xvfb、xauth、x11-utils、xclip、xdotool、dbus-daemon、python3-dbus、python3-gi）：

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
