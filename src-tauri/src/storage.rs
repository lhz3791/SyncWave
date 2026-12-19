//! 接收目录属于用户，永远不按配额删除其中的文件。只在用户请求下载时检查。
use crate::error::{AppError, AppResult};
use crate::history::human_size;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) fn mib(n: u64) -> u64 {
    n.max(1).saturating_mul(1024 * 1024)
}

/// 不跟随目录中的符号链接，不跨入它们指向的其他目录。读取失败时拒绝下载。
fn used_bytes(root: &Path, limit: u64) -> std::io::Result<u64> {
    std::fs::create_dir_all(root)?;
    let mut pending = vec![root.to_owned()];
    let mut total = 0u64;
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if meta.is_dir() {
                pending.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
                if total > limit {
                    return Ok(total);
                }
            }
        }
    }
    Ok(total)
}

#[derive(Default, Clone)]
pub(crate) struct ReceiveQuota(Arc<Mutex<u64>>);

pub(crate) struct Reservation {
    pub root: PathBuf,
    quota: ReceiveQuota,
    bytes: u64,
}

impl ReceiveQuota {
    pub async fn reserve(&self, root: PathBuf, limit: u64, bytes: u64) -> AppResult<Reservation> {
        let quota = self.clone();
        tokio::task::spawn_blocking(move || {
            // 先串行检查再预留，避免多个并行下载同时看到同一份可用空间。
            // 尚未完成的下载按完整批次保守预留，结束后以实际文件为准。
            let mut reserved = quota.0.lock().unwrap();
            let needed = bytes.saturating_add(*reserved);
            if needed > limit || used_bytes(&root, limit - needed)? > limit - needed {
                return Err(AppError::Other(tr_format!(
                    "接收目录空间不足（上限 {}，本次 {}），请移出旧文件后重试", "Download limit exceeded (limit: {}, requested: {}). Move existing files and retry.",
                    human_size(limit),
                    human_size(bytes)
                )));
            }
            *reserved = needed;
            drop(reserved);
            Ok(Reservation { root, quota, bytes })
        })
        .await
        .map_err(|e| AppError::Other(tr_format!("检查接收目录失败：{e}", "Cannot inspect the download folder: {e}")))?
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        *self.quota.0.lock().unwrap() -= self.bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn counts_subdirectories_and_reserves_concurrent_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        std::fs::create_dir(root.join("old")).unwrap();
        let existing = root.join("old/file");
        std::fs::write(&existing, b"keep").unwrap();
        let quota = ReceiveQuota::default();
        assert!(quota.reserve(root.clone(), 10, 7).await.is_err());
        let first = quota.reserve(root.clone(), 10, 6).await.unwrap();
        assert!(quota.reserve(root.clone(), 10, 1).await.is_err());
        drop(first);
        assert!(quota.reserve(root, 10, 6).await.is_ok());
        assert_eq!(std::fs::read(existing).unwrap(), b"keep");
    }
}
