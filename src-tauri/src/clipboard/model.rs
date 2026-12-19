// 剪贴板内容模型与指纹
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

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
pub fn fingerprint_content(content: &ClipContent) -> String {
    match content {
        ClipContent::Text { text, html } => protocol::fingerprint_text(text, html.as_deref()),
        ClipContent::Image { png, .. } => protocol::fingerprint_bytes("image", png),
        ClipContent::Files { files } => {
            // 路径+名称+大小排序拼接（路径也要纳入：同名同大小但不同文件必须区分）
            let mut entries: Vec<&ClipFileInfo> = files.iter().collect();
            entries.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
            let joined: Vec<u8> = entries
                .iter()
                .flat_map(|f| {
                    let mut v = f.path.to_string_lossy().as_bytes().to_vec();
                    v.push(0);
                    v.extend_from_slice(f.name.as_bytes());
                    v.push(0);
                    v.extend_from_slice(&f.size.to_be_bytes());
                    v
                })
                .collect();
            protocol::fingerprint("files", &[&joined])
        }
    }
}
/// 文件夹/文件公共信息（大小读取失败按 0）
pub(crate) fn file_info_of(path: &PathBuf) -> ClipFileInfo {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    ClipFileInfo {
        path: path.clone(),
        name,
        size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_distinct_kinds() {
        let t = fingerprint_content(&ClipContent::Text {
            text: "hello".into(),
            html: None,
        });
        let i = fingerprint_content(&ClipContent::Image {
            png: vec![1, 2, 3],
            width: 1,
            height: 1,
        });
        let f = fingerprint_content(&ClipContent::Files {
            files: vec![ClipFileInfo {
                path: "/tmp/a.txt".into(),
                name: "a.txt".into(),
                size: 3,
            }],
        });
        assert_ne!(t, i);
        assert_ne!(t, f);
        assert_ne!(i, f);
    }

    #[test]
    fn files_same_name_and_size_but_different_path_differ() {
        // 同名同大小但不同文件不能被当成"未变化"而漏同步
        let a = fingerprint_content(&ClipContent::Files {
            files: vec![ClipFileInfo {
                path: "/tmp/a/x.txt".into(),
                name: "x.txt".into(),
                size: 10,
            }],
        });
        let b = fingerprint_content(&ClipContent::Files {
            files: vec![ClipFileInfo {
                path: "/tmp/b/x.txt".into(),
                name: "x.txt".into(),
                size: 10,
            }],
        });
        assert_ne!(a, b);
    }

    #[test]
    fn files_order_independent() {
        let mk = |n: &str, s: u64| ClipFileInfo {
            path: PathBuf::from(n),
            name: n.into(),
            size: s,
        };
        let a = fingerprint_content(&ClipContent::Files {
            files: vec![mk("a", 1), mk("b", 2)],
        });
        let b = fingerprint_content(&ClipContent::Files {
            files: vec![mk("b", 2), mk("a", 1)],
        });
        assert_eq!(a, b);
    }
}
