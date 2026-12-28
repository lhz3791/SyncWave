<div align="center">
  <img src="src-tauri/icons/128x128.png" width="84" height="84" alt="SyncWave 同频" />
  <h1>SyncWave · 同频</h1>
  <p><strong>一处复制，处处粘贴。</strong><br />跨设备同步文本与截图，需要文件时再下载。</p>
  <p><a href="./README.md">English</a> · <strong>简体中文</strong></p>
  <p>
    <a href="https://github.com/lhz3791/SyncWave/releases/latest"><img src="https://img.shields.io/github/v/release/lhz3791/SyncWave?style=flat-square&color=525252&label=Release" alt="最新版本" /></a>
    <a href="https://github.com/lhz3791/SyncWave/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/lhz3791/SyncWave/build.yml?branch=main&style=flat-square&label=CI" alt="持续集成" /></a>
    <img src="https://img.shields.io/badge/Platform-Linux%20%7C%20Windows%20%7C%20macOS-525252?style=flat-square" alt="支持平台" />
    <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-525252?style=flat-square" alt="MIT 许可证" /></a>
  </p>
  <p>
    <a href="#下载安装">下载安装</a> · <a href="#快速上手">快速上手</a> ·
    <a href="#核心特性">核心特性</a> · <a href="#在线更新">在线更新</a> · <a href="#快捷键">快捷键</a> ·
    <a href="#从源码构建">从源码构建</a>
  </p>
</div>

<p align="center">
  <img src="design/preview-light-zh-CN.png" width="344" alt="Linux 浅色面板，悬停在记录上显示更多操作" />
  <img src="design/preview-dark-zh-CN.png" width="345" alt="Windows 深色面板，云朵图标标记待下载的文件" />
  <br />
  <sub>Linux 浅色界面 · Windows 深色界面（在 Wine 中截取）</sub>
</p>

在笔记本上截一张图，在台式机的聊天窗口直接粘贴。复制文件或文件夹后，点击接收端的云朵图标才会开始下载。下载完成前，请保持发送端在线。

SyncWave 常驻系统托盘。配对后的电脑通过局域网或 Tailscale 直接传输，无需注册 SyncWave 账号或搭建服务器。同步引擎基于 Rust 和 Tokio，Windows、Linux 和 macOS 分别使用 Win32、GTK 3 和 AppKit 原生界面。

## 下载安装

**[v0.1.7 · Windows 和 Linux](https://github.com/lhz3791/SyncWave/releases/tag/v0.1.7)** · [更新记录](./CHANGELOG.md)

点击下表中的文件名即可下载。Linux 用户请在下载目录执行对应命令。

| 平台 | 安装包 | 安装方式 |
| --- | --- | --- |
| Debian / Ubuntu · x64 | [`syncwave_0.1.7_amd64.deb`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/syncwave_0.1.7_amd64.deb) | `sudo apt install ./syncwave_0.1.7_amd64.deb` |
| Fedora · x64 | [`syncwave-0.1.7-1.x86_64.rpm`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/syncwave-0.1.7-1.x86_64.rpm) | `sudo dnf install ./syncwave-0.1.7-1.x86_64.rpm` |
| Windows 10 / 11 · x64 | [`SyncWave_0.1.7_x64-setup.exe`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/SyncWave_0.1.7_x64-setup.exe) | 双击安装，仅对当前用户生效 |
| Windows 便携版 · x64 | [`SyncWave_portable.exe`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.7/SyncWave_portable.exe) | 直接运行 |
| macOS · Apple Silicon · v0.1.3 | [`SyncWave_0.1.3_arm64.dmg`](https://github.com/lhz3791/SyncWave/releases/download/v0.1.3/SyncWave_0.1.3_arm64.dmg) | 将 SyncWave 拖入「应用程序」 |

Linux 需要 GTK 3、会话 D-Bus 和支持 StatusNotifierItem 的系统托盘。GNOME 用户可启用 AppIndicator 扩展。Wayland 剪贴板依赖合成器支持 data-control，否则会尝试 X11。每次启动时，SyncWave 根据系统语言选择界面语言。中文系统使用简体中文，其他情况默认使用英文。

> 请对照对应版本的 `SHA256SUMS` 校验文件。更新清单有独立签名。RPM 未做 GPG 签名，Windows 未做 Authenticode 签名。macOS 沿用 [v0.1.3](https://github.com/lhz3791/SyncWave/releases/tag/v0.1.3) 的安装包，应用使用临时签名，未经公证。

## 快速上手

1. 在两台电脑上启动 SyncWave，点击托盘图标展开紧凑面板（使用 Ubuntu AppIndicators 时请双击）。两台电脑应在同一局域网，或都已连接 Tailscale 并开启相应的发现选项。
2. 点击设备栏右侧带信号波纹的电脑图标查找设备。悬停在图标上查看电脑名称，点击目标电脑的图标并选择配对。核对两边显示的 6 位 PIN，完全一致再确认。
3. 开启 **自动同步**。复制文本或截图后，在另一台电脑上直接粘贴。传文件时，在接收端的托盘菜单中点击文件记录，下载完成后粘贴到目标目录。

**托盘图标** — 右键菜单仅含 **退出**。使用 Ubuntu AppIndicators 时，左键单击也会显示 **退出**，双击或点击鼠标中键可打开紧凑面板。

**移动面板** — 在 Windows 和 Linux 上，按住搜索框上方的灰色短横线即可拖动。点击右侧的「全部」，可按文本、链接、图片或文件筛选历史。

**外观** — 面板默认跟随系统的浅色或深色设置。在 GNOME 中切换外观时，已打开的面板会同步更新。

**接收目录** — 点击菜单左下角的文件夹图标打开目录，悬停可查看完整路径。

**再次复制** — 点击菜单中已保存在本机的记录即可复制并收起菜单。右侧云朵表示尚未下载，点击云朵或该行即可下载并复制。鼠标移到内容上时，云朵会换成 **⋯**。点击 **⋯** 可查看时间和来源、重新同步、打开已下载文件所在的目录或删除记录。

**设备栏** — 亮色代表在线，灰色代表离线。点击最左侧的本机图标修改名称。两端均使用 v0.1.2 或更高版本时，已连接的设备会立即显示新名称，离线设备会在下次连接时更新。已有历史保留复制时的来源名称。

**从 DataShare 升级？** 请先从托盘退出旧版，再安装 SyncWave。检测到旧版身份或实例锁、且新目录还没有身份时，程序会沿用原来的数据目录，保留接收路径、配对和历史。[迁移说明](./docs/DEVELOPMENT.zh-CN.md#从-datashare-升级)

## 核心特性

| 复制的内容 | 另一台电脑上会发生什么 |
| --- | --- |
| 文本、链接、路径字符串 | 可直接粘贴。复制路径不会授予读取对应文件的权限。 |
| 截图、图片内容 | 自动接收不超过 100 MiB 的原图。传输期间若有新的复制操作，旧图只进入历史。 |
| 文件、文件夹，包括从文件管理器复制的图片文件 | 点击后才下载。接收目录默认上限 5 GiB，超限时拒绝新下载，不删除已有文件。 |

**连续复制文件** — 从 v0.1.7 起，SyncWave 通过文件内容的 SHA-256 摘要判断是否重复。同名、同大小的文件只要内容不同就会同步。仅改名或修改时间戳不会触发再次同步。发送端需要完整读取文件，大文件和文件夹可能稍晚才会出现在接收端。

**隐私与历史** — 只配对可信设备。传输过程加密，但本地历史和接收文件没有额外加密。**暂停同步仍会记录本机历史**，如需停止记录，请从托盘退出。历史最多 50 条，缓存默认上限 256 MiB。[安全说明](./SECURITY.md)

### 在线更新

打开托盘面板时，SyncWave 会静默检查更新。版本号旁出现圆点时，点击版本号即可升级。安装前会验证更新清单的 Ed25519 签名、安装包大小和 SHA-256。

- **Windows 安装版** — 从 v0.1.6 起，安装器会等待 SyncWave 退出并释放文件，完成安装后自动重新打开应用。如果等待超时，请从托盘退出旧版后点击「重试」。
- **Linux 系统安装** — 授权安装后，下次启动时使用新版。
- **Windows 便携版和非标准 Linux 安装** — 程序会打开已校验的安装包所在目录，请手动替换或安装。

## 快捷键

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl+V` / `⌘V` | 在目标应用中粘贴 |
| `Ctrl+F` | 在 Linux 和 Windows 的菜单中搜索内容摘要和设备名 |
| `Enter` | 在搜索框中复制第一条结果，仅当内容已在本机时生效 |
| `Esc` | 在 Linux 和 Windows 上依次清空搜索、恢复全部分类、收起菜单 |

## 从源码构建

<details>
<summary><strong>运行依赖、编译与三平台打包</strong></summary>

使用 Rust 1.92+ 和对应平台的原生工具链，在仓库根目录执行命令。`src-tauri/` 仅沿用旧目录名，不依赖 Tauri。

- **Linux**：需要 GTK 3 开发包、C 编译器和 pkg-config。Ubuntu 可执行 `sudo apt install build-essential pkg-config libgtk-3-dev xdg-utils curl ca-certificates`。构建 RPM 需 `rpmbuild`（Ubuntu 安装 `rpm`，Fedora 安装 `rpm-build`）。
- **Windows**：Rust MSVC、Visual Studio C++ Build Tools、Windows SDK 和 NSIS 3。
- **macOS**：Xcode Command Line Tools。打包脚本默认生成当前架构的应用。

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
# --settings 和 --history 都展开同一菜单，后者聚焦搜索框
src-tauri/target/release/syncwave --history

# Linux：deb（默认）、rpm 或 all（两种包）
scripts/package-linux.sh all
scripts/test-linux-packages.sh  # 另需 rpm2cpio、cpio 和 dpkg-deb

# macOS
scripts/package-macos.sh
```

```powershell
# Windows
.\scripts\package-windows.ps1
```

打包产物位于 `dist/`。源码构建默认不信任任何更新服务器。[发布与签名](./docs/RELEASING.md) · [参与贡献](./CONTRIBUTING.md)

</details>

<details>
<summary><strong>网络、存储与兼容性</strong></summary>

- 局域网通过 mDNS（UDP 5353）发现设备，默认使用 TCP 41830 连接。请仅对可信网络放行。跨网络发现需要两台电脑均可运行 Tailscale CLI。重连优先直连上次成功的地址。
- 双方确认 PIN 后建立配对。会话使用 X25519 和 HKDF，支持 AES-256-GCM 与 ChaCha20-Poly1305。传输完成后校验 SHA-256。
- 新安装的数据目录分别为 `~/.local/share/syncwave/`、`%APPDATA%\syncwave\`、`~/Library/Application Support/SyncWave/`。请保护其中的 `identity.json`、`peers.json`、设置和历史。默认接收目录为 `~/SyncWave/received`。
- 调整接收上限时，先退出 SyncWave，修改数据目录下 `settings.json` 中的 `receive_limit_gb`，再重新启动。填入正整数，单位为 GiB（1024³ 字节），默认值为 5。历史缓存由 `history_limit_mb` 单独控制。删除历史不会删除已下载的文件。

[详细配置、联调、性能测试与代码入口](./docs/DEVELOPMENT.zh-CN.md)

</details>

## 开源协议

SyncWave 原创代码和图标采用 [MIT 许可证](./LICENSE)。随包分发的依赖见[第三方许可、署名和源码获取说明](./THIRD-PARTY-NOTICES.txt)。
