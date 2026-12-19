//! 用户主动检查 GitHub Releases。只信任构建时固定的仓库、发布公钥及本平台文件名。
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
            "SyncWave 更新".into(),
            "更新任务正在进行中".into(),
        ));
        return;
    };
    let core = core.clone();
    tokio::spawn(async move {
        let _permit = permit;
        if let Err(message) = run(&core).await {
            prompt(&core, &format!("更新未完成 · v{CURRENT}"), message, None).await;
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
            return Err("更新仓库配置无效。".into());
        }
        let key = STANDARD
            .decode(public_key)
            .ok()
            .and_then(|bytes| VerifyingKey::try_from(bytes.as_slice()).ok())
            .filter(|key| !key.is_weak())
            .ok_or("发布公钥配置无效。")?;
        Ok(Self { repository, key })
    }

    fn verify(&self, bytes: &[u8], current: &str) -> Result<Option<Manifest>> {
        let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| "更新清单格式错误。")?;
        let signature = STANDARD
            .decode(envelope.signature)
            .ok()
            .and_then(|s| Signature::from_slice(&s).ok())
            .ok_or("签名格式错误。")?;
        self.key
            .verify_strict(envelope.signed.as_bytes(), &signature)
            .map_err(|_| "更新清单签名验证失败，已拒绝更新。")?;
        let manifest: Manifest =
            serde_json::from_str(&envelope.signed).map_err(|_| "更新清单无效。")?;
        if manifest.schema != 1 || manifest.repository != self.repository {
            return Err("更新来源或清单版本不匹配。".into());
        }
        let version = Version::parse(&manifest.version).map_err(|_| "更新版本号无效。")?;
        if !version.pre.is_empty() || !version.build.is_empty() {
            return Err("仅接受正式版本。".into());
        }
        let current = Version::parse(current).map_err(|_| "当前版本号无效。")?;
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
            _ => Err("此平台暂不支持在线更新。".into()),
        }
    }

    fn target(os: &str, arch: &str, portable: bool) -> Result<Self> {
        match (os, arch) {
            ("windows", "x86_64") if portable => Ok(Self::Portable),
            ("windows", "x86_64") => Ok(Self::Windows),
            ("macos", "aarch64") => Ok(Self::Dmg("arm64")),
            ("macos", "x86_64") => Ok(Self::Dmg("x86_64")),
            _ => Err("此平台暂不支持在线更新。".into()),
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
            return Err("安装包大小或摘要无效。".into());
        }
        Ok(())
    }

    // 用户可能长时间停留在安装确认框。交给系统安装器之前再从磁盘读回核验。
    async fn verify_file(&self, path: &Path) -> Result<()> {
        let meta = tokio::fs::symlink_metadata(path)
            .await
            .map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() != self.size {
            return Err("安装包已改变。".into());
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
            return Err("安装包长度或 SHA-256 校验失败，已丢弃。".into());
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
    let curl = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("找不到系统目录。")?)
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
        .map_err(|e| format!("无法启动系统 curl，请检查是否已安装：{e}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or("无法读取下载结果。")?
        .take(limit + 1);
    let mut total = 0;
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = stdout
            .read(&mut buf)
            .await
            .map_err(|_| "读取更新数据失败。")?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limit {
            return Err("更新数据超出大小限制。".into());
        }
        destination
            .write_all(&buf[..n])
            .await
            .map_err(|e| format!("写入更新文件失败：{e}"))?;
        progress(total);
    }
    let status = child.wait().await.map_err(|_| "下载进程异常。")?;
    if !status.success() {
        return Err(match status.code() {
            Some(22) => "未找到可用的发布文件，请检查仓库是否已发布正式版本。".into(),
            Some(28) => "连接 GitHub 超时，请稍后重试。".into(),
            Some(60) => "HTTPS 证书验证失败，已停止更新。".into(),
            _ => format!("从 GitHub 下载失败（curl {status}），请检查网络后重试。"),
        });
    }
    destination.flush().await.map_err(|e| e.to_string())
}

async fn run(core: &Core) -> Result<()> {
    let source = match (option_env!("SYNCWAVE_UPDATE_REPO"), option_env!("SYNCWAVE_UPDATE_PUBLIC_KEY")) {
        (Some(repo), Some(key)) if !repo.is_empty() && !key.is_empty() => Source::new(repo, key)?,
        _ => return Err("此构建未配置可信更新源。请从项目 Releases 手动更新，或按发布文档配置仓库和公钥后重新构建。".into()),
    };
    let base = format!("https://github.com/{}/releases", source.repository);
    let checking = format!("正在检查更新 · v{CURRENT}");
    core.emit(Event::Status(Page::Settings, checking.clone()));
    core.emit(Event::Notice("SyncWave 更新".into(), checking));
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
            "已是最新版本",
            format!("SyncWave v{CURRENT} · 未发现更高的正式版本。"),
            None,
        )
        .await;
        return Ok(());
    };
    let exe = std::env::current_exe().map_err(|_| "无法确定程序路径。")?;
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
    let asset = manifest
        .files
        .get(&name)
        .ok_or("新版本尚未提供当前系统和架构的安装包。")?;
    asset.validate()?;
    let message = format!("当前版本：v{CURRENT}\n来源：github.com/{}\n{name} · {}\n\n是否下载？校验通过后会再次询问是否安装。", source.repository, human_size(asset.size));
    if !prompt(
        core,
        &format!("发现新版本 v{version}"),
        message,
        Some("下载更新"),
    )
    .await
    {
        return Ok(());
    }

    let cache = dirs::cache_dir()
        .ok_or("无法定位缓存目录。")?
        .join("syncwave/updates");
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let tmp = tempfile::NamedTempFile::new_in(&cache).map_err(|e| e.to_string())?;
    let (file, path) = tmp.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    core.emit(Event::Notice(
        "正在下载更新".into(),
        format!("v{version} · {}", human_size(asset.size)),
    ));
    let url = format!("{base}/download/v{version}/{name}");
    let mut reported = 0;
    core.emit(Event::Status(Page::Settings, "正在下载更新…".into()));
    fetch(&url, asset.size, &mut file, 180, |n| {
        let pct = n * 100 / asset.size;
        if pct >= reported + 5 {
            reported = pct;
            core.emit(Event::Status(
                Page::Settings,
                format!("正在下载 v{version} · {pct}%"),
            ));
        }
    })
    .await?;
    core.emit(Event::Status(Page::Settings, "正在校验安装包…".into()));
    file.sync_all().await.map_err(|e| e.to_string())?;
    drop(file);
    asset.verify_file(&path).await?;
    let dest = cache.join(name);
    path.persist(&dest)
        .map_err(|e| format!("保存安装包失败：{e}"))?;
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
    let title = format!("v{version} 已通过签名与文件校验");
    let manual = match package {
        Package::Portable => Some("退出 SyncWave 后，用下载的程序替换旧的便携版。"),
        Package::Deb(_) | Package::Rpm(_)
            if exe != Path::new("/usr/bin/syncwave")
                || !Path::new("/usr/bin/pkexec").is_file()
                || !Path::new(package.linux_installer()[0]).is_file() =>
        {
            Some("请使用系统软件安装器打开此安装包，安装后从系统菜单启动新版本。")
        }
        _ => None,
    };
    if let Some(hint) = manual {
        let message = format!("{hint}\n\n{}\n\n是否打开安装包所在文件夹？", dest.display());
        if prompt(core, &title, message, Some("打开文件夹")).await {
            open::that_detached(dest.parent().ok_or("找不到下载目录。")?)
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let question = match package {
        Package::Deb(_) => "是否通过系统授权安装 Debian 包？安装成功后可选择重启 SyncWave。",
        Package::Rpm(_) => "是否通过系统授权升级 RPM 包？安装成功后可选择重启 SyncWave。",
        Package::Dmg(_) => {
            "是否打开磁盘映像并退出 SyncWave？请将新版拖入「应用程序」替换旧版后重新打开。"
        }
        _ => "是否启动安装程序并退出 SyncWave？完成安装后重新打开即可。",
    };
    if !prompt(
        core,
        &title,
        format!("{question}\n\n{}", dest.display()),
        Some("继续安装"),
    )
    .await
    {
        return Ok(());
    }
    asset.verify_file(dest).await?;
    if core.transfers_active() {
        return Err("正在传输文件或图片，请在传输完成后重试。".into());
    }
    match package {
        Package::Deb(_) | Package::Rpm(_) => {
            core.emit(Event::Status(Page::Settings, "正在等待系统安装…".into()));
            let status = Command::new("/usr/bin/pkexec")
                .args(package.linux_installer())
                .arg(dest)
                .status()
                .await
                .map_err(|e| format!("启动安装器失败：{e}"))?;
            if !status.success() {
                return Err(format!(
                    "安装已取消或失败（{status}）。当前程序仍在运行。\n{}",
                    dest.display()
                ));
            }
            let _ = std::fs::remove_file(dest);
            #[cfg(target_os = "linux")]
            if prompt(
                core,
                "安装成功",
                format!("v{version} 已安装，是否立即重启 SyncWave？"),
                Some("立即重启"),
            )
            .await
            {
                use std::os::unix::process::CommandExt;
                if core.transfers_active() {
                    return Err("传输进行中，请稍后手动重启。".into());
                }
                let e = std::process::Command::new(exe).arg("--settings").exec();
                return Err(format!("无法重启，请手动启动新版本：{e}"));
            }
        }
        Package::Windows => {
            std::process::Command::new(dest)
                .spawn()
                .map_err(|e| format!("无法打开安装器：{e}"))?;
            core.emit(Event::Quit);
        }
        Package::Dmg(_) => {
            let status = Command::new("/usr/bin/open")
                .arg(dest)
                .status()
                .await
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("无法打开磁盘映像。".into());
            }
            core.emit(Event::Quit);
        }
        Package::Portable => unreachable!(),
    }
    Ok(())
}
