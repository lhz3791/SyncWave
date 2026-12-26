// 应用配置与数据目录。
// SYNCWAVE_HOME 覆盖数据目录（多实例联调用）；SYNCWAVE_PORT / SYNCWAVE_NAME
// 覆盖端口与设备名（开发调试用）。
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::error::AppResult;

pub const DEFAULT_PORT: u16 = 41830;
pub const DEFAULT_POLL_MS: u64 = 300;
pub const DEFAULT_HISTORY_LIMIT_MB: u64 = 256;
const DEFAULT_RECEIVE_LIMIT_GB: u32 = 5;

// 手动填写的上限无效时，仅回退这一项，保留同步开关等其他设置。
fn read_receive_limit<'de, D: serde::Deserializer<'de>>(de: D) -> Result<u32, D::Error> {
    let value = serde_json::Value::deserialize(de)?;
    Ok(value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_RECEIVE_LIMIT_GB))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 设备显示名（默认取主机名）
    pub device_name: String,
    /// TCP 监听端口
    pub port: u16,
    /// 兜底轮询间隔（毫秒）。只在系统拿不到"剪贴板已变化"通知时才使用；
    /// 正常情况下 Wayland/X11/Windows 走原生事件，macOS 走 changeCount 监听。
    pub poll_interval_ms: u64,
    /// 收到的文件保存目录
    pub receive_dir: String,
    /// 历史索引、正文、图片和缩略图合计上限（MiB）。
    pub history_limit_mb: u64,
    /// 接收目录上限（GiB），超限拒绝下载，不清理用户文件。
    #[serde(deserialize_with = "read_receive_limit")]
    pub receive_limit_gb: u32,
    /// 开机自启
    pub autostart: bool,
    /// 同步总开关（暂停后仍保留连接，但不再捕获/应用）
    pub sync_enabled: bool,
    /// 跨网络发现：通过 Tailscale 枚举 + TCP 探测发现设备（mDNS 组播不会跨 tailnet）
    pub tailscale_discovery: bool,
    /// 收到内容（文本/图片/文件）时是否弹出系统通知；配对通知不受此开关控制
    pub notify_on_text: bool,
    /// 会话心跳周期（秒，5~300）。默认 30s：空闲时每条连接唯一的周期性活动。
    /// 调大会推迟「静默掉线」（WiFi 断/休眠）的发现与重连，调小更快发现但更吵。
    pub heartbeat_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_name: default_device_name(),
            port: DEFAULT_PORT,
            poll_interval_ms: DEFAULT_POLL_MS,
            receive_dir: default_receive_dir().to_string_lossy().into_owned(),
            history_limit_mb: DEFAULT_HISTORY_LIMIT_MB,
            receive_limit_gb: DEFAULT_RECEIVE_LIMIT_GB,
            autostart: false,
            sync_enabled: true,
            tailscale_discovery: true,
            notify_on_text: false,
            heartbeat_secs: 30,
        }
    }
}

// 老的启动脚本仍可使用原有变量。更新签名与 E2E 测试开关不走兼容路径。
pub(crate) fn runtime_var(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(format!("SYNCWAVE_{name}"))
        .or_else(|| std::env::var_os(format!("DATASHARE_{name}")))
}

pub fn default_device_name() -> String {
    if let Some(name) = runtime_var("NAME")
        .and_then(|s| s.into_string().ok())
        .filter(|s| !s.is_empty())
    {
        return name;
    }
    hostname().unwrap_or_else(|| crate::i18n::tr("我的设备", "My device").into())
}

fn hostname() -> Option<String> {
    // 不引入额外依赖：读 /etc/hostname 或环境变量
    if let Ok(h) = std::env::var("COMPUTERNAME") {
        if !h.is_empty() {
            return Some(h);
        }
    }
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
}

pub fn default_receive_dir() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    receive_dir_under(&home)
}

fn receive_dir_under(home: &Path) -> PathBuf {
    let current = home.join("SyncWave/received");
    let old = home.join("DataShare/received");
    if !current.exists() && old.is_dir() {
        old
    } else {
        current
    }
}

/// 系统默认数据目录（**忽略 SYNCWAVE_HOME**）：单实例锁等「全机器唯一」的资源放在这里，
/// 换个数据目录也绕不过去
pub fn system_data_dir() -> PathBuf {
    let base = dirs::data_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    profile_under(&base)
}

// 直接使用旧版目录而不是复制密钥、移动历史，避免新旧应用产生两份身份。
fn profile_under(base: &Path) -> PathBuf {
    let (new, old) = if cfg!(target_os = "macos") {
        ("SyncWave", "DataShare")
    } else {
        ("syncwave", "datashare")
    };
    let current = base.join(new);
    let legacy = base.join(old);
    if !current.join("identity.json").exists()
        && (legacy.join("identity.json").is_file() || legacy.join("instance.lock").is_file())
    {
        legacy
    } else {
        current
    }
}

/// 解析数据目录：SYNCWAVE_HOME 优先，否则用系统 appData
pub fn resolve_data_dir() -> PathBuf {
    if let Some(dir) = runtime_var("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    system_data_dir()
}

/// 多实例联调开关：SYNCWAVE_MULTI_INSTANCE=1 时允许同一台机器起多个实例
/// （单机模拟多设备，配合 SYNCWAVE_HOME / SYNCWAVE_PORT / SYNCWAVE_NAME）。
/// 默认关闭：一台电脑只允许一个实例。
pub fn multi_instance_enabled() -> bool {
    matches!(
        runtime_var("MULTI_INSTANCE")
            .as_deref()
            .and_then(|s| s.to_str()),
        Some("1" | "true")
    )
}

pub(crate) fn valid_device_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 32 && !name.chars().any(char::is_control)
}

/// 运行期配置容器：读写都加锁，支持菜单热更新
pub struct Config {
    pub data_dir: PathBuf,
    settings: RwLock<Settings>,
    device_name: tokio::sync::watch::Sender<String>,
}

impl Config {
    pub fn load(data_dir: &Path) -> AppResult<Self> {
        std::fs::create_dir_all(data_dir)?;
        let path = data_dir.join("settings.json");
        // 解析失败（含 Windows 记事本/PowerShell 写入的 UTF-8 BOM）时回退默认配置，
        // 避免一个坏文件直接让应用起不来
        let settings: Settings = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            match serde_json::from_str::<Settings>(raw.trim_start_matches('\u{feff}')) {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("settings.json 解析失败，使用默认配置: {e}");
                    Settings::default()
                }
            }
        } else {
            Settings::default()
        };
        // 环境变量覆盖（仅开发调试用）
        let mut settings = settings;
        if let Some(p) = runtime_var("PORT").and_then(|s| s.to_str()?.parse().ok()) {
            settings.port = p;
        }
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            device_name: tokio::sync::watch::channel(settings.device_name.clone()).0,
            settings: RwLock::new(settings),
        })
    }

    pub(crate) fn watch_device_name(&self) -> tokio::sync::watch::Receiver<String> {
        self.device_name.subscribe()
    }

    pub fn get(&self) -> Settings {
        self.settings.read().unwrap().clone()
    }

    pub fn update<F: FnOnce(&mut Settings)>(&self, f: F) -> AppResult<Settings> {
        let mut guard = self.settings.write().unwrap();
        let mut next = guard.clone();
        f(&mut next);
        self.persist(&next)?;
        // 只发布落盘成功的名称；同一把锁保证连续改名的顺序。
        if guard.device_name != next.device_name {
            self.device_name.send_replace(next.device_name.clone());
        }
        *guard = next.clone();
        Ok(next)
    }

    fn persist(&self, s: &Settings) -> AppResult<()> {
        let path = self.data_dir.join("settings.json");
        let tmp = self.data_dir.join("settings.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_language_preference_is_ignored_without_resetting_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for language in ["zh", "en", "fr", "system"] {
            let old = serde_json::json!({"language": language, "receive_limit_gb":9});
            std::fs::write(&path, old.to_string()).unwrap();
            let cfg = Config::load(dir.path()).unwrap();
            cfg.update(|s| s.sync_enabled = false).unwrap();
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert!(saved.get("language").is_none());
            assert_eq!(saved["receive_limit_gb"], 9);
        }
    }

    #[test]
    fn receive_limit_is_loaded_from_file_without_resetting_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, r#"{"sync_enabled":false}"#).unwrap();
        assert_eq!(Config::load(dir.path()).unwrap().get().receive_limit_gb, 5);
        for (value, expected) in [
            ("12", 12),
            ("0", 5),
            ("-1", 5),
            ("1.5", 5),
            ("4294967296", 5),
            (r#""12 GB""#, 5),
        ] {
            let raw = format!(r#"{{"sync_enabled":false,"receive_limit_gb":{value}}}"#);
            std::fs::write(&file, &raw).unwrap();
            let cfg = Config::load(dir.path()).unwrap().get();
            assert_eq!(cfg.receive_limit_gb, expected);
            assert!(!cfg.sync_enabled);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
        }
    }

    #[test]
    fn settings_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(dir.path()).unwrap();
        assert!(cfg.get().sync_enabled);
        cfg.update(|s| s.device_name = "测试机".into()).unwrap();
        drop(cfg);
        let cfg2 = Config::load(dir.path()).unwrap();
        assert_eq!(cfg2.get().device_name, "测试机");
    }

    #[test]
    fn fresh_and_existing_receive_directories() {
        let home = tempfile::tempdir().unwrap();
        let old = home.path().join("DataShare/received");
        let new = home.path().join("SyncWave/received");
        assert_eq!(receive_dir_under(home.path()), new);
        std::fs::create_dir_all(&old).unwrap();
        assert_eq!(receive_dir_under(home.path()), old);
        std::fs::create_dir_all(&new).unwrap();
        assert_eq!(receive_dir_under(home.path()), new);
    }

    #[test]
    fn legacy_identity_is_reused_in_place_unless_syncwave_already_has_one() {
        let base = tempfile::tempdir().unwrap();
        let new = profile_under(base.path());
        assert!(new.ends_with(if cfg!(target_os = "macos") {
            "SyncWave"
        } else {
            "syncwave"
        }));
        let old = base.path().join(if cfg!(target_os = "macos") {
            "DataShare"
        } else {
            "datashare"
        });
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("identity.json"), b"legacy").unwrap();
        assert_eq!(profile_under(base.path()), old);
        std::fs::create_dir(&new).unwrap();
        std::fs::write(new.join("identity.json"), b"current").unwrap();
        assert_eq!(profile_under(base.path()), new);
        assert_eq!(std::fs::read(old.join("identity.json")).unwrap(), b"legacy");
    }
}
