//! SyncWave — 原生桌面托盘 + Tokio 同步服务。
#[macro_use]
mod i18n;
pub mod clipboard;
mod commands;
pub mod config;
pub mod core;
pub mod discovery;
pub mod error;
pub mod history;
pub mod identity;
pub mod instance;
mod native;
pub mod net;
pub mod pairing;
pub mod peers;
pub mod state;
mod storage;
pub mod tailscale;
mod update;

use std::path::Path;
use std::sync::Arc;

const LOG_LIMIT: u64 = 2 * 1024 * 1024;
struct TeeLog {
    file: std::fs::File,
    size: u64,
}

impl std::io::Write for TeeLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        if self.size.saturating_add(buf.len() as u64) > LOG_LIMIT {
            self.file.set_len(0)?;
            self.size = 0;
        }
        if buf.len() as u64 <= LOG_LIMIT {
            self.file.write_all(buf)?;
            self.size += buf.len() as u64;
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        self.file.flush()
    }
}

fn init_log(dir: &Path) {
    let path = dir.join("syncwave.log");
    if path.metadata().is_ok_and(|m| m.len() > LOG_LIMIT) {
        let _ = std::fs::remove_file(&path);
    }
    let mut logger =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let size = file.metadata().map_or(0, |m| m.len());
        logger.target(env_logger::Target::Pipe(Box::new(TeeLog { file, size })));
    }
    logger.init();
}

pub fn run() {
    // GTK 面板没有 GL 控件。创建任何线程前关闭无用的 GPU 驱动探测，尊重用户覆盖。
    #[cfg(target_os = "linux")]
    if std::env::var_os("GDK_GL").is_none() {
        std::env::set_var("GDK_GL", "disable");
    }
    if let Err(error) = start() {
        log::error!("启动失败: {error}");
        eprintln!("SyncWave: {error}");
        std::process::exit(1);
    }
}

fn start() -> Result<(), Box<dyn std::error::Error>> {
    use native::Page;
    let page = if std::env::args_os().any(|a| a == "--history") {
        Some(Page::History)
    } else if std::env::args_os().any(|a| a == "--settings") {
        Some(Page::Settings)
    } else {
        None
    };
    let multi = config::multi_instance_enabled();
    if !multi {
        match instance::check_and_hold() {
            instance::State::AlreadyRunning => return Ok(instance::activate(page)?),
            instance::State::Unavailable(e) => return Err(e.into()),
            instance::State::Primary => {}
        }
    }
    let dir = config::resolve_data_dir();
    std::fs::create_dir_all(&dir)?;
    init_log(&dir);
    let cfg = Arc::new(config::Config::load(&dir)?);
    i18n::apply(cfg.get().language);
    let identity = Arc::new(identity::Identity::load_or_create(&dir)?);
    let peers = Arc::new(peers::PeerStore::load(&dir)?);
    if !multi {
        if let Err(e) = native::autostart::set(cfg.get().autostart) {
            log::warn!("同步开机自启失败: {e}");
        }
    }
    // 主线程只跑系统事件循环。enter 让原生控件回调也能投递 Tokio 任务。
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4)))
        .enable_all()
        .build()?;
    let _enter = rt.enter();
    let core = core::start(cfg, identity, peers)?;
    native::run(core, page)?;
    Ok(())
}
