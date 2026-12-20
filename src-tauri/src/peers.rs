// 已配对设备持久化：信任的 Ed25519 公钥列表 + 展示信息
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::error::AppResult;
use crate::identity::hex_encode;

pub type DeviceId = [u8; 16];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedPeer {
    pub device_id: String,
    /// base64 ed25519 公钥
    pub ed_pk: String,
    pub name: String,
    pub platform: String,
    /// 公钥指纹（展示）
    pub fingerprint: String,
    pub paired_at_ms: u64,
    /// 最近一次成功同步时间
    pub last_sync_ms: u64,
    /// 最近能连通的地址（局域网 + Tailscale 各最多一条，局域网在前）。
    /// 重启后先用它重连，这是「后台不做周期扫描」的前提。
    #[serde(default)]
    pub last_addrs: Vec<String>,
}

impl PairedPeer {
    pub fn device_id_bytes(&self) -> Option<[u8; 16]> {
        decode_device_id(&self.device_id)
    }
}

pub fn encode_device_id(id: &DeviceId) -> String {
    hex_encode(id)
}

pub fn decode_device_id(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[derive(Serialize, Deserialize, Default)]
struct PeerFile {
    version: u32,
    peers: Vec<PairedPeer>,
}

/// 线程安全的配对设备表
pub struct PeerStore {
    path: PathBuf,
    persist_lock: std::sync::Mutex<()>,
    peers: RwLock<HashMap<String, PairedPeer>>, // key: device_id hex
}

impl PeerStore {
    pub fn load(data_dir: &Path) -> AppResult<Self> {
        let path = data_dir.join("peers.json");
        let peers: HashMap<String, PairedPeer> = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            let f: PeerFile = serde_json::from_str(&raw).unwrap_or_default();
            f.peers.into_iter().map(|p| (p.device_id.clone(), p)).collect()
        } else {
            HashMap::new()
        };
        Ok(Self {
            path,
            persist_lock: Default::default(),
            peers: RwLock::new(peers),
        })
    }

    pub fn get(&self, device_id: &str) -> Option<PairedPeer> {
        self.peers.read().unwrap().get(device_id).cloned()
    }

    pub fn is_paired(&self, device_id: &str) -> bool {
        self.peers.read().unwrap().contains_key(device_id)
    }

    pub fn ed_pk_of(&self, device_id: &str) -> Option<String> {
        self.peers.read().unwrap().get(device_id).map(|p| p.ed_pk.clone())
    }

    pub fn all(&self) -> Vec<PairedPeer> {
        self.peers.read().unwrap().values().cloned().collect()
    }

    pub fn upsert(&self, peer: PairedPeer) -> AppResult<()> {
        self.peers
            .write()
            .unwrap()
            .insert(peer.device_id.clone(), peer);
        self.persist()
    }

    pub fn remove(&self, device_id: &str) -> AppResult<bool> {
        let removed = self.peers.write().unwrap().remove(device_id).is_some();
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    pub fn touch_last_sync(&self, device_id: &str) {        let mut guard = self.peers.write().unwrap();
        if let Some(p) = guard.get_mut(device_id) {
            p.last_sync_ms = now_ms();
            let p = p.clone();
            drop(guard);
            let _ = self.persist();
            let _ = p;
        }
    }

    /// 记住一条能连通的地址（同类地址只保留最新一条，最多两条），落盘供下次启动直接重连
    pub fn remember_addr(&self, device_id: &str, addr: &str) {
        let changed = {
            let mut guard = self.peers.write().unwrap();
            match guard.get_mut(device_id) {
                Some(p) => {
                    let before = p.last_addrs.clone();
                    crate::discovery::merge_addr_list(&mut p.last_addrs, addr);
                    p.last_addrs != before
                }
                None => false,
            }
        };
        if changed {
            if let Err(e) = self.persist() {
                log::warn!("保存最近地址失败: {e}");
            }
        }
    }

    /// 只更新仍在配对表中的当前会话，不用旧快照覆盖新地址或恢复已解除的配对。
    pub(crate) fn remember_name(&self, conn: &crate::net::connman::PeerConn, name: &str) -> bool {
        let mut guard = self.peers.write().unwrap();
        let Some(peer) = guard.get_mut(&conn.device_id) else { return false };
        if !conn.is_alive() || peer.name == name {
            return false;
        }
        peer.name = name.to_owned();
        drop(guard);
        if let Err(e) = self.persist() {
            log::warn!("保存设备名称失败: {e}");
        }
        true
    }

    fn persist(&self) -> AppResult<()> {
        // 多个会话可能同时保存地址和名称，串行生成快照并替换同一个临时文件。
        let _lock = self.persist_lock.lock().unwrap();
        let f = PeerFile {
            version: 1,
            peers: self.peers.read().unwrap().values().cloned().collect(),
        };
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&f)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_peer(id: u8) -> PairedPeer {
        PairedPeer {
            device_id: hex_encode(&[id; 16]),
            ed_pk: "AAA=".into(),
            name: format!("设备{id}"),
            platform: "linux".into(),
            fingerprint: "AA:BB".into(),
            paired_at_ms: 1,
            last_sync_ms: 2,
            last_addrs: Vec::new(),
        }
    }

    #[test]
    fn peer_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = PeerStore::load(dir.path()).unwrap();
            store.upsert(dummy_peer(1)).unwrap();
            store.upsert(dummy_peer(2)).unwrap();
            assert!(store.is_paired(&hex_encode(&[1u8; 16])));
        }
        let store = PeerStore::load(dir.path()).unwrap();
        assert_eq!(store.all().len(), 2);
        assert_eq!(store.get(&hex_encode(&[2u8; 16])).unwrap().name, "设备2");
        assert!(store.remove(&hex_encode(&[1u8; 16])).unwrap());
        assert_eq!(store.all().len(), 1);
    }

    #[test]
    fn remember_addr_merges_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let id = hex_encode(&[3u8; 16]);
        {
            let store = PeerStore::load(dir.path()).unwrap();
            store.upsert(dummy_peer(3)).unwrap();
            store.remember_addr(&id, "100.64.0.2:41830");
            store.remember_addr(&id, "192.0.2.1:41830");
            // 同网段换 IP：旧局域网地址被顶掉，Tailscale 保留
            store.remember_addr(&id, "192.168.1.7:41830");
            assert_eq!(
                store.get(&id).unwrap().last_addrs,
                vec!["192.168.1.7:41830".to_string(), "100.64.0.2:41830".to_string()]
            );
        }
        // 落盘后重新加载仍在
        let store = PeerStore::load(dir.path()).unwrap();
        assert_eq!(
            store.get(&id).unwrap().last_addrs,
            vec!["192.168.1.7:41830".to_string(), "100.64.0.2:41830".to_string()]
        );
    }

    #[test]
    fn device_id_codec() {
        let id: DeviceId = rand::Rng::gen(&mut rand::rngs::OsRng);
        let s = encode_device_id(&id);
        assert_eq!(decode_device_id(&s).unwrap(), id);
        assert!(decode_device_id("xyz").is_none());
    }
}
