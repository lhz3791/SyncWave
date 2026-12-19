// mDNS 发现：广播自身 + 浏览邻居 + 设备注册表
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::error::{AppError, AppResult};
use crate::peers::now_ms;

pub const SERVICE_TYPE: &str = "_datashare._tcp.local.";
// mDNS 记录刷新周期约 1~2 分钟，这里留足余量，避免设备在两次刷新之间"凭空消失"
const STALE_MS: u64 = 600_000;

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredDevice {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub fingerprint: String,
    /// 首选地址 "ip:port"（局域网优先）
    pub addr: String,
    /// 备用地址（如 Tailscale 100.x）：首选不可达时依次尝试
    #[serde(default)]
    pub alt_addrs: Vec<String>,
    /// 发现来源：mdns / tailscale（排查与界面提示用）
    #[serde(default)]
    pub via: String,
    pub last_seen_ms: u64,
}

impl DiscoveredDevice {
    /// 依次尝试的地址候选：首选（局域网/已刷新）在前，Tailscale 等备用地址在后
    pub fn candidates(&self) -> Vec<String> {
        let mut out = vec![self.addr.clone()];
        for a in &self.alt_addrs {
            if !a.is_empty() && !out.contains(a) {
                out.push(a.clone());
            }
        }
        out
    }
}

/// Tailscale/CGNAT 地址段 100.64.0.0/10：组播到不了对端，但 TCP 往往可达
pub fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

pub fn is_tailnet_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if is_tailnet_ipv4(v4))
}

/// "ip:port" 是否落在 Tailscale 网段（只用于地址排序，解析失败按非 Tailscale 处理）
pub fn addr_is_tailnet(addr: &str) -> bool {
    addr.rsplit_once(':')
        .and_then(|(h, _)| h.parse::<IpAddr>().ok())
        .map(is_tailnet_ip)
        .unwrap_or(false)
}

/// 本机 Tailscale 地址（mDNS 不往这些接口发，但探测需要知道哪些是自己的）
pub fn local_tailnet_ipv4s() -> Vec<Ipv4Addr> {
    let mut v4: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| match a.addr.ip() {
            IpAddr::V4(ip) if is_tailnet_ipv4(ip) => Some(ip),
            _ => None,
        })
        .collect();
    v4.sort();
    v4.dedup();
    v4
}

#[derive(Default)]
pub struct DeviceRegistry {
    inner: RwLock<HashMap<String, DiscoveredDevice>>,
}

impl DeviceRegistry {
    /// 写入/合并发现结果。同一设备可能同时被 mDNS（局域网）和 Tailscale 探测到：
    /// 主地址取局域网（不经 Tailscale 转发，延迟更低），Tailscale 地址作备用。
    /// 每类地址只保留最近一条，网络切换后旧网段的地址会自动被替换。
    pub fn upsert(&self, dev: DiscoveredDevice) {
        let mut guard = self.inner.write().unwrap();
        match guard.get_mut(&dev.device_id) {
            Some(old) => {
                let (addr, alt) = merge_addrs(old, &dev);
                old.name = dev.name;
                old.platform = dev.platform;
                old.fingerprint = dev.fingerprint;
                old.addr = addr;
                old.alt_addrs = alt;
                old.via = dev.via;
                old.last_seen_ms = dev.last_seen_ms;
            }
            None => {
                guard.insert(dev.device_id.clone(), dev);
            }
        }
    }

    pub fn get(&self, device_id: &str) -> Option<DiscoveredDevice> {
        self.inner.read().unwrap().get(device_id).cloned()
    }

    pub fn remove(&self, device_id: &str) -> Option<DiscoveredDevice> {
        self.inner.write().unwrap().remove(device_id)
    }

    pub fn all(&self) -> Vec<DiscoveredDevice> {
        self.inner.read().unwrap().values().cloned().collect()
    }

    pub fn prune_stale(&self) -> Vec<String> {
        let now = now_ms();
        let mut removed = Vec::new();
        let mut guard = self.inner.write().unwrap();
        guard.retain(|id, d| {
            let keep = now.saturating_sub(d.last_seen_ms) < STALE_MS;
            if !keep {
                log::info!("mDNS 设备超时移除: {}", &id[..8.min(id.len())]);
                removed.push(id.clone());
            }
            keep
        });
        drop(guard);
        removed
    }
}

/// 是否为不适合跑 mDNS 的虚拟/内部接口。
/// 这些接口上的组播到不了真实网段，但每个接口 socket 都会收到组播查询副本
/// 并各自触发一次应答（自问自答/空应答风暴的放大器），必须跳过。
pub fn is_virtual_intf(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // 环回必须精确匹配，避免误伤 Windows 的 "Local Area Connection"
    let base = n.split(':').next().unwrap_or(&n);
    if base == "lo" || base == "lo0" {
        return true;
    }
    // Linux/macOS 按名称前缀判
    const PREFIXES: &[&str] = &[
        "docker", "podman", "veth", "br-", "bridge", "virbr", "vnet", "tailscale", "wg", "tun",
        "tap", "zt", "vmnet", "awdl", "llw", "utun", "anpi",
    ];
    if PREFIXES.iter().any(|p| n.starts_with(p)) {
        return true;
    }
    // Windows 接口名是描述性的，按关键词判
    const TOKENS: &[&str] = &[
        "vethernet", "loopback", "tailscale", "vmware", "virtualbox", "hyper-v", "wsl", "bluetooth",
    ];
    TOKENS.iter().any(|t| n.contains(t))
}

/// 本机首个非环回 IPv4（mDNS 广播兜底用；addr_auto 模式下可不依赖）
pub fn primary_local_ipv4() -> Option<Ipv4Addr> {
    local_ipv4_addrs().into_iter().next()
}

/// 本机所有可用 IPv4（只取物理网卡，去掉环回 / 169.254 / 虚拟接口），按"更像主网卡"排序
pub fn local_ipv4_addrs() -> Vec<Ipv4Addr> {
    let mut v4: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| !is_virtual_intf(&a.name))
        .filter_map(|a| match a.addr.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() => {
                Some(ip)
            }
            _ => None,
        })
        .collect();
    // 私有网段优先（192.168/10/172.16-31），其余次之
    v4.sort_by_key(|ip| {
        let o = ip.octets();
        let private = o[0] == 192 && o[1] == 168
            || o[0] == 10
            || (o[0] == 172 && (16..=31).contains(&o[1]));
        !private
    });
    v4.dedup();
    v4
}

/// 广播用 TXT 属性（注册与改名重播报共用）
pub fn self_props(self_id: &str, self_name: &str, fingerprint: &str) -> HashMap<String, String> {
    [
        ("id".to_string(), self_id.to_string()),
        ("name".to_string(), self_name.to_string()),
        ("pf".to_string(), std::env::consts::OS.to_string()),
        ("fp".to_string(), fingerprint.to_string()),
        // 兜底地址提示：部分平台只广播 IPv6 时，对端可用这里的 IPv4 直连
        (
            "ip".to_string(),
            local_ipv4_addrs()
                .iter()
                .map(|ip| ip.to_string())
                .collect::<Vec<_>>()
                .join(","),
        ),
    ]
    .into_iter()
    .collect()
}

/// 往地址列表里加一条可用地址：同一类（局域网 / Tailscale）只保留最新一条，最多两条。
/// 局域网地址永远排前面（优先直连，不绕 Tailscale 转发）。
pub fn merge_addr_list(list: &mut Vec<String>, addr: &str) {
    if addr.is_empty() {
        return;
    }
    let tailnet = addr_is_tailnet(addr);
    list.retain(|a| a.is_empty() == false && addr_is_tailnet(a) != tailnet);
    if tailnet {
        list.push(addr.to_string());
    } else {
        list.insert(0, addr.to_string());
    }
}

/// 合并新旧发现结果的地址：局域网主地址优先，Tailscale 备用；每类只留最近的一条
fn merge_addrs(old: &DiscoveredDevice, new: &DiscoveredDevice) -> (String, Vec<String>) {
    let mut list: Vec<String> = Vec::new();
    // 先旧后新：同类地址后写的（更新鲜的发现结果）覆盖前面的
    for a in old.candidates().iter().chain(new.candidates().iter()) {
        merge_addr_list(&mut list, a);
    }
    match list.split_first() {
        Some((first, rest)) => (first.clone(), rest.to_vec()),
        None => (old.addr.clone(), Vec::new()),
    }
}

/// 常驻部分：只注册自身（应答别人的查询），**不发起浏览**。
/// 注册几乎零开销，而且是「对端能找到我们」的前提；浏览/探测改由 `browse_burst` 按需触发。
pub fn spawn_advertiser(
    self_id: String,
    self_name: String,
    fingerprint: String,
    port: u16,
) -> AppResult<mdns_sd::ServiceDaemon> {
    use mdns_sd::{ServiceDaemon, ServiceInfo};

    let daemon = ServiceDaemon::new().map_err(|e| AppError::Mdns(format!("mDNS 启动失败: {e}")))?;

    // mDNS 只留在物理网卡上：禁用 docker/veth/tailscale 等虚拟接口。
    // 必须在 register/browse 之前下发，daemon 按 FIFO 顺序处理命令。
    // 若所有接口都被判为虚拟（如纯容器环境），跳过过滤保持默认行为，避免发现失效。
    let itfs = if_addrs::get_if_addrs().unwrap_or_default();
    let mut physical = 0usize;
    let mut disabled = Vec::new();
    for itf in &itfs {
        if is_virtual_intf(&itf.name) {
            if !disabled.contains(&itf.name) {
                if let Err(e) = daemon.disable_interface(&itf.name) {
                    log::debug!("mDNS 禁用接口 {} 失败: {e}", itf.name);
                }
                disabled.push(itf.name.clone());
            }
        } else {
            physical += 1;
        }
    }
    // IPv6 全局禁用：本应用发现/连接只走 IPv4（A 记录 + TXT ip 兜底），
    // 而 0.21 的 v6 发送在多接口主机上会按内核组播路由洪泛到所有接口，
    // 造成每周期上百个重复包；v4 的 set_multicast_if 路径实测无此问题。
    if let Err(e) = daemon.disable_interface(mdns_sd::IfKind::IPv6) {
        log::debug!("mDNS 禁用 IPv6 失败: {e}");
    }
    if physical == 0 {
        log::info!("mDNS 未识别到物理网卡，保留全部接口");
    } else {
        log::info!(
            "mDNS 已限定物理网卡（跳过 {} 个虚拟接口）",
            disabled.len()
        );
        log::debug!("mDNS 跳过的接口: {}", disabled.join(", "));
    }

    let props = self_props(&self_id, &self_name, &fingerprint);

    let instance = format!("ds-{}", &self_id[..12.min(self_id.len())]);
    let service = ServiceInfo::new(
        SERVICE_TYPE,
        &instance,
        &format!("{instance}.local."),
        "",
        port,
        props,
    )
    .map_err(|e| AppError::Mdns(format!("ServiceInfo: {e}")))?
    .enable_addr_auto();

    daemon
        .register(service)
        .map_err(|e| AppError::Mdns(format!("mDNS 注册失败: {e}")))?;

    Ok(daemon)
}

/// 按需浏览："开窗/重连失败/网络变化"时调一次，收 `dur` 时长的应答后停掉浏览。
/// 阻塞调用（std 的 Receiver + recv_timeout），放到 `spawn_blocking` 里执行。
/// 这样后台就没有常驻的周期查询，局域网仍然能“被对端发现”（因为注册一直在）。
pub fn browse_burst(
    daemon: &mdns_sd::ServiceDaemon,
    self_id: &str,
    dur: Duration,
    on_resolved: &(dyn Fn(DiscoveredDevice) + Send + Sync),
) -> AppResult<()> {
    use mdns_sd::ServiceEvent;

    let receiver = daemon
        .browse(SERVICE_TYPE)
        .map_err(|e| AppError::Mdns(format!("mDNS browse 失败: {e}")))?;
    let deadline = Instant::now() + dur;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(200))) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                if let Some(dev) = device_from_resolved(&info, self_id) {
                    on_resolved(dev);
                }
            }
            Ok(_) => {}
            Err(mdns_sd::RecvTimeoutError::Timeout) => {}
            Err(mdns_sd::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = daemon.stop_browse(SERVICE_TYPE);
    Ok(())
}

/// mDNS 应答 → 设备条目（挑选可用 IPv4，跳过自己与非法记录）
fn device_from_resolved(
    info: &mdns_sd::ResolvedService,
    self_id: &str,
) -> Option<DiscoveredDevice> {
    let get = |k: &str| info.get_property_val_str(k).unwrap_or("").to_string();
    let id = get("id");
    if id.len() != 32 || id == self_id {
        return None;
    }
    // 优先 A 记录；部分平台（实测 Windows）只广播 IPv6，这时用 TXT 里的 ip 兜底
    let mut candidates: Vec<Ipv4Addr> = info.get_addresses_v4().into_iter().collect();
    if candidates.is_empty() {
        if let Some(list) = info.get_property_val_str("ip") {
            candidates = list
                .split(',')
                .filter_map(|s| s.trim().parse::<Ipv4Addr>().ok())
                .collect();
        }
    }
    let Some(ip) = pick_best_ipv4(&candidates) else {
        log::debug!(
            "跳过无可用 IPv4 的设备: id={} addrs={:?}",
            &id[..8.min(id.len())],
            info.get_addresses()
        );
        return None;
    };
    let addr = SocketAddr::new(IpAddr::V4(ip), info.get_port());
    Some(DiscoveredDevice {
        device_id: id,
        name: {
            let n = get("name");
            if n.is_empty() { "未知设备".into() } else { n }
        },
        platform: get("pf"),
        fingerprint: get("fp"),
        addr: addr.to_string(),
        alt_addrs: Vec::new(),
        via: "mdns".into(),
        last_seen_ms: now_ms(),
    })
}

/// 选一个和本机同网段（/24）的地址，否则取第一个
fn pick_best_ipv4(candidates: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    if candidates.is_empty() {
        return None;
    }
    let mine = local_ipv4_addrs();
    for c in candidates {
        let co = c.octets();
        if mine.iter().any(|m| {
            let mo = m.octets();
            mo[0] == co[0] && mo[1] == co[1] && mo[2] == co[2]
        }) {
            return Some(*c);
        }
    }
    Some(candidates[0])
}

/// 周期清理过期设备，返回是否发生变更
pub fn sweep(registry: &DeviceRegistry) -> bool {
    let removed = registry.prune_stale();
    !removed.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_upsert_and_prune() {
        let reg = DeviceRegistry::default();
        reg.upsert(DiscoveredDevice {
            device_id: "aa".into(),
            name: "A".into(),
            platform: "linux".into(),
            fingerprint: "FP".into(),
            addr: "192.168.1.2:41830".into(),
            alt_addrs: Vec::new(),
            via: "mdns".into(),
            last_seen_ms: now_ms(),
        });
        reg.upsert(DiscoveredDevice {
            device_id: "bb".into(),
            name: "B".into(),
            platform: "linux".into(),
            fingerprint: "FP".into(),
            addr: "192.168.1.3:41830".into(),
            alt_addrs: Vec::new(),
            via: "mdns".into(),
            last_seen_ms: now_ms() - STALE_MS - 1,
        });
        assert_eq!(reg.all().len(), 2);
        let changed = sweep(&reg);
        assert!(changed);
        assert_eq!(reg.all().len(), 1);
        assert!(reg.get("aa").is_some());
        assert!(reg.get("bb").is_none());
    }

    #[test]
    fn primary_ip_not_loopback() {
        // 在无网环境可能为 None，只验证不 panic
        let _ = primary_local_ipv4();
    }

    #[test]
    fn virtual_intf_detection() {
        for v in [
            "lo",
            "lo0",
            "lo:1",
            "docker0",
            "veth8af3b4e",
            "br-6d0d8335a4f9",
            "virbr0",
            "vnet0",
            "bridge0",
            "podman0",
            "tailscale0",
            "wg0",
            "tun0",
            "utun5",
            "zt7nnswd2q3",
            "vmnet8",
            "awdl0",
            "llw0",
            "anpi0",
            "vEthernet (WSL)",
            "Loopback Pseudo-Interface 1",
            "VMware Network Adapter VMnet1",
            "VirtualBox Host-Only Network",
            "Tailscale Tunnel",
            "Bluetooth Device (Personal Area Network)",
        ] {
            assert!(is_virtual_intf(v), "{v} 应判为虚拟接口");
        }
        for p in [
            "wlp0s20f3",
            "enp3s0",
            "eth0",
            "en0",
            "wlan0",
            "ens33",
            "WLAN",
            "Ethernet",
            "以太网",
            "Local Area Connection",
        ] {
            assert!(!is_virtual_intf(p), "{p} 不应判为虚拟接口");
        }
    }

    #[test]
    fn local_ipv4_addrs_excludes_virtual() {        // 本机有 docker(172.17.0.1) 和 tailscale(100.64/10) 接口，过滤后不应出现
        let addrs = local_ipv4_addrs();
        for ip in addrs {
            assert!(!ip.is_loopback());
            let o = ip.octets();
            assert!(
                !(o[0] == 172 && o[1] == 17),
                "docker 网段地址 {ip} 不应出现在 TXT 兜底里"
            );
            assert!(
                !(o[0] == 100 && (64..=127).contains(&o[1])),
                "tailscale 地址 {ip} 不应出现在 TXT 兜底里"
            );
        }
    }

    fn dev(addr: &str, via: &str) -> DiscoveredDevice {
        DiscoveredDevice {
            device_id: "aa".into(),
            name: "A".into(),
            platform: "linux".into(),
            fingerprint: "FP".into(),
            addr: addr.into(),
            alt_addrs: Vec::new(),
            via: via.into(),
            last_seen_ms: now_ms(),
        }
    }

    #[test]
    fn tailnet_ip_detection() {
        assert!(is_tailnet_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailnet_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(100, 63, 0, 1)));
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(addr_is_tailnet("100.64.0.3:41830"));
        assert!(!addr_is_tailnet("192.0.2.1:41830"));
        assert!(!addr_is_tailnet("不是地址"));
    }

    const TAIL: &str = "100.64.0.2:41830";
    const LAN: &str = "192.0.2.1:41830";

    #[test]
    fn registry_merges_lan_and_tailnet() {
        let reg = DeviceRegistry::default();
        // 先经 Tailscale 发现
        reg.upsert(dev(TAIL, "tailscale"));
        assert_eq!(reg.get("aa").unwrap().candidates(), vec![TAIL]);
        // 再经 mDNS 发现：局域网地址变主，Tailscale 保留作备用
        reg.upsert(dev(LAN, "mdns"));
        let d = reg.get("aa").unwrap();
        assert_eq!(d.addr, LAN);
        assert_eq!(d.candidates(), vec![LAN, TAIL]);
        // 反向顺序（先局域网后 Tailscale）结果一致，不会把主地址换成 Tailscale
        let reg2 = DeviceRegistry::default();
        reg2.upsert(dev(LAN, "mdns"));
        reg2.upsert(dev(TAIL, "tailscale"));
        let d2 = reg2.get("aa").unwrap();
        assert_eq!(d2.addr, LAN);
        assert_eq!(d2.candidates(), vec![LAN, TAIL]);
        // 换网段：旧局域网地址被新地址顶掉，不堆积
        reg2.upsert(dev("192.168.1.7:41830", "mdns"));
        let d3 = reg2.get("aa").unwrap();
        assert_eq!(d3.addr, "192.168.1.7:41830");
        assert_eq!(d3.candidates(), vec!["192.168.1.7:41830", TAIL]);
        // device_id 相同即为同一台设备（不会长出两条记录）
        assert_eq!(reg2.all().len(), 1);
    }

    #[test]
    fn merge_addr_list_keeps_one_per_class() {
        let mut list: Vec<String> = Vec::new();
        merge_addr_list(&mut list, TAIL);
        assert_eq!(list, vec![TAIL]);
        merge_addr_list(&mut list, LAN);
        assert_eq!(list, vec![LAN, TAIL]);
        // 同网段换 IP：旧的局域网地址被替换，Tailscale 保留
        merge_addr_list(&mut list, "192.168.1.7:41830");
        assert_eq!(list, vec!["192.168.1.7:41830", TAIL]);
        // tailnet 地址变化同样只留最新
        merge_addr_list(&mut list, "100.64.0.4:41830");
        assert_eq!(list, vec!["192.168.1.7:41830", "100.64.0.4:41830"]);
        // 空地址忽略
        merge_addr_list(&mut list, "");
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn registry_keeps_tailnet_only_when_lan_missing() {
        let reg = DeviceRegistry::default();
        reg.upsert(dev(TAIL, "tailscale"));
        reg.upsert(dev(TAIL, "tailscale"));
        let d = reg.get("aa").unwrap();
        assert_eq!(d.candidates(), vec![TAIL]);
        assert_eq!(reg.all().len(), 1);
    }
}
