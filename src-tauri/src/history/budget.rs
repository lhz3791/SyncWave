//! 历史配额只覆盖本应用的索引和 blob，不能删除用户的源文件或接收目录。
use super::*;

pub(super) struct Stored {
    pub item: Arc<HistoryItem>,
    pub bytes: u64,
}

impl HistoryStore {
    pub(crate) fn limit_bytes(&self) -> u64 {
        self.limit
    }

    // 每条记录只在载入、写入或替换时计量一次；JSON 字符转义也占空间。
    pub(super) fn measure(&self, item: &HistoryItem) -> u64 {
        let mut bytes = serde_json::to_vec(item).map_or(u64::MAX, |v| v.len() as u64);
        for name in item
            .payload
            .blob_files()
            .into_iter()
            .filter(|s| !s.is_empty())
        {
            if let Ok(meta) = self.blob_path(&name).metadata() {
                bytes = bytes.saturating_add(meta.len());
            }
        }
        bytes
    }

    pub(super) fn remove_blob(&self, name: &str) {
        if Path::new(name).file_name().is_some_and(|s| s == name) {
            let _ = std::fs::remove_file(self.blob_path(name));
        }
    }

    pub(super) fn prune(&self, items: &mut Vec<Stored>) -> bool {
        let before = items.len();
        let mut used = 2u64; // JSON 数组括号
        let mut count = 0;
        items.retain(|entry| {
            let next = used
                .saturating_add(entry.bytes)
                .saturating_add(u64::from(count != 0));
            if count < MAX_ITEMS && next <= self.limit {
                used = next;
                count += 1;
                true
            } else {
                for name in entry.item.payload.blob_files() {
                    self.remove_blob(&name);
                }
                false
            }
        });
        before != items.len()
    }

    // 仅在启动时处理崩溃遗留的、由本程序命名的文件，不触碰未知文件。
    pub(super) fn clean_orphans(&self) -> AppResult<()> {
        let live: std::collections::HashSet<_> = self
            .list()
            .iter()
            .flat_map(|item| item.payload.blob_files())
            .collect();
        for entry in std::fs::read_dir(self.blob_dir())? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let id = name
                .strip_suffix(".thumb.png")
                .or_else(|| name.strip_suffix(".png"))
                .or_else(|| name.strip_suffix(".txt"));
            if id.is_some_and(|s| uuid::Uuid::parse_str(s).is_ok()) && !live.contains(&name) {
                self.remove_blob(&name);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> HistoryPayload {
        HistoryPayload::Text {
            text: text.into(),
            html: None,
            blob: None,
            truncated: false,
        }
    }

    #[test]
    fn limit_prunes_blobs_on_replace_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load_with_limit(dir.path(), 1600).unwrap();
        let mut old = new_item("local", "1", "test", text("old"));
        let name = store.write_text_blob(&old.id, &"x".repeat(900)).unwrap();
        if let HistoryPayload::Text { blob, .. } = &mut old.payload {
            *blob = Some(name.clone());
        }
        store.push(old).unwrap();
        let new = new_item("local", "1", "test", text("new"));
        let id = new.id.clone();
        store.push(new).unwrap();
        assert_eq!(store.list().len(), 2);
        assert!(store.replace(&id, text(&"z".repeat(750))));
        assert_eq!(store.list().len(), 1);
        assert!(!store.blob_path(&name).exists());
        let orphan = store
            .write_text_blob(&uuid::Uuid::new_v4().to_string(), "lost")
            .unwrap();
        std::fs::write(store.blob_path("other.txt"), b"keep").unwrap();
        let loaded = HistoryStore::load_with_limit(dir.path(), 500).unwrap();
        assert!(loaded.list().is_empty());
        assert!(!loaded.blob_path(&orphan).exists());
        assert!(loaded.blob_path("other.txt").exists());
    }
}
