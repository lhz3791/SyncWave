// 线路协议：帧编解码 + 消息定义
//
// 帧格式: [u32 BE total_len][u8 flags][payload]
//   total_len 含 flags 字节（payload.len() + 1）
//   flags bit0 = 1: AES/ChaCha 加密控制帧（payload = AEAD 密文，JSON 明文）
//   flags bit1 = 1: 加密二进制帧（payload = [16B transfer_id][4B seq][data]）
//   两者都不置位: 明文 JSON（仅握手/配对阶段使用）
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};

pub const MAX_FRAME_LEN: u32 = 64 * 1024 * 1024; // 64MB 防御上限
/// 单条文本/HTML 内联广播的上限（须明显小于帧上限，给加密与 JSON 开销留余量）
pub const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
pub const CHUNK_SIZE: usize = 512 * 1024;
pub const TRANSFER_HDR_LEN: usize = 20; // 16B id + 4B seq

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameFlags(pub u8);

impl FrameFlags {
    pub const PLAIN: FrameFlags = FrameFlags(0);
    pub const ENCRYPTED: FrameFlags = FrameFlags(1);
    pub const ENCRYPTED_BINARY: FrameFlags = FrameFlags(2);

    pub fn from_byte(b: u8) -> Option<Self> {
        if b <= 2 {
            Some(FrameFlags(b))
        } else {
            None
        }
    }
    pub fn byte(self) -> u8 {
        self.0
    }
}

// ---------------- 明文消息（握手/配对） ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum PlainMsg {
    /// 会话握手（发起方）
    Hello {
        device_id: String,
        name: String,
        platform: String,
        /// base64 ed25519 公钥
        ed_pk: String,
        /// base64 临时 x25519 公钥
        eph_pk: String,
        /// 本机监听端口（对端据此记住可重连地址；老版本不发送则按 0 处理）
        #[serde(default)]
        port: u16,
        /// 本端支持的会话能力，包括 AEAD 算法标签（见 crypto::AeadKind）。
        /// 老版本不带此字段 = 只支持 chacha20poly1305。
        /// 沿用旧版签名材料，不能将能力标签作为身份凭据。
        #[serde(default)]
        caps: Vec<String>,
        ts_ms: u64,
        /// sign("ds-hello1" || eph_raw || ts)
        sig: String,
    },
    /// 会话握手（应答方），字段同 Hello
    HelloAck {
        device_id: String,
        name: String,
        platform: String,
        ed_pk: String,
        eph_pk: String,
        #[serde(default)]
        port: u16,
        #[serde(default)]
        caps: Vec<String>,
        ts_ms: u64,
        /// sign("ds-hello2" || eph_raw || ts)
        sig: String,
    },
    /// 设备探测（Tailscale 等不转发组播的网络里的发现手段）：只交换身份，不建立会话
    Probe {
        device_id: String,
        name: String,
        platform: String,
        /// base64 ed25519 公钥
        ed_pk: String,
        ts_ms: u64,
        /// sign("ds-probe1" || ts)
        sig: String,
    },
    /// 探测应答：回身份 + 本机监听端口（端口可能不是默认值，对端可缓存）
    ProbeAck {
        device_id: String,
        name: String,
        platform: String,
        ed_pk: String,
        port: u16,
        ts_ms: u64,
        /// sign("ds-probe2" || port_be || ts)
        sig: String,
    },
    /// 配对第一阶段：发起方交换身份材料（不含 SPAKE）
    PairHello {
        device_id: String,
        name: String,
        platform: String,
        nonce: String,
        /// base64 ed25519 公钥
        ed_pk: String,
        /// sign("ds-pair1" || nonce_raw || ed_pk_raw)
        sig: String,
    },
    /// 配对第一阶段：目标方应答；双方此时可派生并展示 PIN
    PairHelloAck {
        device_id: String,
        name: String,
        platform: String,
        nonce: String,
        ed_pk: String,
        /// sign("ds-pair2" || nonce_raw || ed_pk_raw)
        sig: String,
    },
    /// 配对第二阶段：双方确认 PIN 后开始 SPAKE（密码 = PIN）
    PairBegin {
        /// base64 SPAKE2 消息 A
        spake: String,
    },
    /// 配对第二阶段：目标方 SPAKE 应答
    PairChallenge {
        /// base64 SPAKE2 消息 B
        spake: String,
    },
    /// 配对：双方确认 PIN 后，在 SPAKE 通道内交换身份
    PairIdentity {
        /// AEAD(spake_key) 密文，内含 IdentityPayload JSON
        nonce: String,
        ct: String,
    },
    /// 配对完成
    PairDone {},
    /// 配对被拒绝
    PairReject { reason: String },
}

/// PairIdentity 密文内的身份载荷
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityPayload {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub ed_pk: String,
    /// sign("ds-idpair" || spake_a_raw || spake_b_raw)
    pub sig: String,
}

// ---------------- 加密控制消息 ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipHead {
    pub id: String,
    pub origin_device_id: String,
    pub origin_name: String,
    pub ts_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    /// 相对批次目录的路径（保留子目录结构）
    pub path: String,
    pub size: u64,
    /// 空目录占位项（不传数据，接收端直接建目录）
    #[serde(default)]
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    /// 可选扩展，仅在对端声明支持时发送，不含可由发送者指定的设备 ID。
    DeviceName { name: String },
    /// 文本剪贴板（即时推送）
    ClipText {
        head: ClipHead,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        html: Option<String>,
    },
    /// 图片元信息：只宣告，数据等接收端 `ClipPull` 时才传
    ClipImage {
        head: ClipHead,
        width: u32,
        height: u32,
        size: u64,
        transfer_id: String,
    },
    /// 文件批次元信息：只宣告，数据等接收端 `ClipPull` 时才传
    ClipOffer {
        head: ClipHead,
        transfer_id: String,
        /// 批次显示名（默认首文件名 / 目录名）
        label: String,
        files: Vec<FileMeta>,
        total_size: u64,
    },
    /// 拉取请求（接收端 → 发送端）：请把该 transfer_id 的数据发过来
    ClipPull { transfer_id: String },
    /// 取消传输 / 拒绝拉取
    ClipCancel {
        transfer_id: String,
        reason: String,
    },
    /// 数据传输结束（图片/文件通用）
    TransferEnd {
        transfer_id: String,
        sha256: String,
    },
    /// TransferEnd 的应答（校验通过与否）
    TransferAck {
        transfer_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Ping { ts_ms: u64 },
    Pong { ts_ms: u64 },
    Bye { reason: String },
}

// ---------------- 帧读写 ----------------

/// 从已读缓冲解析一帧（简单起见用 read_exact）
pub mod codec {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub struct Frame {
        pub flags: FrameFlags,
        pub payload: Vec<u8>,
    }

    pub async fn read_frame<R: tokio::io::AsyncRead + Unpin>(r: &mut R) -> AppResult<Frame> {
        let mut len_buf = [0u8; 4];
        r.read_exact(&mut len_buf)
            .await
            .map_err(|e| AppError::net(format!("读取帧头失败(连接可能已断开): {e}")))?;
        let total = u32::from_be_bytes(len_buf);
        if total < 1 || total > MAX_FRAME_LEN {
            return Err(AppError::protocol(format!("非法帧长度 {total}")));
        }
        let mut buf = vec![0u8; total as usize];
        r.read_exact(&mut buf)
            .await
            .map_err(|e| AppError::net(format!("读取帧体失败: {e}")))?;
        let flags = FrameFlags::from_byte(buf[0]).ok_or_else(|| AppError::protocol("非法帧类型"))?;
        Ok(Frame {
            flags,
            payload: buf.split_off(1),
        })
    }

    pub async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(
        w: &mut W,
        flags: FrameFlags,
        payload: &[u8],
    ) -> AppResult<()> {
        let total = payload.len() + 1;
        if total as u64 > MAX_FRAME_LEN as u64 {
            return Err(AppError::protocol("帧过大"));
        }
        let mut head = [0u8; 5];
        head[..4].copy_from_slice(&(total as u32).to_be_bytes());
        head[4] = flags.byte();
        w.write_all(&head)
            .await
            .map_err(|e| AppError::net(format!("写入帧头失败: {e}")))?;
        w.write_all(payload)
            .await
            .map_err(|e| AppError::net(format!("写入帧体失败: {e}")))?;
        Ok(())
    }

    pub fn plain_json(msg: &PlainMsg) -> AppResult<Vec<u8>> {
        Ok(serde_json::to_vec(msg)?)
    }

    pub fn parse_plain(bytes: &[u8]) -> AppResult<PlainMsg> {
        serde_json::from_slice(bytes).map_err(|e| AppError::protocol(format!("明文消息解析失败: {e}")))
    }

    /// 二进制帧内层头部
    pub fn binary_payload(transfer_id: &[u8; 16], seq: u32, data: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(TRANSFER_HDR_LEN + data.len());
        buf.extend_from_slice(transfer_id);
        buf.extend_from_slice(&seq.to_be_bytes());
        buf.extend_from_slice(data);
        buf
    }

    pub fn parse_binary(payload: &[u8]) -> AppResult<([u8; 16], u32, &[u8])> {
        if payload.len() < TRANSFER_HDR_LEN {
            return Err(AppError::protocol("二进制帧过短"));
        }
        let mut id = [0u8; 16];
        id.copy_from_slice(&payload[..16]);
        let seq = u32::from_be_bytes(payload[16..20].try_into().unwrap());
        Ok((id, seq, &payload[20..]))
    }

    /// 消耗式解析：原地删掉 20B 传输头后复用同一缓冲返回（一次 memmove，
    /// 不再为每块 512KB 数据新分配一个 Vec）
    pub fn parse_binary_owned(mut payload: Vec<u8>) -> AppResult<([u8; 16], u32, Vec<u8>)> {
        if payload.len() < TRANSFER_HDR_LEN {
            return Err(AppError::protocol("二进制帧过短"));
        }
        let mut id = [0u8; 16];
        id.copy_from_slice(&payload[..16]);
        let seq = u32::from_be_bytes(payload[16..20].try_into().unwrap());
        payload.drain(..TRANSFER_HDR_LEN);
        Ok((id, seq, payload))
    }
}

// ---------------- 内容指纹 ----------------

/// 剪贴板内容指纹：同内容恒等、异内容必异，用于变更检测与回环抑制
pub fn fingerprint(kind_tag: &str, parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    h.update(b"DS1|");
    h.update(kind_tag.as_bytes());
    h.update(b"|");
    for p in parts {
        h.update(&(p.len() as u64).to_be_bytes());
        h.update(p);
    }
    crate::identity::hex_encode(&h.finalize())
}

pub fn fingerprint_text(text: &str, html: Option<&str>) -> String {
    let html_bytes = html.unwrap_or("").as_bytes();
    fingerprint("text", &[text.as_bytes(), html_bytes])
}

pub fn fingerprint_bytes(kind_tag: &str, data: &[u8]) -> String {
    fingerprint(kind_tag, &[data])
}

/// "0123...ef"（32 位十六进制）→ [u8; 16]
pub fn parse_transfer_id_hex(hex_str: &str) -> Option<[u8; 16]> {
    if hex_str.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&hex_str[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub fn random_transfer_id() -> [u8; 16] {
    let mut b = [0u8; 16];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

#[cfg(test)]
mod tests {
    use super::codec::*;
    use super::*;

    #[tokio::test]
    async fn frame_roundtrip() {
        let mut buf = Vec::new();
        write_frame(&mut buf, FrameFlags::PLAIN, b"hello").await.unwrap();
        let f = read_frame(&mut &buf[..]).await.unwrap();
        assert_eq!(f.flags, FrameFlags::PLAIN);
        assert_eq!(f.payload, b"hello");
    }

    #[tokio::test]
    async fn frame_rejects_garbage_len() {
        let mut buf = 0u32.to_be_bytes().to_vec(); // total=0 非法
        buf.extend_from_slice(&[0]);
        assert!(read_frame(&mut &buf[..]).await.is_err());
        let mut buf2 = (2u32 * 1024 * 1024 * 1024).to_be_bytes().to_vec();
        buf2.push(0);
        assert!(read_frame(&mut &buf2[..]).await.is_err());
    }

    #[test]
    fn plain_msg_serde() {
        let msg = PlainMsg::PairReject {
            reason: "busy".into(),
        };
        let bytes = plain_json(&msg).unwrap();
        match parse_plain(&bytes).unwrap() {
            PlainMsg::PairReject { reason } => assert_eq!(reason, "busy"),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn binary_codec() {
        let id = [7u8; 16];
        let payload = binary_payload(&id, 42, b"data");
        let (id2, seq, data) = parse_binary(&payload).unwrap();
        assert_eq!(id2, id);
        assert_eq!(seq, 42);
        assert_eq!(data, b"data");
        // 消耗式解析结果一致
        let (id3, seq3, data3) = parse_binary_owned(payload).unwrap();
        assert_eq!(id3, id);
        assert_eq!(seq3, 42);
        assert_eq!(data3, b"data");
        // 过短输入报错
        assert!(parse_binary_owned(vec![0u8; 19]).is_err());
    }

    #[test]
    fn hello_without_caps_is_old_version_compatible() {
        // 老版本（不带 caps 字段）的 Hello/HelloAck 必须能被新版本解析，
        // 并按「空 caps = 只支持 chacha20poly1305」处理
        let old_hello = r#"{"t":"hello","device_id":"aa","name":"旧设备","platform":"linux","ed_pk":"x","eph_pk":"y","port":41830,"ts_ms":1,"sig":"z"}"#;
        match parse_plain(old_hello.as_bytes()).unwrap() {
            PlainMsg::Hello { caps, port, .. } => {
                assert!(caps.is_empty(), "老版本无 caps 字段应默认空");
                assert_eq!(port, 41830);
            }
            _ => panic!("wrong variant"),
        }
        let old_ack = r#"{"t":"hello_ack","device_id":"bb","name":"旧设备","platform":"windows","ed_pk":"x","eph_pk":"y","ts_ms":1,"sig":"z"}"#;
        match parse_plain(old_ack.as_bytes()).unwrap() {
            PlainMsg::HelloAck { caps, port, .. } => {
                assert!(caps.is_empty());
                assert_eq!(port, 0, "老版本不带 port 按 0 处理");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn fingerprints_stable() {
        let a = fingerprint_text("abc", None);
        let b = fingerprint_text("abc", None);
        let c = fingerprint_text("abc", Some("<p>x</p>"));
        let d = fingerprint_bytes("image", b"\x89PNG");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        // 部分内容相同但整体不同时不碰撞（长度前缀防拼接歧义）
        assert_ne!(fingerprint("t", &[b"ab", b"c"]), fingerprint("t", &[b"a", b"bc"]));
    }
}
