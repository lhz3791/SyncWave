# 发布与在线更新

## 首次公开前

- 确认你有权发布代码和图标，确认 MIT 许可及版权署名。检查提交者姓名、邮箱、分支、标签和全部 Git 历史；清理工作树不会删除历史。旧仓库含私人信息时，在已检查、不含 `.git` 的源码副本中创建新仓库，不要推送旧分支或标签。**若发现真实密钥泄露，应先轮换或吊销。**
- 配置公开的安全报告渠道，启用 GitHub Private vulnerability reporting、Secret scanning、Push protection；保护默认分支和 `v*` 标签，为 `release` 环境设置审批和受保护的标签策略。不要让未审查的代码接触签名密钥。
- 审查 `Cargo.lock`、构建操作和供应链。用 `cargo audit` 检查已知公告。对每个分发目标用 `cargo metadata --locked --filter-platform <target> --format-version 1` 和许可证工具（如 cargo-about）核对依赖、版权、NOTICE 和再分发义务。第三方并非全部采用 MIT，例如 `option-ext` 采用 MPL-2.0。依赖、发布版本或平台变更时须复核并更新根目录 `THIRD-PARTY-NOTICES.txt` 中的许可证、署名与对应版本源码获取说明。各平台脚本将其随包分发，Windows 便携版也通过 `windows.rc` 内嵌。
- Linux 包使用维护者的 GitHub 隐私邮箱标识，项目反馈请通过 GitHub Issues，安全问题请按 SECURITY.md 私下报告。Windows 和 macOS 应分别配置平台签名和公证；务必在生成清单**之前**完成所有会修改文件的步骤。

## 配置签名（每个独立发行渠道只做一次）

在受信任的离线环境使用 Python 3.10+ 和 OpenSSL 3，私钥路径应在仓库之外。以下命令不访问 GitHub：

```sh
umask 077
mkdir -p "$HOME/.config/syncwave-release"
python3 scripts/release.py keygen "$HOME/.config/syncwave-release/signing.pem"
```

脚本拒绝覆盖已有私钥，只输出公钥。备份私钥并限制访问；不要将私钥、`identity.json`、测试用密钥或 `.env` 提交、上传为构建产物或粘贴到 Issue。发布密钥与用户设备身份完全独立。

| GitHub 设置 | 名称 | 内容 |
|---|---|---|
| 仓库 Actions **Variable** | `SYNCWAVE_UPDATE_PUBLIC_KEY` | 命令输出中等号后完整的 Base64 值（保留末尾 `=`），在构建阶段可读 |
| `release` 环境 **Secret** | `SYNCWAVE_UPDATE_PRIVATE_KEY` | `signing.pem` 的完整多行 PEM；只传给签名步骤，不传给编译、测试和 PR |

工作流从 `github.repository` 获得 `SYNCWAVE_UPDATE_REPO`。若需本地构建带更新能力的客户端，在构建前导出该变量（`owner/repository`，不含 URL、`.git` 或斜线后缀）和上述公钥。两者由 Rust `option_env!` 编译进程序，运行时改环境变量不会改变信任根。未设置时仍可构建、测试和手动安装，但托盘菜单不会请求更新清单，也不会显示更新绿点。远程 SSH 打包脚本不会转发本机的环境变量。

不要直接替换正式公钥或更改仓库名：现有客户端不会自动信任新密钥或新仓库。密钥丢失或疑似泄露时，停止发布并通过独立可信渠道通知用户手动安装重新绑定公钥的版本。

## 发布流程

1. 更新 `src-tauri/Cargo.toml` 的版本为正式版 `X.Y.Z`，同步 `Cargo.lock` 与 `CHANGELOG.md`。检查 CI、原生安装和从上一版升级，不得使用 `--features e2e`。在 Linux 单独运行签名互通测试：

   ```sh
   cargo test --locked --manifest-path src-tauri/Cargo.toml openssl_publisher -- --ignored
   ```

   在隔离的 Windows 测试账户中启动上一版安装版，分别用带 `/UPDATEPID=<旧进程号>` 和不带参数的安装器测试覆盖安装。旧进程退出前应保留原文件，退出后应完成替换并只启动一个新实例。另测持续占用时取消安装，确认旧文件未变且仍能启动。

2. Linux 打包机安装 `rpm`、`rpm2cpio`、`cpio`、`dpkg-dev` 后执行 `scripts/package-linux.sh all && scripts/test-linux-packages.sh`。正式清单必须包含 `syncwave_X.Y.Z_amd64.deb`、`syncwave-X.Y.Z-1.x86_64.rpm`、Windows 安装版和便携版。默认还须包含至少一个 macOS DMG。RPM 的 Release 固定为 `1`，需要修复时提升应用版本，切勿覆盖旧包。在 Fedora 上验证 `dnf install ./syncwave-X.Y.Z-1.x86_64.rpm`、`rpm -V syncwave`、托盘和窗口。清单签名不能替代发行版的 RPM GPG 签名。
3. 仅对经过审查的提交创建同名 `vX.Y.Z` 标签。推送标签会触发 `.github/workflows/build.yml`。工作流从本次任务的产物构建独立目录，拒绝缺包、未知文件、标签不一致或公私钥不匹配。签名失败不生成草稿。手动运行工作流只构建，不签名、不发布。

   若明确只发布 Windows 和 Linux，在推送前将仓库 Actions 变量 `SYNCWAVE_SKIP_MACOS_SHA` 设置为该提交的完整 SHA，工作流仅对这一提交跳过 macOS。签名时仍要求四个 x64 包齐全，并拒绝混入 DMG。工作流完成后删除该变量。发布说明和下载页应注明 macOS 可用的上一版。
4. `release` 环境审批后，工作流生成 `update.json` 和 `SHA256SUMS`，通过 GitHub CLI 创建 **Draft**。核对架构、版本、许可材料和发布说明；在干净目录下载文件，执行 `sha256sum -c SHA256SUMS`。检查三平台的托盘、设置、配对、剪贴板、文件传输、取消安装、安装权限以及旧配置保留情况。若需更换已签名产物，重新构建和签名，不能原地修改文件。
5. 审核通过后将草稿发布为正式版，并设为 Latest。客户端只从 `https://github.com/<owner>/<repo>/releases/latest/download/update.json` 获取清单，草稿和预发布版本不在渠道内。用上一版已绑定同一公钥的客户端实测。第一版需要手动安装。出现问题时用更高版本号发布修复，不要重用原标签或降级。

## 协议与边界

`update.json` 包含 `signed` 和 `signature`。签名为 Ed25519 对 `signed` 的原始 UTF-8 字节的签名（标准 Base64）；客户端先验签，再解析内部 JSON。内部字段为 `schema: 1`、`repository`、`version`、`files`，后者按文件名列出字节数和 SHA-256 十六进制摘要。客户端不接受清单指定的任意下载 URL 或安装命令，固定从同仓库的 `releases/download/vX.Y.Z/<本平台文件名>` 获取文件。仅接受比当前版本高的稳定版本。清单上限 64 KiB，安装包上限 128 MiB。下载到系统缓存目录的 `syncwave/updates`，校验通过才以最终文件名保存。安装器可能需要管理员授权，取消或失败后可手动清理缓存。

`SHA256SUMS` 方便人工核对下载完整性，不是独立的信任根。清单签名不等于 Windows Authenticode、macOS Developer ID、公证或首次安装来源认证，也不能保证第三方不会阻断更新。系统安装器执行后的失败按对应平台的包管理规则处理，不承诺自动回滚。
