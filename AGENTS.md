# SyncWave 开发指引

这是 Rust + Tokio 的原生桌面应用。`src-tauri/` 是旧目录名，不依赖 Tauri、Node 或 WebView。仓库根目录下运行：

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
```

- 平台与运行依赖见 [中文说明](README.zh-CN.md)。更新首页时同步维护 `README.md`（英文）和 `README.zh-CN.md`（简体中文）。平台 UI 在 `src-tauri/src/native/`，业务操作共用 `commands.rs`。托盘主面板合并历史、设备和设置，右键菜单仅保留退出。打开面板时静默检查更新，点击带绿点的版本号升级。用户可见文字使用 `i18n::tr` 或 `tr_format!` 提供中英文，切勿翻译用户数据或协议标识。
- Linux 在首次开窗时才初始化 GTK；托盘走 GLib/GIO 的 StatusNotifierItem。冒烟测试需隔离 Xvfb、D-Bus、HOME、XDG 目录和剪贴板，见 `scripts/test-linux-native.py`。不要用真实身份、历史、加密密钥或设备地址写测试。
- 单实例使用用户级文件锁 + 回环 UDP。联调多实例需要 `SYNCWAVE_MULTI_INSTANCE=1`、独立的 `SYNCWAVE_HOME`、端口和剪贴板。
- 若 `git config --local --bool --get syncwave.installAfterBuild` 为 `true`，本机用户已授权在程序改动通过测试和 Release 构建后直接备份并覆盖安装到 `~/.local/bin/syncwave`，重启该路径下正在运行的本机实例并验证托盘，无需重复询问。未启用时不要自动安装或终止实例。不要部署到其他设备。
- 由 DataShare 改名为 SyncWave 后，旧版身份、配对和历史原地沿用。保留 `_datashare._tcp.local.` 与协议中的原有常量；它们是互操作标识而非展示名称。
- 不要修改已有会话的签名材料、消息格式和兼容性回退。心跳超时须大于两个心跳周期；发现仅按需触发，重连优先使用 `last_addrs`。
- 文本和图片自动同步，文件按需下载。较晚完成的图片不能覆盖更新的剪贴板。接收目录超额时拒绝新下载，绝不删除用户文件。历史缓存另受 50 条和容量双重限制。
- Release 保持 `opt-level=3`。性能基准应使用 `cargo test --release --locked --manifest-path src-tauri/Cargo.toml perf_ -- --ignored --nocapture --test-threads=1`。
- 图标唯一源 `scripts/logo.svg`；运行 `scripts/generate-icons.py`，提交生成的 PNG/ICO/ICNS。Linux 系统主题更新是独立、需管理员权限的步骤。
- Linux 执行 `scripts/package-linux.sh all && scripts/test-linux-packages.sh` 同时生成并检查 DEB、RPM。单独构建可传 `deb` 或 `rpm`。
- 在线更新使用独立的发布公钥，不使用设备密钥。更改文件名、平台、版本号或发布脚本时，同步检查 `src-tauri/src/update.rs` 和 `scripts/release.py`，按 [发布指南](docs/RELEASING.md) 测试签名互通。不要为了调试跳过验签。
- 本机 SSH 配置、内网信息和签名私钥只保存在仓库外。公开问题和日志中不得包含配对 PIN、剪贴板内容或 `identity.json`。
