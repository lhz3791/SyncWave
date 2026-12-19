// 连接管理：每个已配对设备至多一条活跃会话，带规范化规则防止双向连接风暴
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use parking_lot::RwLock as PLRwLock;
use tokio::sync::mpsc;

use crate::net::protocol::Msg;

/// 心跳默认 30s 一次（可按设置里的 heartbeat_secs 调整，5~300s）。
/// 判死超时 = 2 个周期 + 15s 余量：至少要能容忍「连续丢两次 ping」，
/// 否则网络抖一下就会把健康连接判死、断开重连。
pub const DEFAULT_PING_SECS: u64 = 30;
static PING_MS: AtomicU64 = AtomicU64::new(DEFAULT_PING_SECS * 1000);
static PONG_TIMEOUT_MS: AtomicU64 = AtomicU64::new((DEFAULT_PING_SECS * 2 + 15) * 1000);

pub fn ping_interval() -> Duration {
    Duration::from_millis(PING_MS.load(Ordering::SeqCst))
}

pub fn pong_timeout() -> Duration {
    Duration::from_millis(PONG_TIMEOUT_MS.load(Ordering::SeqCst))
}

/// 按配置设置心跳周期（秒，clamp 到 5~300），同时推导判死超时
pub fn set_heartbeat_secs(secs: u64) -> u64 {
    let secs = secs.clamp(5, 300);
    PING_MS.store(secs * 1000, Ordering::SeqCst);
    PONG_TIMEOUT_MS.store((secs * 2 + 15) * 1000, Ordering::SeqCst);
    secs
}

/// 发往会话写线程的消息（有界通道提供背压）
#[derive(Debug)]
pub enum Outbound {
    Control(Msg),
    Binary {
        transfer_id: [u8; 16],
        seq: u32,
        data: Vec<u8>,
    },
    Kill,
}

pub struct PeerConn {
    pub device_id: String,
    pub name: PLRwLock<String>,
    pub platform: String,
    /// 对端是否为本连接的发起方
    pub initiator_is_peer: bool,
    pub conn_id: u64,
    /// 本会话的传输路由表（入站任务注册在这里，拉取时直接复用）
    pub ctx: Arc<crate::net::session::SessionCtx>,
    tx: mpsc::Sender<Outbound>,
    pub alive: AtomicBool,
    last_pong_ms: AtomicU64,
    /// 本会话特有状态：transfer id → 等待 TransferAck
    pub waiters: Mutex<HashMap<String, tokio::sync::oneshot::Sender<Result<(), String>>>>,
    pub closed: tokio::sync::watch::Sender<bool>,
}

impl PeerConn {
    pub fn new_channel() -> (mpsc::Sender<Outbound>, mpsc::Receiver<Outbound>) {
        mpsc::channel(64)
    }

    pub fn wrap(
        device_id: String,
        name: String,
        platform: String,
        initiator_is_peer: bool,
        conn_id: u64,
        tx: mpsc::Sender<Outbound>,
        ctx: Arc<crate::net::session::SessionCtx>,
    ) -> Arc<Self> {
        let (closed, _) = tokio::sync::watch::channel(false);
        Arc::new(Self {
            device_id,
            name: PLRwLock::new(name),
            platform,
            initiator_is_peer,
            conn_id,
            ctx,
            tx,
            alive: AtomicBool::new(true),
            last_pong_ms: AtomicU64::new(crate::peers::now_ms()),
            waiters: Mutex::new(HashMap::new()),
            closed,
        })
    }

    /// 发送控制消息；返回 false 表示连接已不可用
    pub async fn send_control(&self, m: Msg) -> bool {
        self.alive.load(Ordering::SeqCst)
            && self.tx.send(Outbound::Control(m)).await.is_ok()
    }

    /// 发送二进制块
    pub async fn send_binary(&self, transfer_id: [u8; 16], seq: u32, data: Vec<u8>) -> bool {
        self.alive.load(Ordering::SeqCst)
            && self
                .tx
                .send(Outbound::Binary {
                    transfer_id,
                    seq,
                    data,
                })
                .await
                .is_ok()
    }

    pub fn kill(&self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.closed.send(true);
        let _ = self.tx.try_send(Outbound::Kill);
        // 唤醒所有等待者（失败）
        let mut guard = self.waiters.lock().unwrap();
        for (_, w) in guard.drain() {
            let _ = w.send(Err("连接已断开".into()));
        }
    }

    pub fn touch_pong(&self) {
        self.last_pong_ms.store(crate::peers::now_ms(), Ordering::SeqCst);
    }

    pub fn since_pong(&self) -> Duration {
        let ms = self.last_pong_ms.load(Ordering::SeqCst);
        Duration::from_millis(crate::peers::now_ms().saturating_sub(ms))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && self.since_pong() < pong_timeout()
    }

    /// 注册一个等待 TransferAck 的接收端
    pub fn add_waiter(
        &self,
        key: &str,
    ) -> tokio::sync::oneshot::Receiver<Result<(), String>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.waiters.lock().unwrap().insert(key.to_string(), tx);
        rx
    }

    /// 解析等待（TransferAck 到达）
    pub fn resolve_waiter(&self, key: &str, result: Result<(), String>) {
        if let Some(w) = self.waiters.lock().unwrap().remove(key) {
            let _ = w.send(result);
        }
    }

    /// 放弃等待（超时/发送失败后清理，避免 oneshot 条目泄漏）
    pub fn drop_waiter(&self, key: &str) {
        self.waiters.lock().unwrap().remove(key);
    }
}

#[derive(Debug, PartialEq)]
pub enum RegisterOutcome {
    /// 新连接已注册
    Accepted,
    /// 新连接替换了旧连接
    Replaced,
    /// 已有更规范的连接，新连接被丢弃
    Dropped,
}

#[derive(Default)]
pub struct ConnMan {
    conns: RwLock<HashMap<String, Arc<PeerConn>>>,
    next_id: AtomicU64,
}

impl ConnMan {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next_conn_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn get(&self, device_id: &str) -> Option<Arc<PeerConn>> {
        self.conns.read().unwrap().get(device_id).cloned()
    }

    pub fn online_ids(&self) -> Vec<String> {
        self.conns.read().unwrap().keys().cloned().collect()
    }

    pub fn all(&self) -> Vec<Arc<PeerConn>> {
        self.conns.read().unwrap().values().cloned().collect()
    }

    /// 注册会话。规范化规则：由 device_id 较小的一方发起的连接是“规范连接”。
    /// 已有存活的规范连接时，非规范新连接被丢弃。
    pub fn register(&self, conn: Arc<PeerConn>, my_id: &str) -> RegisterOutcome {
        let mut guard = self.conns.write().unwrap();
        if let Some(old) = guard.get(&conn.device_id) {
            let old_canonical = canonical(&old.initiator_is_peer, &old.device_id, my_id);
            let new_canonical = canonical(&conn.initiator_is_peer, &conn.device_id, my_id);
            if old.is_alive() && old_canonical && !new_canonical {
                // 已有更好的连接
                conn.kill();
                return RegisterOutcome::Dropped;
            }
            old.kill();
            guard.insert(conn.device_id.clone(), conn);
            return RegisterOutcome::Replaced;
        }
        guard.insert(conn.device_id.clone(), conn);
        RegisterOutcome::Accepted
    }

    /// 仅当持有的是该会话时才移除（防止误删新会话）
    pub fn remove(&self, device_id: &str, conn_id: u64) {
        let mut guard = self.conns.write().unwrap();
        if let Some(c) = guard.get(device_id) {
            if c.conn_id == conn_id {
                guard.remove(device_id);
            }
        }
    }

    pub fn remove_all(&self) {
        let mut guard = self.conns.write().unwrap();
        for c in guard.values() {
            c.kill();
        }
        guard.clear();
    }
}

fn canonical(initiator_is_peer: &bool, peer_id: &str, my_id: &str) -> bool {
    if *initiator_is_peer {
        peer_id < my_id
    } else {
        my_id < peer_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_conn(id: &str, initiator_is_peer: bool) -> Arc<PeerConn> {
        let (tx, _rx) = PeerConn::new_channel();
        PeerConn::wrap(
            id.into(),
            "测试".into(),
            "linux".into(),
            initiator_is_peer,
            1,
            tx,
            Arc::new(crate::net::session::SessionCtx::new()),
        )
    }

    #[test]
    fn register_and_canonical_rule() {
        let man = ConnMan::new();
        let my = "aa";
        // 对端 id 较小 → 对端发起才是规范
        let peer_smaller = "09";
        let c1 = make_conn(peer_smaller, true);
        assert_eq!(man.register(c1.clone(), my), RegisterOutcome::Accepted);
        // 又来一条非规范（我发起）→ 丢弃
        let c2 = make_conn(peer_smaller, false);
        assert_eq!(man.register(c2, my), RegisterOutcome::Dropped);
        // 规范连接到达 → 替换
        let c3 = make_conn(peer_smaller, true);
        assert_eq!(man.register(c3, my), RegisterOutcome::Replaced);
        assert_eq!(man.get(peer_smaller).unwrap().conn_id, 1);
    }

    #[test]
    fn remove_only_matching_generation() {
        let man = ConnMan::new();
        let c1 = make_conn("bb", true);
        man.register(c1, "xx");
        man.remove("bb", 999); // 代际不符 → 不删
        assert!(man.get("bb").is_some());
        man.remove("bb", 1);
        assert!(man.get("bb").is_none());
    }

    #[test]
    fn waiter_resolution() {
        let c = make_conn("cc", true);
        let mut rx = c.add_waiter("batch1");
        c.resolve_waiter("batch1", Ok(()));
        assert!(rx.try_recv().unwrap().is_ok());
        // 二次解析无效果
        c.resolve_waiter("batch1", Err("x".into()));
    }

    #[test]
    fn kill_notifies_waiters() {
        let man = ConnMan::new();
        let c = make_conn("dd", true);
        man.register(c.clone(), "xx");
        let mut rx = c.add_waiter("t");
        c.kill();
        // kill 唤醒等待者：收到错误结果或通道关闭
        match rx.try_recv() {
            Ok(Err(_)) => {}
            Err(_) => {}
            other => panic!("期望错误或关闭，得到 {other:?}"),
        }
    }

    #[test]
    fn heartbeat_timeout_scales_with_interval() {
        // 判死超时必须大于两个周期，否则网络抖一下就会把健康连接判死
        for secs in [5u64, 15, 30, 60, 300] {
            assert_eq!(set_heartbeat_secs(secs), secs);
            assert_eq!(ping_interval(), Duration::from_secs(secs));
            let timeout = pong_timeout();
            assert!(
                timeout > ping_interval() * 2,
                "{secs}s 心跳的判死超时 {timeout:?} 应能容忍两次丢包"
            );
            assert_eq!(timeout, Duration::from_secs(secs * 2 + 15));
        }
        // 越界值被夹住，不会出现 0 或离谱的大值
        assert_eq!(set_heartbeat_secs(0), 5);
        assert_eq!(set_heartbeat_secs(9_999), 300);
        set_heartbeat_secs(DEFAULT_PING_SECS);
    }

    #[test]
    fn is_alive_tracks_pong_timeout() {
        set_heartbeat_secs(5);
        let (tx, _rx) = PeerConn::new_channel();
        let conn = PeerConn::wrap(
            "aa".into(),
            "A".into(),
            "linux".into(),
            false,
            1,
            tx,
            Arc::new(crate::net::session::SessionCtx::new()),
        );
        assert!(conn.is_alive(), "刚建立的连接应视为存活");
        // 很久没收到 pong（超过当前判死超时）→ 不再算存活
        conn.last_pong_ms.store(
            crate::peers::now_ms().saturating_sub(pong_timeout().as_millis() as u64 + 1_000),
            Ordering::SeqCst,
        );
        assert!(!conn.is_alive());
        conn.touch_pong();
        assert!(conn.is_alive());
        set_heartbeat_secs(DEFAULT_PING_SECS);
    }
}
