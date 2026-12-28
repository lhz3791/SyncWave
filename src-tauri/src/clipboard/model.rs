// 剪贴板内容模型与指纹
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::net::protocol;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipFileInfo {
    /// 本机绝对路径（发送端为源路径，接收端为落盘后的路径）
    pub path: PathBuf,
    /// 显示名（含相对批次目录的子路径）
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipContent {
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        html: Option<String>,
    },
    Image {
        /// PNG 编码
        png: Vec<u8>,
        width: u32,
        height: u32,
    },
    Files {
        files: Vec<ClipFileInfo>,
    },
}

/// 一次剪贴板事件（本机捕获或远端接收）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipItem {
    pub id: String,
    pub origin_device_id: String,
    pub origin_name: String,
    pub ts_ms: u64,
    pub content: ClipContent,
}

impl ClipItem {
    pub fn new_local(content: ClipContent, device_id_hex: &str, device_name: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            origin_device_id: device_id_hex.to_string(),
            origin_name: device_name.to_string(),
            ts_ms: crate::peers::now_ms(),
            content,
        }
    }
}

/// 内容指纹：变更检测 + 回环抑制的核心
pub fn fingerprint_content(content: &ClipContent) -> io::Result<String> {
    Ok(match content {
        ClipContent::Text { text, html } => protocol::fingerprint_text(text, html.as_deref()),
        ClipContent::Image { png, .. } => protocol::fingerprint_bytes("image", png),
        ClipContent::Files { files } => {
            let mut digests = Vec::with_capacity(files.len());
            for file in files {
                digests.push(path_sha256(&file.path, &mut Vec::new())?);
            }
            digests.sort_unstable();
            protocol::fingerprint("files", &[digests.as_flattened()])
        }
    })
}

// 只按内容去重。固定长度的子摘要排序后拼接，保留重复文件和目录层次。
fn path_sha256(path: &Path, ancestors: &mut Vec<PathBuf>) -> io::Result<[u8; 33]> {
    let meta = fs::metadata(path)?;
    let mut sha = Sha256::new();
    if meta.is_file() {
        io::copy(&mut fs::File::open(path)?, &mut sha)?;
    } else if meta.is_dir() {
        // 规范路径只用于检测目录链接环，不写入摘要。
        let dir = path.canonicalize()?;
        if ancestors.contains(&dir) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        ancestors.push(dir);
        let mut children = Vec::new();
        for entry in fs::read_dir(path)? {
            children.push(path_sha256(&entry?.path(), ancestors)?);
        }
        ancestors.pop();
        children.sort_unstable();
        sha.update(children.as_flattened());
    } else {
        // 不打开管道或设备文件。
        return Err(io::ErrorKind::Unsupported.into());
    }
    // 类型标记放在摘要之外，空文件和空文件夹也能区分。
    let mut entry = [0; 33];
    entry[0] = u8::from(meta.is_dir());
    entry[1..].copy_from_slice(&sha.finalize());
    Ok(entry)
}

impl ClipContent {
    pub(crate) fn from_paths(paths: &[PathBuf]) -> Self {
        Self::Files {
            files: paths.iter().map(file_info_of).collect(),
        }
    }
}

/// 文件夹/文件公共信息（大小读取失败按 0）
fn file_info_of(path: &PathBuf) -> ClipFileInfo {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    ClipFileInfo {
        path: path.clone(),
        name,
        size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fingerprint(paths: &[PathBuf]) -> String {
        fingerprint_content(&ClipContent::from_paths(paths)).unwrap()
    }

    #[test]
    fn fingerprints_distinct_kinds() {
        let t = fingerprint_content(&ClipContent::Text {
            text: "hello".into(),
            html: None,
        })
        .unwrap();
        let i = fingerprint_content(&ClipContent::Image {
            png: b"hello".to_vec(),
            width: 1,
            height: 1,
        })
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hello");
        fs::write(&path, b"hello").unwrap();
        let f = fingerprint(&[path]);
        assert_ne!(t, i);
        assert_ne!(t, f);
        assert_ne!(i, f);
    }

    #[test]
    fn only_bytes_determine_file_equality() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, b"abc").unwrap();
        fs::write(&b, b"abc").unwrap();
        fs::File::options()
            .write(true)
            .open(&b)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
            .unwrap();
        let original = fingerprint(&[a]);
        let content = ClipContent::from_paths(std::slice::from_ref(&b));
        assert_eq!(original, fingerprint_content(&content).unwrap());
        fs::write(&b, b"xyz").unwrap();
        assert_ne!(original, fingerprint_content(&content).unwrap());
        fs::remove_file(b).unwrap();
        assert!(fingerprint_content(&content).is_err());
    }

    #[test]
    fn hash_includes_large_file_tail_and_every_selected_file() {
        let dir = tempfile::tempdir().unwrap();
        let large = dir.path().join("large");
        fs::File::create(&large)
            .unwrap()
            .set_len(9 * 1024 * 1024)
            .unwrap();
        let mut paths = vec![large.clone()];
        for index in 0..65 {
            let path = dir.path().join(index.to_string());
            fs::write(&path, b"x").unwrap();
            paths.push(path);
        }
        let first = fingerprint(&paths);
        fs::write(paths.last().unwrap(), b"y").unwrap();
        let second = fingerprint(&paths);
        assert_ne!(first, second);
        use std::io::{Seek, SeekFrom};
        let mut file = fs::File::options().write(true).open(large).unwrap();
        file.seek(SeekFrom::End(-1)).unwrap();
        file.write_all(b"z").unwrap();
        assert_ne!(second, fingerprint(&paths));
    }

    #[test]
    fn files_order_independent_and_duplicates_count() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, b"").unwrap();
        fs::write(&b, b"abc").unwrap();
        let batch = fingerprint(&[a.clone(), b.clone()]);
        assert_eq!(batch, fingerprint(&[b.clone(), a.clone()]));
        assert_ne!(batch, fingerprint(&[b, a.clone(), a]));
    }

    #[test]
    fn folder_hash_tracks_nested_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("a");
        let capture = || fingerprint(&[dir.path().to_owned()]);
        let empty = capture();
        let empty_folder = fingerprint(&[folder]);
        fs::write(&path, b"").unwrap();
        assert_ne!(empty_folder, fingerprint(std::slice::from_ref(&path)));
        fs::write(&path, b"abc").unwrap();
        let first = capture();
        assert_ne!(first, empty);
        fs::write(path, b"xyz").unwrap();
        assert_ne!(first, capture());
    }

    #[cfg(unix)]
    #[test]
    fn directory_cycles_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
        assert!(fingerprint_content(&ClipContent::from_paths(&[dir.path().to_owned()])).is_err());
    }
}
