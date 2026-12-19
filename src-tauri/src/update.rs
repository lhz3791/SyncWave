//! 用户主动检查 GitHub Releases。只信任构建时固定的仓库、发布公钥及本平台文件名。
use crate::i18n::tr;
use crate::{
    history::human_size,
    identity::hex_encode,
    native::{Event, Page},
    state::Core,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path, process::Stdio, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{oneshot, Semaphore},
};

#[cfg(test)]
mod tests;

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
static SLOT: Semaphore = Semaphore::const_new(1);
type Result<T> = std::result::Result<T, String>;

pub(crate) struct Prompt {
    pub title: String,
    pub message: String,
    pub accept: Option<&'static str>,
    pub reply: oneshot::Sender<bool>,
}

async fn prompt(core: &Core, title: &str, message: String, accept: Option<&'static str>) -> bool {
    let (reply, answer) = oneshot::channel();
    core.emit(Event::UpdatePrompt(Prompt {
        title: title.into(),
        message,
        accept,
        reply,
    }));
    answer.await.unwrap_or(false)
}

pub(crate) fn check(core: &Arc<Core>) {
    let Ok(permit) = SLOT.try_acquire() else {
        core.emit(Event::Notice(
            tr("SyncWave 更新", "SyncWave Update").into(),
            tr("更新任务正在进行中", "An update is already in progress.").into(),
        ));
        return;
    };
    let core = core.clone();
    tokio::spawn(async move {
        let _permit = permit;
        if let Err(message) = run(&core).await {
            prompt(
                &core,
                &tr_format!("更新未完成 · v{CURRENT}", "Update failed · v{CURRENT}"),
                message,
                None,
            )
            .await;
        }
        core.emit(Event::Status(Page::Settings, String::new()));
    });
}

#[derive(Deserialize)]
struct Envelope {
    signed: String,
    signature: String,
}

#[derive(Deserialize)]
struct Manifest {
    schema: u32,
    repository: String,
    version: String,
    files: HashMap<String, Asset>,
}

#[derive(Deserialize)]
struct Asset {
    size: u64,
    sha256: String,
}

struct Source<'a> {
    repository: &'a str,
    key: VerifyingKey,
}

impl<'a> Source<'a> {
    fn new(repository: &'a str, public_key: &str) -> Result<Self> {
        let parts: Vec<_> = repository.split('/').collect();
        if parts.len() != 2
            || parts.iter().any(|p| {
                p.is_empty()
                    || *p == "."
                    || *p == ".."
                    || !p
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
        {
            return Err(tr("更新仓库配置无效。", "Invalid update repository.").into());
        }
        let key = STANDARD
            .decode(public_key)
            .ok()
            .and_then(|bytes| VerifyingKey::try_from(bytes.as_slice()).ok())
            .filter(|key| !key.is_weak())
            .ok_or(tr("发布公钥配置无效。", "Invalid release public key."))?;
        Ok(Self { repository, key })
    }

    fn verify(&self, bytes: &[u8], current: &str) -> Result<Option<Manifest>> {
        let envelope: Envelope = serde_json::from_slice(bytes)
            .map_err(|_| tr("更新清单格式错误。", "Invalid update manifest format."))?;
        let signature = STANDARD
            .decode(envelope.signature)
            .ok()
            .and_then(|s| Signature::from_slice(&s).ok())
            .ok_or(tr("签名格式错误。", "Invalid signature format."))?;
        self.key
            .verify_strict(envelope.signed.as_bytes(), &signature)
            .map_err(|_| {
                tr(
                    "更新清单签名验证失败，已拒绝更新。",
                    "Manifest signature verification failed. Update rejected.",
                )
            })?;
        let manifest: Manifest = serde_json::from_str(&envelope.signed)
            .map_err(|_| tr("更新清单无效。", "Invalid update manifest."))?;
        if manifest.schema != 1 || manifest.repository != self.repository {
            return Err(tr(
                "更新来源或清单版本不匹配。",
                "Unexpected update source or manifest version.",
            )
            .into());
        }
        let version = Version::parse(&manifest.version)
            .map_err(|_| tr("更新版本号无效。", "Invalid release version."))?;
        if !version.pre.is_empty() || !version.build.is_empty() {
            return Err(tr("仅接受正式版本。", "Only stable releases are supported.").into());
        }
        let current = Version::parse(current)
            .map_err(|_| tr("当前版本号无效。", "Invalid installed version."))?;
        Ok(version.cmp_precedence(&current).is_gt().then_some(manifest))
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Package {
    Deb(&'static str),
    Rpm(&'static str),
    Windows,
    Portable,
    Dmg(&'static str),
}

// 发行版可能同时安装两套工具（例如在 Ubuntu 上打 RPM）。此时看程序归属，
// 而不是根据 rpm 命令是否存在猜测。仅在用户检查到新版本时执行。
async fn uses_rpm() -> bool {
    if !Path::new("/usr/bin/rpm").is_file() {
        return false;
    }
    if !Path::new("/usr/bin/dpkg").is_file() {
        return true;
    }
    Command::new("/usr/bin/rpm")
        .args(["-qf", "/usr/bin/syncwave", "--qf", "%{NAME}"])
        .output()
        .await
        .is_ok_and(|out| out.status.success() && out.stdout == b"syncwave")
}

impl Package {
    fn linux(arch: &str, rpm: bool) -> Result<Self> {
        match (arch, rpm) {
            ("x86_64", false) => Ok(Self::Deb("amd64")),
            ("aarch64", false) => Ok(Self::Deb("arm64")),
            ("x86_64", true) => Ok(Self::Rpm("x86_64")),
            ("aarch64", true) => Ok(Self::Rpm("aarch64")),
            _ => Err(tr(
                "此平台暂不支持在线更新。",
                "Updates are not available on this platform.",
            )
            .into()),
        }
    }

    fn target(os: &str, arch: &str, portable: bool) -> Result<Self> {
        match (os, arch) {
            ("windows", "x86_64") if portable => Ok(Self::Portable),
            ("windows", "x86_64") => Ok(Self::Windows),
            ("macos", "aarch64") => Ok(Self::Dmg("arm64")),
            ("macos", "x86_64") => Ok(Self::Dmg("x86_64")),
            _ => Err(tr(
                "此平台暂不支持在线更新。",
                "Updates are not available on this platform.",
            )
            .into()),
        }
    }

    fn linux_installer(&self) -> &'static [&'static str] {
        match self {
            Self::Deb(_) => &["/usr/bin/dpkg", "--refuse-downgrade", "--install"],
            Self::Rpm(_) => &["/usr/bin/rpm", "--upgrade"],
            _ => unreachable!(),
        }
    }

    fn filename(&self, version: &str) -> String {
        match self {
            Self::Deb(arch) => format!("syncwave_{version}_{arch}.deb"),
            Self::Rpm(arch) => format!("syncwave-{version}-1.{arch}.rpm"),
            Self::Windows => format!("SyncWave_{version}_x64-setup.exe"),
            Self::Portable => "SyncWave_portable.exe".into(),
            Self::Dmg(arch) => format!("SyncWave_{version}_{arch}.dmg"),
        }
    }
}

impl Asset {
    fn validate(&self) -> Result<()> {
        if !(1..=MAX_PACKAGE).contains(&self.size)
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(tr(
                "安装包大小或摘要无效。",
                "Invalid package size or checksum.",
            )
            .into());
        }
        Ok(())
    }

    // 用户可能长时间停留在安装确认框。交给系统安装器之前再从磁盘读回核验。
    async fn verify_file(&self, path: &Path) -> Result<()> {
        let meta = tokio::fs::symlink_metadata(path)
            .await
            .map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() != self.size {
            return Err(tr("安装包已改变。", "The package has changed.").into());
        }
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|e| e.to_string())?;
        let mut reader = file.take(self.size + 1);
        let mut hash = Sha256::new();
        let mut buf = vec![0; 64 * 1024];
        let mut size = 0;
        loop {
            let n = reader.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            size += n as u64;
            hash.update(&buf[..n]);
        }
        self.verify(size, hash)
    }

    fn verify(&self, size: u64, hash: Sha256) -> Result<()> {
        if size != self.size || !hex_encode(&hash.finalize()).eq_ignore_ascii_case(&self.sha256) {
            return Err(tr(
                "安装包长度或 SHA-256 校验失败，已丢弃。",
                "Package size or SHA-256 did not match. Installation blocked.",
            )
            .into());
        }
        Ok(())
    }
}

// 只在手动更新时调用系统 curl。禁用用户配置和非 HTTPS 重定向，不经 shell；
// 即便系统 curl 较旧、不限制分块响应，读取端也只允许 limit + 1 字节。
async fn fetch(
    url: &str,
    limit: u64,
    destination: &mut (impl tokio::io::AsyncWrite + Unpin),
    timeout_secs: u32,
    mut progress: impl FnMut(u64),
) -> Result<()> {
    #[cfg(windows)]
    let curl = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").ok_or(tr("找不到系统目录。", "System folder not found."))?,
    )
    .join("System32/curl.exe");
    #[cfg(not(windows))]
    let curl = "/usr/bin/curl";
    let mut cmd = Command::new(curl);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = cmd
        .args([
            "-q",
            "--silent",
            "--fail",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "5",
            "--connect-timeout",
            "10",
            "--max-time",
        ])
        .arg(timeout_secs.to_string())
        .arg("--max-filesize")
        .arg(limit.to_string())
        .arg("--url")
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            tr_format!(
                "无法启动系统 curl，请检查是否已安装：{e}",
                "Could not start curl. Check that it is installed: {e}"
            )
        })?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or(tr("无法读取下载结果。", "Cannot read the download."))?
        .take(limit + 1);
    let mut total = 0;
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = stdout
            .read(&mut buf)
            .await
            .map_err(|_| tr("读取更新数据失败。", "Cannot read update data."))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limit {
            return Err(tr("更新数据超出大小限制。", "Update exceeds the size limit.").into());
        }
        destination.write_all(&buf[..n]).await.map_err(|e| {
            tr_format!("写入更新文件失败：{e}", "Cannot write the update file: {e}")
        })?;
        progress(total);
    }
    let status = child.wait().await.map_err(|_| {
        tr(
            "下载进程异常。",
            "The download process stopped unexpectedly.",
        )
    })?;
    if !status.success() {
        return Err(match status.code() {
            Some(22) => tr(
                "未找到可用的发布文件，请检查仓库是否已发布正式版本。",
                "No release file found. Check that a stable version is published.",
            )
            .into(),
            Some(28) => tr(
                "连接 GitHub 超时，请稍后重试。",
                "GitHub connection timed out. Try again later.",
            )
            .into(),
            Some(60) => tr(
                "HTTPS 证书验证失败，已停止更新。",
                "HTTPS certificate verification failed. Update stopped.",
            )
            .into(),
            _ => tr_format!(
                "从 GitHub 下载失败（curl {status}），请检查网络后重试。",
                "GitHub download failed (curl {status}). Check your network and retry."
            ),
        });
    }
    destination.flush().await.map_err(|e| e.to_string())
}

async fn run(core: &Core) -> Result<()> {
    let source = match (option_env!("SYNCWAVE_UPDATE_REPO"), option_env!("SYNCWAVE_UPDATE_PUBLIC_KEY")) {
        (Some(repo), Some(key)) if !repo.is_empty() && !key.is_empty() => Source::new(repo, key)?,
        _ => return Err(tr("此构建未配置可信更新源。请从项目 Releases 手动更新，或按发布文档配置仓库和公钥后重新构建。", "No trusted update source is configured. Download a release manually or rebuild with a repository and public key.").into()),
    };
    let base = format!("https://github.com/{}/releases", source.repository);
    let checking = tr_format!(
        "正在检查更新 · v{CURRENT}",
        "Checking for updates · v{CURRENT}"
    );
    core.emit(Event::Status(Page::Settings, checking.clone()));
    core.emit(Event::Notice(
        tr("SyncWave 更新", "SyncWave Update").into(),
        checking,
    ));
    let mut bytes = Vec::new();
    fetch(
        &format!("{base}/latest/download/update.json"),
        MAX_MANIFEST,
        &mut bytes,
        25,
        |_| {},
    )
    .await?;
    let Some(manifest) = source.verify(&bytes, CURRENT)? else {
        prompt(
            core,
            tr("已是最新版本", "Up to date"),
            tr_format!(
                "SyncWave v{CURRENT} · 未发现更高的正式版本。",
                "SyncWave v{CURRENT} · No newer stable release is available."
            ),
            None,
        )
        .await;
        return Ok(());
    };
    let exe = std::env::current_exe().map_err(|_| {
        tr(
            "无法确定程序路径。",
            "Cannot locate the current executable.",
        )
    })?;
    let portable = std::env::var_os("LOCALAPPDATA").is_none_or(|root| {
        let installed = Path::new(&root).join("SyncWave").join("syncwave.exe");
        !installed.as_os_str().eq_ignore_ascii_case(exe.as_os_str())
    });
    let package = if cfg!(target_os = "linux") {
        Package::linux(std::env::consts::ARCH, uses_rpm().await)?
    } else {
        Package::target(std::env::consts::OS, std::env::consts::ARCH, portable)?
    };
    let version = manifest.version;
    let name = package.filename(&version);
    let asset = manifest.files.get(&name).ok_or(tr(
        "新版本尚未提供当前系统和架构的安装包。",
        "No package is available for this system and architecture.",
    ))?;
    asset.validate()?;
    let message = tr_format!("当前版本：v{CURRENT}\n来源：github.com/{}\n{name} · {}\n\n是否下载？校验通过后会再次询问是否安装。", "Installed: v{CURRENT}\nSource: github.com/{}\n{name} · {}\n\nDownload now? You will be asked before installation.", source.repository, human_size(asset.size));
    if !prompt(
        core,
        &tr_format!("发现新版本 v{version}", "Update available: v{version}"),
        message,
        Some(tr("下载更新", "Download update")),
    )
    .await
    {
        return Ok(());
    }

    let cache = dirs::cache_dir()
        .ok_or(tr("无法定位缓存目录。", "Cache directory not found."))?
        .join("syncwave/updates");
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let tmp = tempfile::NamedTempFile::new_in(&cache).map_err(|e| e.to_string())?;
    let (file, path) = tmp.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    core.emit(Event::Notice(
        tr("正在下载更新", "Downloading update").into(),
        format!("v{version} · {}", human_size(asset.size)),
    ));
    let url = format!("{base}/download/v{version}/{name}");
    let mut reported = 0;
    core.emit(Event::Status(
        Page::Settings,
        tr("正在下载更新…", "Downloading update…").into(),
    ));
    fetch(&url, asset.size, &mut file, 180, |n| {
        let pct = n * 100 / asset.size;
        if pct >= reported + 5 {
            reported = pct;
            core.emit(Event::Status(
                Page::Settings,
                tr_format!(
                    "正在下载 v{version} · {pct}%",
                    "Downloading v{version} · {pct}%"
                ),
            ));
        }
    })
    .await?;
    core.emit(Event::Status(
        Page::Settings,
        tr("正在校验安装包…", "Verifying package…").into(),
    ));
    file.sync_all().await.map_err(|e| e.to_string())?;
    drop(file);
    asset.verify_file(&path).await?;
    let dest = cache.join(name);
    path.persist(&dest)
        .map_err(|e| tr_format!("保存安装包失败：{e}", "Cannot save the package: {e}"))?;
    install(core, &package, &exe, &dest, &version, asset).await
}

async fn install(
    core: &Core,
    package: &Package,
    exe: &Path,
    dest: &Path,
    version: &str,
    asset: &Asset,
) -> Result<()> {
    let title = tr_format!(
        "v{version} 已通过签名与文件校验",
        "Signature and package verified · v{version}"
    );
    let manual = match package {
        Package::Portable => Some(tr("退出 SyncWave 后，用下载的程序替换旧的便携版。", "Quit SyncWave and replace the portable executable with the downloaded file.")),
        Package::Deb(_) | Package::Rpm(_)
            if exe != Path::new("/usr/bin/syncwave")
                || !Path::new("/usr/bin/pkexec").is_file()
                || !Path::new(package.linux_installer()[0]).is_file() =>
        {
            Some(tr("请使用系统软件安装器打开此安装包，安装后从系统菜单启动新版本。", "Open the package in your system installer, then start the new version from the applications menu."))
        }
        _ => None,
    };
    if let Some(hint) = manual {
        let message = tr_format!(
            "{hint}\n\n{}\n\n是否打开安装包所在文件夹？",
            "{hint}\n\n{}\n\nOpen the containing folder?",
            dest.display()
        );
        if prompt(core, &title, message, Some(tr("打开文件夹", "Open folder"))).await {
            open::that_detached(
                dest.parent()
                    .ok_or(tr("找不到下载目录。", "Download folder not found."))?,
            )
            .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let question = match package {
        Package::Deb(_) => tr("是否通过系统授权安装 Debian 包？安装成功后可选择重启 SyncWave。", "Authorize installation of the Debian package? You can restart SyncWave after installation."),
        Package::Rpm(_) => tr("是否通过系统授权升级 RPM 包？安装成功后可选择重启 SyncWave。", "Authorize the RPM upgrade? You can restart SyncWave after installation."),
        Package::Dmg(_) => {
            tr("是否打开磁盘映像并退出 SyncWave？请将新版拖入「应用程序」替换旧版后重新打开。", "Open the disk image and quit SyncWave? Drag the new app into Applications to replace the old one, then reopen it.")
        }
        _ => tr("是否启动安装程序并退出 SyncWave？完成安装后重新打开即可。", "Start the installer and quit SyncWave? Reopen the app after installation."),
    };
    if !prompt(
        core,
        &title,
        format!("{question}\n\n{}", dest.display()),
        Some(tr("继续安装", "Install")),
    )
    .await
    {
        return Ok(());
    }
    asset.verify_file(dest).await?;
    if core.transfers_active() {
        return Err(tr(
            "正在传输文件或图片，请在传输完成后重试。",
            "A transfer is in progress. Try again when it finishes.",
        )
        .into());
    }
    match package {
        Package::Deb(_) | Package::Rpm(_) => {
            core.emit(Event::Status(
                Page::Settings,
                tr("正在等待系统安装…", "Waiting for the installer…").into(),
            ));
            let status = Command::new("/usr/bin/pkexec")
                .args(package.linux_installer())
                .arg(dest)
                .status()
                .await
                .map_err(|e| {
                    tr_format!("启动安装器失败：{e}", "Failed to start the installer: {e}")
                })?;
            if !status.success() {
                return Err(tr_format!(
                    "安装已取消或失败（{status}）。当前程序仍在运行。\n{}",
                    "Installation cancelled or failed ({status}). SyncWave is still running.\n{}",
                    dest.display()
                ));
            }
            let _ = std::fs::remove_file(dest);
            #[cfg(target_os = "linux")]
            if prompt(
                core,
                tr("安装成功", "Installation complete"),
                tr_format!(
                    "v{version} 已安装，是否立即重启 SyncWave？",
                    "v{version} is installed. Restart SyncWave now?"
                ),
                Some(tr("立即重启", "Restart now")),
            )
            .await
            {
                use std::os::unix::process::CommandExt;
                if core.transfers_active() {
                    return Err(tr(
                        "传输进行中，请稍后手动重启。",
                        "Transfer in progress. Restart manually when it finishes.",
                    )
                    .into());
                }
                let e = std::process::Command::new(exe).arg("--settings").exec();
                return Err(tr_format!(
                    "无法重启，请手动启动新版本：{e}",
                    "Could not restart. Launch the new version manually: {e}"
                ));
            }
        }
        Package::Windows => {
            std::process::Command::new(dest)
                .spawn()
                .map_err(|e| tr_format!("无法打开安装器：{e}", "Cannot open the installer: {e}"))?;
            core.emit(Event::Quit);
        }
        Package::Dmg(_) => {
            let status = Command::new("/usr/bin/open")
                .arg(dest)
                .status()
                .await
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(tr("无法打开磁盘映像。", "Cannot open the disk image.").into());
            }
            core.emit(Event::Quit);
        }
        Package::Portable => unreachable!(),
    }
    Ok(())
}
