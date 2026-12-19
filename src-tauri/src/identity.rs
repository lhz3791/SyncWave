// 设备身份：Ed25519 静态身份密钥 + X25519 静态密钥协商密钥。
// device_id = sha256(ed25519 公钥) 前 16 字节的 hex，与公钥绑定防冒用。
use std::path::{Path, PathBuf};

use base64::Engine;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{StaticSecret as XSecret, PublicKey as XPublicKey};

use crate::error::{AppError, AppResult};

pub const DEVICE_ID_LEN: usize = 16;

#[derive(Serialize, Deserialize)]
struct IdentityFile {
    version: u32,
    /// hex(device_id)
    device_id: String,
    /// base64 ed25519 seed(32B)
    ed_seed: String,
    /// base64 x25519 static secret(32B)
    x_secret: String,
}

pub struct Identity {
    device_id: [u8; DEVICE_ID_LEN],
    ed: SigningKey,
    x_secret: XSecret,
    file_path: PathBuf,
}

impl Identity {
    /// 加载或首次生成身份文件（0600 权限）
    pub fn load_or_create(data_dir: &Path) -> AppResult<Self> {
        let path = data_dir.join("identity.json");
        let id = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            let f: IdentityFile = serde_json::from_str(&raw)
                .map_err(|e| AppError::Config(format!("identity.json 损坏: {e}")))?;
            let ed_seed: [u8; 32] = base64::engine::general_purpose::STANDARD
                .decode(&f.ed_seed)
                .map_err(|e| AppError::Config(format!("ed_seed: {e}")))?
                .try_into()
                .map_err(|_| AppError::Config("ed_seed 长度错误".into()))?;
            let x_sec: [u8; 32] = base64::engine::general_purpose::STANDARD
                .decode(&f.x_secret)
                .map_err(|e| AppError::Config(format!("x_secret: {e}")))?
                .try_into()
                .map_err(|_| AppError::Config("x_secret 长度错误".into()))?;
            let device_id = hex_decode_16(&f.device_id)?;
            Self {
                device_id,
                ed: SigningKey::from_bytes(&ed_seed),
                x_secret: XSecret::from(x_sec),
                file_path: path,
            }
        } else {
            let id = Self::generate(path.clone());
            id.persist()?;
            id
        };
        Ok(id)
    }

    fn generate(path: PathBuf) -> Self {
        let mut ed_seed = [0u8; 32];
        use rand::RngCore;
        OsRng.fill_bytes(&mut ed_seed);
        let mut x_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut x_bytes);
        let ed = SigningKey::from_bytes(&ed_seed);
        let device_id = derive_device_id(&ed.verifying_key());
        Self {
            device_id,
            ed,
            x_secret: XSecret::from(x_bytes),
            file_path: path,
        }
    }

    fn persist(&self) -> AppResult<()> {
        let f = IdentityFile {
            version: 1,
            device_id: hex_encode(&self.device_id),
            ed_seed: base64::engine::general_purpose::STANDARD.encode(self.ed.to_bytes()),
            x_secret: base64::engine::general_purpose::STANDARD.encode(self.x_secret.as_bytes()),
        };
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.file_path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&f)?)?;
        restrict_permissions(&tmp);
        std::fs::rename(&tmp, &self.file_path)?;
        restrict_permissions(&self.file_path);
        Ok(())
    }

    pub fn device_id(&self) -> [u8; DEVICE_ID_LEN] {
        self.device_id
    }

    pub fn device_id_hex(&self) -> String {
        hex_encode(&self.device_id)
    }

    pub fn ed_signing(&self) -> &SigningKey {
        &self.ed
    }

    pub fn ed_public_bytes(&self) -> [u8; 32] {
        self.ed.verifying_key().to_bytes()
    }

    pub fn x_secret(&self) -> &XSecret {
        &self.x_secret
    }

    pub fn x_public_bytes(&self) -> [u8; 32] {
        XPublicKey::from(&self.x_secret).to_bytes()
    }

    /// 公钥指纹：sha256 前 8 字节 hex，形如 "AB:CD:12:..."，UI 展示用
    pub fn fingerprint(&self) -> String {
        fingerprint_of(&self.ed_public_bytes())
    }

    /// 对消息签名
    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        self.ed.sign(msg).to_bytes()
    }
}

pub fn derive_device_id(ed_pk: &VerifyingKey) -> [u8; DEVICE_ID_LEN] {
    let h = Sha256::digest(ed_pk.as_bytes());
    let mut id = [0u8; DEVICE_ID_LEN];
    id.copy_from_slice(&h[..DEVICE_ID_LEN]);
    id
}

pub fn fingerprint_of(key: &[u8; 32]) -> String {
    let h = Sha256::digest(key);
    h[..8]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hex_decode_16(s: &str) -> AppResult<[u8; DEVICE_ID_LEN]> {
    let v = hex::decode(s)?;
    v.try_into()
        .map_err(|_| AppError::Config("device_id 长度错误".into()))
}

// 简易 hex（避免引入额外依赖）
mod hex {
    pub fn decode(s: &str) -> crate::error::AppResult<Vec<u8>> {
        let s = s.trim();
        if s.len() % 2 != 0 {
            return Err(crate::error::AppError::Config("hex 长度为奇数".into()));
        }
        (0..s.len() / 2)
            .map(|i| {
                u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
                    .map_err(|e| crate::error::AppError::Config(format!("hex: {e}")))
            })
            .collect()
    }
}

fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Verifier;

    #[test]
    fn identity_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let id1 = Identity::load_or_create(dir.path()).unwrap();
        let id_hex = id1.device_id_hex();
        let ed_pk = id1.ed_public_bytes();
        drop(id1);
        let id2 = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(id2.device_id_hex(), id_hex);
        assert_eq!(id2.ed_public_bytes(), ed_pk);
        // device_id 绑定公钥
        assert_eq!(derive_device_id(&id2.ed.verifying_key()), id2.device_id());
    }

    #[test]
    fn sign_verify() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let sig = id.sign(b"hello");
        let vk = VerifyingKey::from_bytes(&id.ed_public_bytes()).unwrap();
        vk.verify(b"hello", &ed25519_dalek::Signature::from_bytes(&sig))
            .unwrap();
        assert!(vk
            .verify(b"tampered", &ed25519_dalek::Signature::from_bytes(&sig))
            .is_err());
    }

    #[test]
    fn fingerprint_format() {
        let fp = fingerprint_of(&[0u8; 32]);
        assert_eq!(fp.len(), 8 * 3 - 1);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit() || c == ':'));
    }
}
