// 文件锁决定唯一实例，回环数据报仅用于转发打开窗口的请求。进程退出自动释放锁。
//
// 作用域是「当前用户」：锁文件在用户数据目录下，多用户桌面各自一个实例属预期行为
// （各自剪贴板、各自端口）。
use crate::i18n::tr;
use crate::native::{Event, Page};
use crate::state::Core;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::{io, io::Write, net::Ipv4Addr, time::Duration};

use crate::config;

/// 锁句柄：进程存活期间一直持有（drop 即释放锁）
struct InstanceGuard(#[allow(dead_code)] File);

static GUARD: OnceLock<InstanceGuard> = OnceLock::new();

pub enum State {
    /// 本进程是唯一实例，锁已持有到进程结束
    Primary,
    /// 已有实例在运行
    AlreadyRunning,
    /// 锁文件不可用时不应启动第二份实例
    Unavailable(String),
}

enum AcquireError {
    Busy,
    Unavailable(String),
}

/// 锁文件路径：固定走系统用户数据目录，**忽略 SYNCWAVE_HOME**
pub fn lock_path() -> PathBuf {
    config::system_data_dir().join("instance.lock")
}

/// 检查并持有单实例锁
pub fn check_and_hold() -> State {
    match try_acquire(&lock_path()) {
        Ok(()) => State::Primary,
        Err(AcquireError::Busy) => State::AlreadyRunning,
        Err(AcquireError::Unavailable(e)) => State::Unavailable(e),
    }
}

fn try_acquire(path: &Path) -> Result<(), AcquireError> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| AcquireError::Unavailable(format!("{}: {e}", path.display())))?;
    match file.try_lock() {
        Ok(()) => {
            let _ = GUARD.set(InstanceGuard(file));
            Ok(())
        }
        Err(TryLockError::WouldBlock) => Err(AcquireError::Busy),
        Err(TryLockError::Error(e)) => Err(AcquireError::Unavailable(format!(
            "{}: {e}",
            path.display()
        ))),
    }
}

// 不接受任意参数、路径或剪贴板内容。每次启动换一个随机标识以排除过时请求。
pub(crate) fn listen(core: Arc<Core>) -> io::Result<()> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    socket.set_nonblocking(true)?;
    let socket = tokio::net::UdpSocket::from_std(socket)?;
    let token = uuid::Uuid::new_v4();
    let path = lock_path().with_extension("activation");
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.create(true).truncate(true).write(true).open(path)?;
    writeln!(file, "{} {token}", socket.local_addr()?.port())?;
    tokio::spawn(async move {
        let mut buf = [0; 64];
        while let Ok((len, from)) = socket.recv_from(&mut buf).await {
            if len != 17 || !from.ip().is_loopback() || &buf[..16] != token.as_bytes() {
                continue;
            }
            match buf[16] {
                1 => core.emit(Event::Open(Page::History)),
                2 => core.emit(Event::Open(Page::Settings)),
                0 => core.notify(tr("SyncWave 同频", "SyncWave"), tr("已在运行，可从系统托盘菜单操作", "Already running. Use the system tray menu.")),
                _ => continue,
            }
            let _ = socket.send_to(b"ok", from).await;
        }
    });
    Ok(())
}

pub(crate) fn activate(page: Option<Page>) -> io::Result<()> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    socket.set_read_timeout(Some(Duration::from_millis(150)))?;
    for _ in 0..12 {
        let info =
            std::fs::read_to_string(lock_path().with_extension("activation")).unwrap_or_default();
        let mut parts = info.split_whitespace();
        let port = parts.next().and_then(|p| p.parse::<u16>().ok());
        let token = parts.next().and_then(|t| uuid::Uuid::parse_str(t).ok());
        if let (Some(port), Some(token)) = (port, token) {
            let mut msg = token.as_bytes().to_vec();
            msg.push(match page {
                Some(Page::History) => 1,
                Some(Page::Settings) => 2,
                None => 0,
            });
            socket.connect((Ipv4Addr::LOCALHOST, port))?;
            let mut reply = [0; 2];
            if socket.send(&msg).is_ok() && socket.recv(&mut reply).is_ok() && &reply == b"ok" {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, tr("已有实例未应答", "The running instance did not respond")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_on_same_file_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance.lock");
        assert!(try_acquire(&path).is_ok());
        assert!(matches!(try_acquire(&path), Err(AcquireError::Busy)));
    }

    /// 锁路径必须走系统数据目录：SYNCWAVE_HOME 只是数据目录覆盖，不能绕开单实例
    #[test]
    fn lock_path_is_under_system_data_dir() {
        assert_eq!(lock_path(), config::system_data_dir().join("instance.lock"));
    }
}
