// 加密模块：
// 1) 配对：PIN(SAS) 从握手转录派生 + SPAKE2(PIN) 防中间人 + 通道内交换身份公钥
// 2) 会话：临时 X25519 ECDH + HKDF 派生双向密钥，ChaCha20-Poly1305 逐帧加密
use aes_gcm::{aead::Payload as GcmPayload, Aes256Gcm, Nonce as GcmNonce};
use base64::Engine;
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Nonce,
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity as SpakeIdentity, Password as SpakePassword, Spake2};
use x25519_dalek::{PublicKey as XPublicKey, StaticSecret as XSecret};

use crate::error::{AppError, AppResult};
use crate::identity::hex_encode;

pub const PIN_LEN: usize = 6;
const HKDF_INFO: &[u8] = b"datashare-session-v1";
const SPAKE_AAD: &[u8] = b"datashare-pairing-v1";

// ---------------- PIN 派生 ----------------

/// 双方各自用相同的输入计算得到相同的 6 位 PIN。
/// 输入按字典序排序，保证两侧调用无需区分角色。
pub fn derive_pin(nonce_i: &[u8], nonce_t: &[u8], pk_i: &[u8], pk_t: &[u8]) -> String {
    let mut parts = [nonce_i, nonce_t, pk_i, pk_t];
    parts.sort();
    let mut h = Sha256::new();
    h.update(b"ds-pin-v1");
    for p in parts {
        h.update(&(p.len() as u32).to_be_bytes());
        h.update(p);
    }
    let d = h.finalize();
    let n = (u32::from_be_bytes([0, d[0], d[1], d[2]]) % 1_000_000) as usize;
    format!("{n:0>6}")
}

// ---------------- SPAKE2 配对 ----------------

pub struct PairSide {
    state: Spake2<Ed25519Group>,
}

/// 创建配对侧并生成初始 SPAKE 消息。
/// initiator=true → 角色 A；false → 角色 B。
pub fn pair_start(initiator: bool, pin: &str) -> (PairSide, Vec<u8>) {
    let pw = SpakePassword::new(pin.as_bytes());
    let id = SpakeIdentity::new(SPAKE_AAD);
    let (state, msg) = if initiator {
        Spake2::<Ed25519Group>::start_a(&pw, &id, &id)
    } else {
        Spake2::<Ed25519Group>::start_b(&pw, &id, &id)
    };
    (PairSide { state }, msg)
}

impl PairSide {
    /// 完成交换得到共享密钥。
    /// 注意：PIN 不匹配时 SPAKE2 本身不报错，而是产生不同的密钥，
    /// 后续身份 AEAD 交换会解密失败 —— 由此检测 PIN 错误。
    pub fn finish(self, peer_msg: &[u8]) -> AppResult<Vec<u8>> {
        self.state
            .finish(peer_msg)
            .map_err(|e| AppError::Crypto(format!("SPAKE2: {e}")))
    }
}

/// 从 SPAKE2 输出派生 AEAD 密钥
fn pair_key_from(spake_key: &[u8]) -> [u8; 32] {
    let h = Sha256::new()
        .chain_update(b"ds-pair-key")
        .chain_update(spake_key)
        .finalize();
    h.into()
}

/// 身份交换 AEAD（每方向恰好一条消息，nonce 用固定方向标签）
pub fn pair_seal(spake_key: &[u8], from_initiator: bool, plaintext: &[u8]) -> AppResult<Vec<u8>> {
    let key = pair_key_from(spake_key);
    let cipher = ChaCha20Poly1305::new((&key).into());
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[11] = if from_initiator { 1 } else { 2 };
    cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| AppError::crypto("配对加密失败"))
}

pub fn pair_open(spake_key: &[u8], from_initiator: bool, ct: &[u8]) -> AppResult<Vec<u8>> {
    let key = pair_key_from(spake_key);
    let cipher = ChaCha20Poly1305::new((&key).into());
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[11] = if from_initiator { 1 } else { 2 };
    cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), ct)
        .map_err(|_| AppError::crypto("配对解密失败（PIN 不匹配或数据被篡改）"))
}

// ---------------- 会话密钥 ----------------

/// 会话 AEAD 算法：握手时按双方宣告的能力协商。
/// 性能协商而非安全协商——降级只影响速度，不影响机密性
/// （cap 字段不进握手签名，是为了保持与老版本的签名材料兼容）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AeadKind {
    ChaCha20Poly1305,
    /// 有 AES-NI/ARMv8 硬件指令的平台上比软实现 ChaCha 快数倍
    Aes256Gcm,
}

/// 全局固定优先级（高→低）：双方按同一张表在「对端宣告的算法」里挑，
/// 协商结果必然一致，无需额外往返确认
const AEAD_PRIORITY: [AeadKind; 2] = [AeadKind::Aes256Gcm, AeadKind::ChaCha20Poly1305];

impl AeadKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::ChaCha20Poly1305 => "chacha20poly1305",
            Self::Aes256Gcm => "aes256gcm",
        }
    }

    fn from_label(s: &str) -> Option<Self> {
        match s {
            "chacha20poly1305" => Some(Self::ChaCha20Poly1305),
            "aes256gcm" => Some(Self::Aes256Gcm),
            _ => None,
        }
    }

    /// 本端宣告的能力（写入 Hello/HelloAck 的 caps 字段）
    pub fn our_caps() -> Vec<String> {
        AEAD_PRIORITY.iter().map(|k| k.label().to_string()).collect()
    }

    /// 协商：按固定优先级挑对端也支持的第一个；对端不带 caps（老版本）
    /// 或无交集时退回 ChaCha，保证互通
    pub fn negotiate(peer_caps: &[String]) -> Self {
        for k in AEAD_PRIORITY {
            if peer_caps.iter().any(|c| Self::from_label(c) == Some(k)) {
                return k;
            }
        }
        Self::ChaCha20Poly1305
    }
}

/// 按会话算法构造的 AEAD 实例（整个会话持有一份，密钥扩展只做一次）
/// Aes256Gcm 内含 992B 的 AES 轮密钥表，而每次会话只有 2 个实例（读/写半部），
/// 包一层 Box 得不偿失（热路径多一次指针解引用），故允许变体大小差异
#[allow(clippy::large_enum_variant)]
enum AeadCipher {
    ChaCha(ChaCha20Poly1305),
    AesGcm(Aes256Gcm),
}

impl AeadCipher {
    fn new(kind: AeadKind, key: &[u8; 32]) -> Self {
        match kind {
            AeadKind::ChaCha20Poly1305 => Self::ChaCha(ChaCha20Poly1305::new(key.into())),
            AeadKind::Aes256Gcm => Self::AesGcm(Aes256Gcm::new(key.into())),
        }
    }

    /// 注意：AES-GCM 单密钥的安全数据量上限约 64GB（2^32 个块）。
    /// 本工具单批次/单会话远达不到；若未来支持磁盘级整盘同步再考虑密钥轮换
    fn seal(&self, n: &[u8; 12], aad: &[u8], pt: &[u8]) -> AppResult<Vec<u8>> {
        match self {
            Self::ChaCha(c) => c
                .encrypt(Nonce::from_slice(n), Payload { msg: pt, aad })
                .map_err(|_| AppError::crypto("加密失败")),
            Self::AesGcm(c) => c
                .encrypt(GcmNonce::from_slice(n), GcmPayload { msg: pt, aad })
                .map_err(|_| AppError::crypto("加密失败")),
        }
    }

    fn open(&self, n: &[u8; 12], aad: &[u8], ct: &[u8]) -> AppResult<Vec<u8>> {
        match self {
            Self::ChaCha(c) => c
                .decrypt(Nonce::from_slice(n), Payload { msg: ct, aad })
                .map_err(|_| AppError::crypto("解密失败")),
            Self::AesGcm(c) => c
                .decrypt(GcmNonce::from_slice(n), GcmPayload { msg: ct, aad })
                .map_err(|_| AppError::crypto("解密失败")),
        }
    }

    /// 二进制帧用：就地加密，tag 由调用方附在密文尾部。
    /// 输出布局（密文||tag）与分配式 encrypt 完全一致，帧格式不变
    fn seal_detached(
        &self,
        n: &[u8; 12],
        aad: &[u8],
        buf: &mut [u8],
    ) -> AppResult<chacha20poly1305::Tag> {
        use chacha20poly1305::aead::AeadInPlace;
        match self {
            Self::ChaCha(c) => c
                .encrypt_in_place_detached(Nonce::from_slice(n), aad, buf)
                .map_err(|_| AppError::crypto("加密失败")),
            Self::AesGcm(c) => c
                .encrypt_in_place_detached(GcmNonce::from_slice(n), aad, buf)
                .map_err(|_| AppError::crypto("加密失败")),
        }
    }

    /// 二进制帧用：就地解密，tag 取自密文尾部（调用方已截去）
    fn open_detached(
        &self,
        n: &[u8; 12],
        aad: &[u8],
        buf: &mut [u8],
        tag: &chacha20poly1305::Tag,
    ) -> AppResult<()> {
        use chacha20poly1305::aead::AeadInPlace;
        match self {
            Self::ChaCha(c) => c
                .decrypt_in_place_detached(Nonce::from_slice(n), aad, buf, tag)
                .map_err(|_| AppError::crypto("解密失败")),
            Self::AesGcm(c) => c
                .decrypt_in_place_detached(GcmNonce::from_slice(n), aad, buf, tag)
                .map_err(|_| AppError::crypto("解密失败")),
        }
    }
}

pub struct SessionKeys {
    /// 本方向发送密钥
    pub send: [u8; 32],
    /// 对方方向接收密钥
    pub recv: [u8; 32],
    /// 协商出的会话 AEAD（derive 后由握手代码按对端 caps 赋值；
    /// 默认 ChaCha，未协商即用也只会退到互通算法）
    pub kind: AeadKind,
}

/// 写线程持有的发送半部
pub struct SendHalf {
    cipher: AeadCipher,
    counter: u64,
}

/// 读循环持有的接收半部
pub struct RecvHalf {
    cipher: AeadCipher,
    counter: u64,
}

pub fn ephemeral_secret() -> XSecret {
    let mut b = [0u8; 32];
    RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut b);
    XSecret::from(b)
}

/// 双方各自调用：自己临时密钥 + 对方临时公钥 + 双方 ed25519 公钥
/// initiator 决定方向密钥分配
pub fn derive_session_keys(
    my_eph: &XSecret,
    peer_eph_pk: &[u8; 32],
    my_ed_pk: &[u8; 32],
    peer_ed_pk: &[u8; 32],
    i_am_initiator: bool,
) -> AppResult<SessionKeys> {
    let peer_pk = XPublicKey::from(*peer_eph_pk);
    let shared = my_eph.diffie_hellman(&peer_pk);
    if !shared.was_contributory() {
        return Err(AppError::crypto("ECDH 共享密钥退化"));
    }
    // salt：双方身份公钥按序拼接的哈希
    let mut salt_material = Vec::with_capacity(64);
    let (first, second) = if my_ed_pk < peer_ed_pk {
        (my_ed_pk, peer_ed_pk)
    } else {
        (peer_ed_pk, my_ed_pk)
    };
    salt_material.extend_from_slice(first);
    salt_material.extend_from_slice(second);
    let hk = Hkdf::<Sha256>::new(Some(&salt_material), shared.as_bytes());
    let mut okm = [0u8; 64];
    hk.expand(HKDF_INFO, &mut okm)
        .map_err(|e| AppError::crypto(format!("HKDF: {e}")))?;
    let mut k1 = [0u8; 32];
    let mut k2 = [0u8; 32];
    k1.copy_from_slice(&okm[..32]);
    k2.copy_from_slice(&okm[32..]);
    let (send, recv) = if i_am_initiator { (k1, k2) } else { (k2, k1) };
    // 注意：HKDF info 不随算法变——它必须与老版本保持一致，否则
    // 新旧版本协商出的 chacha 会话密钥不同、无法互通
    Ok(SessionKeys {
        send,
        recv,
        kind: AeadKind::ChaCha20Poly1305,
    })
}

impl SessionKeys {
    /// 拆分为写线程/读循环各自持有的半部（计数器独立）
    pub fn split(&mut self) -> (SendHalf, RecvHalf) {
        let kind = self.kind;
        let s = SendHalf {
            cipher: AeadCipher::new(kind, &self.send),
            counter: 0,
        };
        let r = RecvHalf {
            cipher: AeadCipher::new(kind, &self.recv),
            counter: 0,
        };
        (s, r)
    }
}

fn nonce(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    n
}

impl SendHalf {
    /// 加密控制帧 payload；内部递增发送计数器
    pub fn seal_msg(&mut self, plaintext: &[u8]) -> AppResult<Vec<u8>> {
        let ct = self
            .cipher
            .seal(&nonce(self.counter), b"ctl", plaintext)?;
        self.counter += 1;
        Ok(ct)
    }

    /// 二进制帧就地加密：payload（20B 头 + 数据）原地变密文、tag 追加尾部，
    /// 消耗式传入，省掉每块 512KB 级的输出分配
    pub fn seal_binary(&mut self, mut payload: Vec<u8>) -> AppResult<Vec<u8>> {
        let tag = self
            .cipher
            .seal_detached(&nonce(self.counter), b"bin", &mut payload)?;
        payload.extend_from_slice(&tag);
        self.counter += 1;
        Ok(payload)
    }
}

impl RecvHalf {
    pub fn open_msg(&mut self, ct: &[u8]) -> AppResult<Vec<u8>> {
        if ct.len() < 16 {
            return Err(AppError::protocol("密文过短"));
        }
        let pt = self.cipher.open(&nonce(self.counter), b"ctl", ct)?;
        self.counter += 1;
        Ok(pt)
    }

    /// 二进制帧就地解密：输入 = 密文||tag（整帧 payload），消耗式传入，
    /// 解密后返回的 Vec 就是明文（含 20B 传输头），零额外分配
    pub fn open_binary(&mut self, mut ct: Vec<u8>) -> AppResult<Vec<u8>> {
        if ct.len() < 16 {
            return Err(AppError::protocol("密文过短"));
        }
        let tag: chacha20poly1305::Tag = {
            let mut t = [0u8; 16];
            t.copy_from_slice(&ct[ct.len() - 16..]);
            t.into()
        };
        ct.truncate(ct.len() - 16);
        self.cipher
            .open_detached(&nonce(self.counter), b"bin", &mut ct, &tag)?;
        self.counter += 1;
        Ok(ct)
    }
}

pub fn random_nonce() -> [u8; 16] {
    let mut b = [0u8; 16];
    RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut b);
    b
}

pub fn b64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn b64_decode(s: &str) -> AppResult<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|e| AppError::protocol(format!("base64: {e}")))
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_deterministic_and_order_independent() {
        let n1 = [1u8; 16];
        let n2 = [2u8; 16];
        let p1 = [3u8; 32];
        let p2 = [4u8; 32];
        let a = derive_pin(&n1, &n2, &p1, &p2);
        let b = derive_pin(&n2, &n1, &p2, &p1); // 交换角色后仍一致
        assert_eq!(a, b);
        assert_eq!(a.len(), 6);
        assert!(a.chars().all(|c| c.is_ascii_digit()));
        // 输入集不同则 PIN 不同
        assert_ne!(a, derive_pin(&n1, &n1, &p1, &p2));
    }

    #[test]
    fn spake_pairing_flow() {
        let pin = "654321";
        let (side_a, msg_a) = pair_start(true, pin);
        let (side_b, msg_b) = pair_start(false, pin);
        let key_a = side_a.finish(&msg_b).unwrap();
        let key_b = side_b.finish(&msg_a).unwrap();
        assert_eq!(key_a, key_b);

        // 身份交换
        let id_a = b"initiator-identity-json";
        let ct = pair_seal(&key_a, true, id_a).unwrap();
        let pt = pair_open(&key_b, true, &ct).unwrap();
        assert_eq!(pt, id_a);

        // 错误 PIN：SPAKE 不报错，但密钥不同 → AEAD 交换失败
        let (sa, ma) = pair_start(true, pin);
        let (sb, mb) = pair_start(false, "000000");
        let ka = sa.finish(&mb).unwrap();
        let kb = sb.finish(&ma).unwrap();
        assert_ne!(ka, kb);
        let ct_bad = pair_seal(&ka, true, b"x").unwrap();
        assert!(pair_open(&kb, true, &ct_bad).is_err());
    }

    // ---- 性能基准（默认 ignore，手动跑：
    //      cargo test perf_ --release -- --ignored --nocapture --test-threads=1）----

    /// 单线程组件吞吐：估算全链路瓶颈构成（256MB / 512KB 块）
    #[test]
    #[ignore = "性能基准，手动跑"]
    fn perf_components() {
        use std::time::Instant;
        let chunk = vec![0xABu8; 512 * 1024];
        const TOTAL: usize = 256 * 1024 * 1024;
        let rounds = TOTAL / chunk.len();
        let mbps = |dt: std::time::Duration| {
            (TOTAL as f64 / 1024.0 / 1024.0) / dt.as_secs_f64()
        };

        // 会话 AEAD 加密（与 SendHalf::seal_binary 同路径，两种算法对比）
        for kind in [AeadKind::ChaCha20Poly1305, AeadKind::Aes256Gcm] {
            let mut half = SessionKeys {
                send: [7u8; 32],
                recv: [8u8; 32],
                kind,
            }
            .split()
            .0;
            let mut sink = 0usize;
            let t0 = Instant::now();
            for _ in 0..rounds {
                let ct = half.seal_binary(chunk.clone()).unwrap();
                sink += ct.len();
            }
            println!(
                "{} seal(512KB): {:.0} MB/s（sink={sink}）",
                kind.label(),
                mbps(t0.elapsed())
            );
        }

        // SHA-256（与传输路径 hasher.update 同用法）
        let mut h = Sha256::new();
        let t1 = Instant::now();
        for _ in 0..rounds {
            h.update(&chunk);
        }
        let d = h.finalize();
        println!("sha256 update: {:.0} MB/s（d0={}）", mbps(t1.elapsed()), d[0]);

        // 512KB 整块拷贝（to_vec 路径的成本参照）
        let t2 = Instant::now();
        let mut sink2 = 0usize;
        for _ in 0..rounds {
            let c = chunk.clone();
            sink2 += c.len();
        }
        println!("512KB vec clone: {:.0} MB/s（sink={sink2}）", mbps(t2.elapsed()));
    }

    #[test]
    fn aead_negotiation_rules() {
        use AeadKind::*;
        // 双方都是新版本 → 硬件优先的 AES-GCM
        assert_eq!(AeadKind::negotiate(&AeadKind::our_caps()), Aes256Gcm);
        // 对端只宣告 chacha（或乱序）→ chacha
        assert_eq!(
            AeadKind::negotiate(&["chacha20poly1305".to_string()]),
            ChaCha20Poly1305
        );
        // 老版本不带 caps（空）→ 退回 chacha 保互通
        assert_eq!(AeadKind::negotiate(&[]), ChaCha20Poly1305);
        // 未知标签忽略；无交集 → chacha
        assert_eq!(
            AeadKind::negotiate(&["aes-ocb".to_string(), "rc4".to_string()]),
            ChaCha20Poly1305
        );
        // 只宣告 aes256gcm → aes
        assert_eq!(
            AeadKind::negotiate(&["aes256gcm".to_string()]),
            Aes256Gcm
        );
    }

    #[test]
    fn session_keys_symmetric() {
        let eph_a = ephemeral_secret();
        let eph_b = ephemeral_secret();
        let pk_a = XPublicKey::from(&eph_a).to_bytes();
        let pk_b = XPublicKey::from(&eph_b).to_bytes();
        let ed_a = [0xAA; 32];
        let ed_b = [0xBB; 32];

        // 两种算法都必须完成往返：协商一致时对端即按同算法解密
        for (kind_a, kind_b) in [
            (AeadKind::ChaCha20Poly1305, AeadKind::ChaCha20Poly1305),
            (AeadKind::Aes256Gcm, AeadKind::Aes256Gcm),
        ] {
            let mut ka = derive_session_keys(&eph_a, &pk_b, &ed_a, &ed_b, true).unwrap();
            let mut kb = derive_session_keys(&eph_b, &pk_a, &ed_b, &ed_a, false).unwrap();
            ka.kind = kind_a;
            kb.kind = kind_b;
            let (mut send_a, mut recv_a) = ka.split();
            let (mut send_b, mut recv_b) = kb.split();

            let ct = send_a.seal_msg(b"hello world").unwrap();
            assert_eq!(recv_b.open_msg(&ct).unwrap(), b"hello world");
            let ct2 = send_b.seal_msg(b"reply").unwrap();
            assert_eq!(recv_a.open_msg(&ct2).unwrap(), b"reply");

            // 二进制帧（in-place 路径：消耗式传入）
            let data: Vec<u8> = (0..100000u32).map(|i| (i % 251) as u8).collect();
            let bc = send_a.seal_binary(data.clone()).unwrap();
            assert_eq!(recv_b.open_binary(bc).unwrap(), data);

            // 篡改检测
            let mut bad = ct.clone();
            bad[0] ^= 1;
            assert!(recv_b.open_msg(&bad).is_err());
        }

        // 算法不一致（密钥相同但 AEAD 不同）→ 互解必然失败
        let mut ka = derive_session_keys(&eph_a, &pk_b, &ed_a, &ed_b, true).unwrap();
        let mut kb = derive_session_keys(&eph_b, &pk_a, &ed_b, &ed_a, false).unwrap();
        ka.kind = AeadKind::ChaCha20Poly1305;
        kb.kind = AeadKind::Aes256Gcm;
        let (mut send_a, _) = ka.split();
        let (_, mut recv_b) = kb.split();
        let ct = send_a.seal_msg(b"cross-algo").unwrap();
        assert!(
            recv_b.open_msg(&ct).is_err(),
            "跨算法解密必须失败，防止协商不一致时静默错乱"
        );

        // 密钥不一致（身份不同）导致解密失败
        let ed_c = [0xCC; 32];
        let mut kc = derive_session_keys(&eph_b, &pk_a, &ed_b, &ed_c, false).unwrap();
        let (_send_c, mut recv_c) = kc.split();
        assert!(recv_c.open_msg(&ct).is_err());
    }
}
