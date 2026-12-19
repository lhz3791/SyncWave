// 剪贴板历史：内存索引 + 落盘（index.json + blobs/）
// 大文本、图片落盘为 blob，文本预览内联；上限 50 条自动裁剪并清理孤儿 blob。
use crate::i18n::tr;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::error::AppResult;
use crate::peers::now_ms;

pub const MAX_ITEMS: usize = 50;
pub(crate) const INLINE_TEXT_LIMIT: usize = 64 * 1024;
const SUMMARY_CHARS: usize = 120;
// 列表图标约 32 CSS 像素，留出 3 倍缩放空间。
const THUMB_EDGE: u32 = 96;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HistoryPayload {
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        html: Option<String>,
        /// 文本超长时正文落盘的文件名
        #[serde(skip_serializing_if = "Option::is_none")]
        blob: Option<String>,
        truncated: bool,
    },
    Image {
        /// 待下载时为空字符串（只有元信息）
        blob: String,
        thumb: String,
        width: u32,
        height: u32,
        size: u64,
        /// true = 正在自动接收，或传输失败等待重试
        #[serde(default)]
        pending: bool,
    },
    Files {
        files: Vec<FileEntry>,
        /// 接收端本地目录（发送方向/待下载时为空）
        #[serde(skip_serializing_if = "Option::is_none")]
        local_dir: Option<String>,
        /// true = 只收到元信息，等本机按需拉取
        #[serde(default)]
        pending: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    /// 本机来源条目的绝对路径（接收方向为空）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryItem {
    pub id: String,
    pub ts_ms: u64,
    /// "local" 本机复制 | "in" 来自远端
    pub direction: String,
    pub origin_device_id: String,
    pub origin_device_name: String,
    #[serde(flatten)]
    pub payload: HistoryPayload,
}

impl HistoryItem {
    /// 该条目是否只收到元信息（内容还没拉取到本机）
    pub fn is_pending(&self) -> bool {
        match &self.payload {
            HistoryPayload::Text { .. } => false,
            HistoryPayload::Image { pending, .. } => *pending,
            HistoryPayload::Files { pending, .. } => *pending,
        }
    }

    pub fn summary(&self) -> String {
        match &self.payload {
            HistoryPayload::Text { text, .. } => text_summary(text),
            HistoryPayload::Image { width, height, size, .. } => {
                tr_format!("图片 {}×{} ({})", "Image {}×{} ({})", width, height, human_size(*size))
            }
            HistoryPayload::Files { files, .. } => {
                let total: u64 = files.iter().map(|f| f.size).sum();
                let n = files.len();
                let first = files.first().map(|f| f.name.clone()).unwrap_or_default();
                if n == 1 {
                    tr_format!("文件 {} ({})", "File: {} ({})", first, human_size(total))
                } else {
                    tr_format!("{} 个文件，共 {}（含 {}）", "{} files, {} (including {})", n, human_size(total), first)
                }
            }
        }
    }
}

/// 只为可见的前 120 个字符分配空间，长文本的正文由 blob 保留。
pub(crate) fn text_summary(text: &str) -> String {
    let mut chars = text.trim().chars().map(|c| match c {
        '\n' | '\r' => ' ',
        _ => c,
    });
    let mut preview: String = chars.by_ref().take(SUMMARY_CHARS).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}

mod budget;
use budget::Stored;

pub struct HistoryStore {
    dir: PathBuf,
    limit: u64,
    items: RwLock<Vec<Stored>>, // 新的在前，快照共享正文与文件清单
    persist_lock: Mutex<()>, // 对同一个 index.json.tmp 的写入必须串行
}

impl HistoryStore {
    pub fn load(data_dir: &Path) -> AppResult<Self> {
        Self::load_with_limit(data_dir, crate::storage::mib(crate::config::DEFAULT_HISTORY_LIMIT_MB))
    }

    pub(crate) fn load_with_limit(data_dir: &Path, limit: u64) -> AppResult<Self> {
        let dir = data_dir.join("history");
        std::fs::create_dir_all(dir.join("blobs"))?;
        let index = dir.join("index.json");
        let store = Self {
            dir,
            limit,
            items: RwLock::default(),
            persist_lock: Mutex::new(()),
        };
        let _ = std::fs::remove_file(store.dir.join("index.json.tmp"));
        if index.exists() {
            let raw = std::fs::read(&index)?;
            let Ok(items) = serde_json::from_slice::<Vec<Arc<HistoryItem>>>(&raw) else {
                log::warn!("历史索引无法解析，保留原有缓存文件");
                return Ok(store);
            };
            let mut guard = store.items.write().unwrap();
            guard.extend(items.into_iter().map(|item| Stored { bytes: store.measure(&item), item }));
            let changed = store.prune(&mut guard);
            drop(guard);
            if changed || raw.len() as u64 > limit {
                store.persist()?;
            }
        }
        store.clean_orphans()?;
        Ok(store)
    }

    pub fn blob_dir(&self) -> PathBuf {
        self.dir.join("blobs")
    }

    pub fn list(&self) -> Vec<Arc<HistoryItem>> {
        self.items.read().unwrap().iter().map(|e| e.item.clone()).collect()
    }

    /// 新增一条并落盘，不向调用方返回整份历史。
    pub fn push(&self, item: HistoryItem) -> AppResult<()> {
        let bytes = self.measure(&item);
        let mut guard = self.items.write().unwrap();
        guard.insert(0, Stored { bytes, item: Arc::new(item) });
        self.prune(&mut guard);
        drop(guard);
        self.persist()
    }

    /// 原地替换某条历史的载荷（待下载 → 已完成）
    pub fn replace(&self, id: &str, payload: HistoryPayload) -> bool {
        let mut guard = self.items.write().unwrap();
        let Some(slot) = guard.iter_mut().find(|e| e.item.id == id) else {
            return false;
        };
        let old = std::mem::replace(&mut Arc::make_mut(&mut slot.item).payload, payload);
        slot.bytes = self.measure(&slot.item);
        let keep = slot.item.payload.blob_files();
        self.prune(&mut guard);
        drop(guard);
        for b in old.blob_files() {
            if !keep.contains(&b) { self.remove_blob(&b); }
        }
        let _ = self.persist();
        true
    }

    pub fn get(&self, id: &str) -> Option<Arc<HistoryItem>> {
        self.items.read().unwrap().iter().find(|e| e.item.id == id).map(|e| e.item.clone())
    }

    /// 删除一条历史并清理其 blob 落盘；返回被删的条目（不存在返回 None）
    pub fn remove(&self, id: &str) -> Option<Arc<HistoryItem>> {
        let removed = {
            let mut guard = self.items.write().unwrap();
            let pos = guard.iter().position(|e| e.item.id == id)?;
            guard.remove(pos).item
        };
        // 待下载条目的 blob 是空名，跳过
        for b in removed.payload.blob_files().into_iter().filter(|b| !b.is_empty()) {
            self.remove_blob(&b);
        }
        let _ = self.persist();
        Some(removed)
    }

    /// 读取条目的完整文本（含落盘正文）
    pub fn read_text(&self, item: &HistoryItem) -> AppResult<String> {
        match &item.payload {
            HistoryPayload::Text { text, blob, .. } => {
                if let Some(b) = blob {
                    Ok(String::from_utf8_lossy(&std::fs::read(self.blob_dir().join(b))?)
                        .into_owned())
                } else {
                    Ok(text.clone())
                }
            }
            _ => Ok(String::new()),
        }
    }

    /// 文本条目落盘正文（超长时调用）
    pub fn write_text_blob(&self, id: &str, text: &str) -> AppResult<String> {
        if text.len() as u64 > self.limit {
            return Err(crate::error::AppError::Other(tr("文本超出历史缓存上限", "Text exceeds the history cache limit").into()));
        }
        let name = format!("{id}.txt");
        if let Err(e) = std::fs::write(self.blob_path(&name), text) {
            self.remove_blob(&name);
            return Err(e.into());
        }
        Ok(name)
    }

    /// 图片落盘正文 + 缩略图；返回 (blob名, thumb名, w, h, size)
    pub fn write_image_blob(
        &self,
        id: &str,
        png: &[u8],
    ) -> AppResult<(String, String, u32, u32, u64)> {
        if png.len() as u64 > self.limit {
            return Err(crate::error::AppError::Other(tr("图片超出历史缓存上限", "Image exceeds the history cache limit").into()));
        }
        let img = image::load_from_memory(png)?;
        let (w, h) = (img.width(), img.height());
        let blob = format!("{id}.png");
        if let Err(e) = std::fs::write(self.blob_path(&blob), png) {
            self.remove_blob(&blob);
            return Err(e.into());
        }
        let thumb_name = format!("{id}.thumb.png");
        let thumb = if w.max(h) > THUMB_EDGE {
            img.thumbnail(THUMB_EDGE, THUMB_EDGE)
        } else {
            img
        };
        if let Err(e) = thumb.save(self.blob_path(&thumb_name)) {
            self.remove_blob(&blob);
            self.remove_blob(&thumb_name);
            return Err(e.into());
        }
        Ok((blob, thumb_name, w, h, png.len() as u64))
    }

    pub fn blob_path(&self, name: &str) -> PathBuf {
        self.blob_dir().join(name)
    }

    pub fn clear(&self) -> AppResult<()> {
        self.items.write().unwrap().clear();
        let _ = std::fs::remove_dir_all(self.blob_dir());
        std::fs::create_dir_all(self.blob_dir())?;
        self.persist()
    }

    fn persist(&self) -> AppResult<()> {
        // 先串行再取快照，避免旧写入覆盖新历史。磁盘 I/O 期间不持有 items 锁。
        let _writer = self.persist_lock.lock().unwrap();
        let items = self.list();
        let tmp = self.dir.join("index.json.tmp");
        {
            let mut writer = BufWriter::new(std::fs::File::create(&tmp)?);
            serde_json::to_writer(&mut writer, &items)?;
            writer.flush()?;
        }
        std::fs::rename(&tmp, self.dir.join("index.json"))?;
        Ok(())
    }
}

impl HistoryPayload {
    /// 该条目引用的所有 blob 文件名（删除条目时清理）
    pub fn blob_files(&self) -> Vec<String> {
        match self {
            HistoryPayload::Text { blob, .. } => blob.iter().cloned().collect(),
            HistoryPayload::Image { blob, thumb, .. } => vec![blob.clone(), thumb.clone()],
            HistoryPayload::Files { .. } => Vec::new(),
        }
    }
}

/// 构造一条历史记录的便捷函数
pub fn new_item(
    direction: &str,
    origin_device_id: &str,
    origin_device_name: &str,
    payload: HistoryPayload,
) -> HistoryItem {
    HistoryItem {
        id: uuid::Uuid::new_v4().to_string(),
        ts_ms: now_ms(),
        direction: direction.into(),
        origin_device_id: origin_device_id.into(),
        origin_device_name: origin_device_name.into(),
        payload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_item(text: &str) -> HistoryItem {
        new_item(
            "local",
            "0102",
            "本机",
            HistoryPayload::Text {
                text: text.into(),
                html: None,
                blob: None,
                truncated: false,
            },
        )
    }

    #[test]
    fn push_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load(dir.path()).unwrap();
        for i in 0..(MAX_ITEMS + 10) {
            store.push(text_item(&format!("内容{i}"))).unwrap();
        }
        let items = store.list();
        assert_eq!(items.len(), MAX_ITEMS);
        // 最新的在前
        assert!(items[0].summary().contains(&format!("内容{}", MAX_ITEMS + 9)));
        // blob 目录为空（纯内联文本无 blob）
        assert_eq!(std::fs::read_dir(store.blob_dir()).unwrap().count(), 0);
    }

    #[test]
    fn text_blob_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load(dir.path()).unwrap();
        let mut item = text_item("占位");
        let big = "x".repeat(INLINE_TEXT_LIMIT + 1);
        let blob = store.write_text_blob(&item.id, &big).unwrap();
        item.payload = HistoryPayload::Text {
            text: big[..100].into(),
            html: None,
            blob: Some(blob),
            truncated: true,
        };
        store.push(item.clone()).unwrap();
        assert_eq!(store.read_text(&store.get(&item.id).unwrap()).unwrap(), big);
    }

    #[test]
    fn image_blob_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load(dir.path()).unwrap();
        // 1x1 PNG
        let png = make_tiny_png();
        let item = new_item("in", "ab", "远端", HistoryPayload::Text {
            text: String::new(),
            html: None,
            blob: None,
            truncated: false,
        });
        let (blob, thumb, w, h, size) = store.write_image_blob(&item.id, &png).unwrap();
        assert_eq!((w, h), (2, 2));
        assert!(size > 0);
        assert!(store.blob_path(&blob).exists());
        assert_eq!(image::image_dimensions(store.blob_path(&thumb)).unwrap(), (2, 2));
        assert!(blob.ends_with(".png"));
        assert!(thumb.contains("thumb"));
    }

    fn make_tiny_png() -> Vec<u8> {
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([255u8, 0, 0, 255])));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn summary_is_bounded_and_unicode_safe() {
        assert_eq!(text_summary(" \n甲\r\n乙 \t"), "甲  乙");
        let exact = "中🦀".repeat(60);
        assert_eq!(text_summary(&exact), exact);
        let preview = text_summary(&exact.repeat(1000));
        assert_eq!(preview, format!("{exact}…"));
        assert_eq!(text_summary(&preview), preview);
    }

    #[test]
    fn snapshots_share_payload_until_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load(dir.path()).unwrap();
        store.push(text_item("原内容")).unwrap();
        let snapshot = store.list();
        let old = &snapshot[0];
        assert!(Arc::ptr_eq(old, &store.get(&old.id).unwrap()));
        assert!(store.replace(&old.id, text_item("新内容").payload));
        assert_eq!(old.summary(), "原内容");
        let reloaded = HistoryStore::load(dir.path()).unwrap();
        assert_eq!(reloaded.get(&old.id).unwrap().summary(), "新内容");
    }

    #[test]
    fn human_size_format() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(human_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn remove_deletes_item_and_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load(dir.path()).unwrap();
        // 带落盘正文的文本条目
        let mut item = text_item("摘要");
        let big = "y".repeat(INLINE_TEXT_LIMIT + 1);
        let blob = store.write_text_blob(&item.id, &big).unwrap();
        item.payload = HistoryPayload::Text {
            text: "摘要".into(),
            html: None,
            blob: Some(blob.clone()),
            truncated: true,
        };
        store.push(item.clone()).unwrap();
        assert!(store.blob_path(&blob).exists());

        store.push(text_item("另一条")).unwrap();
        let removed = store.remove(&item.id).unwrap();
        assert_eq!(removed.id, item.id);
        assert!(store.get(&item.id).is_none());
        assert_eq!(store.list().len(), 1);
        assert!(!store.blob_path(&blob).exists(), "blob 落盘应一并删除");
        // 索引已持久化：重载后仍无此条目
        let store2 = HistoryStore::load(dir.path()).unwrap();
        assert!(store2.get(&item.id).is_none());
        // 重复删除返回 None
        assert!(store.remove(&item.id).is_none());
    }

    #[test]
    fn remove_pending_image_is_safe_without_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load(dir.path()).unwrap();
        // 待下载图片：blob/thumb 均为空名
        let item = new_item(
            "in",
            "ab",
            "远端",
            HistoryPayload::Image {
                blob: String::new(),
                thumb: String::new(),
                width: 10,
                height: 10,
                size: 100,
                pending: true,
            },
        );
        store.push(item.clone()).unwrap();
        store.remove(&item.id).unwrap();
        assert!(store.get(&item.id).is_none());
        assert!(store.blob_path("").is_dir());
    }

    #[test]
    fn clear_wipes_items_and_blob_dir() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::load(dir.path()).unwrap();
        let png = make_tiny_png();
        let mut item = text_item("占位");
        let blob = store.write_image_blob(&item.id, &png).unwrap();
        item.payload = HistoryPayload::Image {
            blob: blob.0.clone(),
            thumb: blob.1.clone(),
            width: blob.2,
            height: blob.3,
            size: blob.4,
            pending: false,
        };
        store.push(item).unwrap();
        assert!(std::fs::read_dir(store.blob_dir()).unwrap().count() > 0);

        store.clear().unwrap();
        assert!(store.list().is_empty());
        assert_eq!(std::fs::read_dir(store.blob_dir()).unwrap().count(), 0);
    }
}
