// 配对管理：PIN 确认 + SPAKE2 交换身份
//
// 流程（发起方 I / 目标方 T）：
//  1. I→T PairHello{nonce_i, ed_pk_i, sig}          —— 身份材料交换
//  2. T→I PairHelloAck{nonce_t, ed_pk_t, sig}       —— 双方可派生相同 PIN 并展示
//  3. 双方用户确认 PIN 后：
//     I→T PairBegin{spake_a} ; T→I PairChallenge{spake_b}（密码 = PIN）
//  4. 双方 finish 得 spake_key，通道内交换 PairIdentity{AEAD(身份载荷)}
//  5. 校验通过 → 双方持久化对方公钥 → PairDone
use crate::i18n::tr;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use crate::error::{AppError, AppResult};
use crate::identity::Identity;
use crate::net::crypto::{
    b64_decode, b64_encode, derive_pin, pair_open, pair_seal, pair_start, random_nonce,
};
use crate::net::protocol::{codec, IdentityPayload, PlainMsg};
use crate::peers::{now_ms, PairedPeer, PeerStore};
use crate::state::Core;

pub const PAIR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
pub const STEP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// E2E 联调开关：SYNCWAVE_E2E_AUTOPAIR=1 时自动接受配对请求（仅多实例自动化测试用）
fn e2e_autopair() -> bool {
    cfg!(feature = "e2e") && crate::config::multi_instance_enabled()
        && matches!(std::env::var("SYNCWAVE_E2E_AUTOPAIR").as_deref(), Ok("1") | Ok("true"))
}

#[derive(Debug)]
pub struct IncomingPairing {
    pub request_id: String,
    pub peer_device_id: String,
    pub peer_name: String,
    pub pin: String,
    pub respond: oneshot::Sender<bool>,
}

#[derive(Debug)]
pub struct OutgoingConfirm {
    pub request_id: String,
    pub peer_device_id: String,
    pub peer_name: String,
    pub pin: String,
    pub respond: oneshot::Sender<bool>,
}

#[derive(Default)]
pub struct PairingManager {
    /// 目标方：等待用户接受
    pub incoming: Mutex<Option<IncomingPairing>>,
    /// 发起方：等待用户确认 PIN
    pub outgoing: Mutex<Option<OutgoingConfirm>>,
}

impl PairingManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// UI 命令：回应收到的配对请求；返回是否找到匹配的挂起请求
    pub fn respond_incoming(&self, request_id: &str, accept: bool) -> bool {
        let mut guard = self.incoming.lock().unwrap();
        if let Some(p) = guard.take() {
            if p.request_id == request_id {
                let _ = p.respond.send(accept);
                return true;
            }
            *guard = Some(p);
        }
        false
    }

    /// UI 命令：确认发起方 PIN
    pub fn respond_outgoing(&self, request_id: &str, accept: bool) -> bool {
        let mut guard = self.outgoing.lock().unwrap();
        if let Some(p) = guard.take() {
            if p.request_id == request_id {
                let _ = p.respond.send(accept);
                return true;
            }
            *guard = Some(p);
        }
        false
    }
}

fn sign_material(prefix: &[u8], nonce: &[u8], ed_pk: &[u8; 32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(prefix.len() + 48);
    m.extend_from_slice(prefix);
    m.extend_from_slice(nonce);
    m.extend_from_slice(ed_pk);
    m
}

fn sign_idpair(id: &Identity, spake_a: &[u8], spake_b: &[u8]) -> String {
    let mut m = b"ds-idpair".to_vec();
    m.extend_from_slice(spake_a);
    m.extend_from_slice(spake_b);
    b64_encode(&id.sign(&m))
}

fn verify_idpair_sig(
    ed_pk: &[u8; 32],
    spake_a: &[u8],
    spake_b: &[u8],
    sig_b64: &str,
) -> AppResult<()> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let mut m = b"ds-idpair".to_vec();
    m.extend_from_slice(spake_a);
    m.extend_from_slice(spake_b);
    let vk = VerifyingKey::from_bytes(ed_pk)?;
    let sig = b64_decode(sig_b64)?;
    vk.verify(&m, &Signature::from_bytes(&sig[..64].try_into().map_err(|_| AppError::protocol("sig 长度"))?))
        .map_err(|_| AppError::protocol(tr("身份签名无效", "Invalid identity signature")))
}

async fn read_plain<R: tokio::io::AsyncRead + Unpin>(
    r: &mut R,
) -> AppResult<PlainMsg> {
    let frame = codec::read_frame(r).await?;
    if frame.flags != crate::net::protocol::FrameFlags::PLAIN {
        return Err(AppError::protocol("配对阶段收到非明文帧"));
    }
    codec::parse_plain(&frame.payload)
}

async fn write_plain<W: tokio::io::AsyncWrite + Unpin>(
    w: &mut W,
    msg: &PlainMsg,
) -> AppResult<()> {
    codec::write_frame(
        w,
        crate::net::protocol::FrameFlags::PLAIN,
        &codec::plain_json(msg)?,
    )
    .await
}

fn identity_payload_of(id: &Identity, name: &str, spake_a: &[u8], spake_b: &[u8]) -> IdentityPayload {
    IdentityPayload {
        device_id: id.device_id_hex(),
        name: name.to_string(),
        platform: std::env::consts::OS.to_string(),
        ed_pk: b64_encode(&id.ed_public_bytes()),
        sig: sign_idpair(id, spake_a, spake_b),
    }
}

fn persist_peer(peers: &PeerStore, payload: &IdentityPayload, fingerprint: String) -> AppResult<()> {
    peers.upsert(PairedPeer {
        device_id: payload.device_id.clone(),
        ed_pk: payload.ed_pk.clone(),
        name: payload.name.clone(),
        platform: payload.platform.clone(),
        fingerprint,
        paired_at_ms: now_ms(),
        last_sync_ms: 0,
        last_addrs: Vec::new(),
    })
}

// ---------------- 目标方（接收 PairHello） ----------------

pub async fn handle_incoming_pairing(
    core: Arc<Core>,
    socket: tokio::net::TcpStream,
    hello: PlainMsg,
) -> AppResult<()> {
    let PlainMsg::PairHello {
        device_id,
        name,
        platform: _,
        nonce,
        ed_pk,
        sig,
    } = hello
    else {
        return Err(AppError::protocol("配对首消息类型错误"));
    };

    // 校验发起方材料
    let peer_ed_pk: [u8; 32] = b64_decode(&ed_pk)?
        .try_into()
        .map_err(|_| AppError::protocol("ed_pk 长度错误"))?;
    let peer_nonce = b64_decode(&nonce)?;
    verify_hello_material(&peer_ed_pk, &device_id, &peer_nonce, &sig, b"ds-pair1")?;

    if core.peers.is_paired(&device_id) {
        let mut s = socket;
        let _ = write_plain(
            &mut s,
            &PlainMsg::PairReject {
                reason: "已配对".into(),
            },
        )
        .await;
        return Err(AppError::protocol(tr("设备已配对", "Already paired")));
    }

    // 我方材料 + PIN
    let my_nonce = random_nonce();
    let pin = derive_pin(&peer_nonce, &my_nonce, &peer_ed_pk, &core.identity.ed_public_bytes());
    let fingerprint = crate::identity::fingerprint_of(&peer_ed_pk);

    let (mut reader, mut writer) = tokio::io::split(socket);

    write_plain(
        &mut writer,
        &PlainMsg::PairHelloAck {
            device_id: core.device_id_hex(),
            name: core.device_name(),
            platform: std::env::consts::OS.to_string(),
            nonce: b64_encode(&my_nonce),
            ed_pk: b64_encode(&core.identity.ed_public_bytes()),
            sig: b64_encode(&core.identity.sign(&sign_material(
                b"ds-pair2",
                &my_nonce,
                &core.identity.ed_public_bytes(),
            ))),
        },
    )
    .await?;

    // 展示确认弹窗
    let request_id = uuid::Uuid::new_v4().to_string();

    // 等待用户决定
    let (tx, rx) = oneshot::channel();
    *core.pairing.incoming.lock().unwrap() = Some(IncomingPairing {
        request_id: request_id.clone(),
        peer_device_id: device_id.clone(),
        peer_name: name.clone(),
        pin: pin.clone(),
        respond: tx,
    });
    core.emit_devices();
    core.notify(tr("收到配对请求", "Pairing request"), &tr_format!("「{name}」请求配对 · PIN {pin}（在托盘菜单中确认）", "{name} wants to pair · PIN {pin}. Confirm in the tray menu."));
    if e2e_autopair() {
        log::info!("E2E 自动配对：自动接受来自 {name} 的请求");
        let _ = core.pairing.respond_incoming(&request_id, true);
    }

    let accepted = match tokio::time::timeout(PAIR_TIMEOUT, rx).await {
        Ok(Ok(true)) => true,
        _ => false,
    };
    // 清理挂起状态（若未被命令消费）
    core.pairing.incoming.lock().unwrap().take_if(|p| p.request_id == request_id);
    core.emit_devices();
    if !accepted {
        write_plain(&mut writer, &PlainMsg::PairReject { reason: "对方拒绝了配对".into() }).await?;
        return Ok(());
    }

    // 第二阶段：SPAKE
    let (side_b, spake_b) = pair_start(false, &pin);
    write_plain(&mut writer, &PlainMsg::PairChallenge { spake: b64_encode(&spake_b) }).await?;

    let msg = tokio::time::timeout(STEP_TIMEOUT, read_plain(&mut reader)).await??;
    let PlainMsg::PairBegin { spake } = msg else {
        return Err(AppError::protocol("期待 PairBegin"));
    };
    let spake_a = b64_decode(&spake)?;
    let key = side_b.finish(&spake_a)?;

    // 接收对方身份（加密）
    let msg = tokio::time::timeout(STEP_TIMEOUT, read_plain(&mut reader)).await??;
    let PlainMsg::PairIdentity { nonce: _, ct } = msg else {
        return Err(AppError::protocol("期待 PairIdentity"));
    };
    let pt = pair_open(&key, true, &b64_decode(&ct)?.as_slice())?;
    let payload: IdentityPayload = serde_json::from_slice(&pt)?;
    verify_idpair_sig(&peer_ed_pk, &spake_a, &spake_b, &payload.sig)?;
    if payload.device_id != device_id || payload.ed_pk != ed_pk {
        return Err(AppError::protocol(tr("配对身份不一致", "Pairing identity mismatch")));
    }

    // 回送我方身份
    let mine = identity_payload_of(&core.identity, &core.device_name(), &spake_a, &spake_b);
    let mine_ct = pair_seal(&key, false, &serde_json::to_vec(&mine)?)?;
    write_plain(
        &mut writer,
        &PlainMsg::PairIdentity {
            nonce: String::new(),
            ct: b64_encode(&mine_ct),
        },
    )
    .await?;

    // 完成信号
    let msg = tokio::time::timeout(STEP_TIMEOUT, read_plain(&mut reader)).await??;
    if !matches!(msg, PlainMsg::PairDone {}) {
        return Err(AppError::protocol("期待 PairDone"));
    }

    persist_peer(&core.peers, &payload, fingerprint)?;
    core.notify(tr("配对成功", "Paired successfully"), &tr_format!("已与「{name}」配对，剪贴板将自动同步", "Paired with {name}."));
    core.emit_devices();
    Ok(())
}

// ---------------- 发起方 ----------------

pub async fn start_pairing_outgoing(core: Arc<Core>, device_id: &str) -> AppResult<String> {
    if core.peers.is_paired(device_id) {
        return Err(AppError::Other(tr("设备已配对", "Already paired").into()));
    }
    let dev = core
        .registry
        .get(device_id)
        .ok_or_else(|| AppError::UnknownDevice(tr("设备不在线", "Device offline").into()))?;
    // 同一台设备可能同时有局域网与 Tailscale 地址，依次尝试
    let mut stream = None;
    let mut last_err: Option<AppError> = None;
    for addr in dev.candidates() {
        match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::net::TcpStream::connect(&addr),
        )
        .await
        {
            Ok(Ok(s)) => {
                stream = Some(s);
                break;
            }
            Ok(Err(e)) => last_err = Some(AppError::net(tr_format!("连接 {addr} 失败: {e}", "Could not connect to {addr}: {e}"))),
            Err(_) => last_err = Some(AppError::net(tr_format!("连接 {addr} 超时", "Connection to {addr} timed out"))),
        }
    }
    let stream = stream.ok_or_else(|| {
        last_err.unwrap_or_else(|| AppError::UnknownDevice(tr("设备不在线", "Device offline").into()))
    })?;

    let my_nonce = random_nonce();
    let (mut reader, mut writer) = tokio::io::split(stream);

    write_plain(
        &mut writer,
        &PlainMsg::PairHello {
            device_id: core.device_id_hex(),
            name: core.device_name(),
            platform: std::env::consts::OS.to_string(),
            nonce: b64_encode(&my_nonce),
            ed_pk: b64_encode(&core.identity.ed_public_bytes()),
            sig: b64_encode(&core.identity.sign(&sign_material(
                b"ds-pair1",
                &my_nonce,
                &core.identity.ed_public_bytes(),
            ))),
        },
    )
    .await?;

    let msg = tokio::time::timeout(STEP_TIMEOUT, read_plain(&mut reader)).await??;
    let PlainMsg::PairHelloAck {
        device_id: peer_id,
        name: peer_name,
        nonce: peer_nonce_b64,
        ed_pk: peer_ed_pk_b64,
        sig: peer_sig,
        ..
    } = msg
    else {
        if let PlainMsg::PairReject { reason } = msg {
            return Err(AppError::Other(tr_format!("对方拒绝: {reason}", "Pairing declined: {reason}")));
        }
        return Err(AppError::protocol("期待 PairHelloAck"));
    };

    let peer_ed_pk: [u8; 32] = b64_decode(&peer_ed_pk_b64)?
        .try_into()
        .map_err(|_| AppError::protocol("ed_pk 长度错误"))?;
    let peer_nonce = b64_decode(&peer_nonce_b64)?;
    verify_hello_material(&peer_ed_pk, &peer_id, &peer_nonce, &peer_sig, b"ds-pair2")?;
    if peer_id != device_id {
        return Err(AppError::protocol(tr("发现的设备与应答设备不一致", "The responder did not match the discovered device")));
    }

    let pin = derive_pin(&my_nonce, &peer_nonce, &core.identity.ed_public_bytes(), &peer_ed_pk);

    // 展示发起方确认 UI
    let request_id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    *core.pairing.outgoing.lock().unwrap() = Some(OutgoingConfirm {
        request_id: request_id.clone(),
        peer_device_id: peer_id.clone(),
        peer_name: peer_name.clone(),
        pin: pin.clone(),
        respond: tx,
    });
    core.emit_devices();
    core.notify(
        tr("配对请求已发出", "Pairing request sent"),
        &tr_format!("与「{peer_name}」配对 · PIN {pin}（请核对双方 PIN，打开托盘菜单确认）", "Pair with {peer_name} · PIN {pin}. Compare both PINs and confirm in the tray menu."),
    );
    if e2e_autopair() {
        log::info!("E2E 自动配对：自动确认发往 {peer_name} 的请求");
        let _ = core.pairing.respond_outgoing(&request_id, true);
    }

    let confirmed = match tokio::time::timeout(PAIR_TIMEOUT, rx).await {
        Ok(Ok(true)) => true,
        _ => false,
    };
    core.pairing.outgoing.lock().unwrap().take_if(|p| p.request_id == request_id);
    core.emit_devices();
    if !confirmed {
        write_plain(&mut writer, &PlainMsg::PairReject { reason: "本机取消了配对".into() }).await?;
        return Ok(request_id);
    }

    // 第二阶段
    let (side_a, spake_a) = pair_start(true, &pin);
    write_plain(&mut writer, &PlainMsg::PairBegin { spake: b64_encode(&spake_a) }).await?;

    let msg = tokio::time::timeout(STEP_TIMEOUT, read_plain(&mut reader)).await??;
    let PlainMsg::PairChallenge { spake } = msg else {
        if let PlainMsg::PairReject { reason } = msg {
            return Err(AppError::Other(tr_format!("对方拒绝: {reason}", "Pairing declined: {reason}")));
        }
        return Err(AppError::protocol("期待 PairChallenge"));
    };
    let spake_b = b64_decode(&spake)?;
    let key = side_a.finish(&spake_b)?;

    let mine = identity_payload_of(&core.identity, &core.device_name(), &spake_a, &spake_b);
    let mine_ct = pair_seal(&key, true, &serde_json::to_vec(&mine)?)?;
    write_plain(
        &mut writer,
        &PlainMsg::PairIdentity {
            nonce: String::new(),
            ct: b64_encode(&mine_ct),
        },
    )
    .await?;

    let msg = tokio::time::timeout(STEP_TIMEOUT, read_plain(&mut reader)).await??;
    let PlainMsg::PairIdentity { nonce: _, ct } = msg else {
        return Err(AppError::protocol("期待 PairIdentity"));
    };
    let pt = pair_open(&key, false, &b64_decode(&ct)?.as_slice())?;
    let payload: IdentityPayload = serde_json::from_slice(&pt)?;
    verify_idpair_sig(&peer_ed_pk, &spake_a, &spake_b, &payload.sig)?;
    if payload.device_id != peer_id || payload.ed_pk != peer_ed_pk_b64 {
        return Err(AppError::protocol(tr("配对身份不一致", "Pairing identity mismatch")));
    }

    write_plain(&mut writer, &PlainMsg::PairDone {}).await?;

    let fingerprint = crate::identity::fingerprint_of(&peer_ed_pk);
    persist_peer(&core.peers, &payload, fingerprint)?;
    core.notify(tr("配对成功", "Paired successfully"), &tr_format!("已与「{peer_name}」配对，剪贴板将自动同步", "Paired with {peer_name}."));
    core.emit_devices();
    Ok(request_id)
}

/// 校验 PairHello/Ack 的签名与 device_id 绑定
fn verify_hello_material(
    ed_pk: &[u8; 32],
    device_id: &str,
    nonce: &[u8],
    sig_b64: &str,
    prefix: &[u8],
) -> AppResult<()> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let id = hex::decode(device_id)?;
    let derived = crate::identity::derive_device_id(&VerifyingKey::from_bytes(ed_pk)?);
    if id != derived {
        return Err(AppError::protocol(tr("device_id 与公钥不匹配", "Device ID does not match the public key")));
    }
    let sig = b64_decode(sig_b64)?;
    let sig: [u8; 64] = sig
        .try_into()
        .map_err(|_| AppError::protocol(tr("签名长度错误", "Invalid signature length")))?;
    let vk = VerifyingKey::from_bytes(ed_pk)?;
    vk.verify(&sign_material(prefix, nonce, ed_pk), &Signature::from_bytes(&sig))
        .map_err(|_| AppError::protocol(tr("配对签名无效", "Invalid pairing signature")))
}

// hex 工具（本地小实现）
mod hex {
    use crate::error::{AppError, AppResult};
    pub fn decode(s: &str) -> AppResult<Vec<u8>> {
        (0..s.len() / 2)
            .map(|i| {
                u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
                    .map_err(|e| AppError::protocol(format!("hex: {e}")))
            })
            .collect()
    }
}
