// Tailscale 网络的设备发现数据源。
//
// Tailscale 是 WireGuard 点对点隧道，**不转发组播/广播**，所以 `_datashare._tcp.local.`
// 的 mDNS 查询出不了 tailnet。跨网络的设备只能换一种发现方式：
//   枚举 tailnet 里在线节点的 100.64/10 地址 → 逐个 TCP 探测 SyncWave 端口。
// 探测本身走 net::server::probe_peer（一次身份握手，不需要预先配对）。
//
// 节点列表来自 `tailscale status --json`：
//   - Linux：普通用户即可读 local API（tailscaled 的 unix socket）
//   - Windows：非提权的交互会话同样可用（实测 Session 1 + Limited token）
// 取不到时（未安装 / 服务未运行 / 权限不足）静默降级，局域网 mDNS 发现照常工作。
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::discovery::is_tailnet_ipv4;

/// 单次 `tailscale status` 的超时；正常几十毫秒
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// tailnet 里的一个在线节点
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// 主机名（仅日志用，设备名以 SyncWave 探测结果为准）
    pub host: String,
    pub ip: Ipv4Addr,
}

/// tailscale CLI 路径：环境变量覆盖 > PATH > 各平台默认安装位置。
/// 找不到返回 None（说明这台机器没装/没跑 Tailscale，发现功能自动跳过）。
pub fn cli_path() -> Option<PathBuf> {
    if let Some(p) = crate::config::runtime_var("TAILSCALE_CLI") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut names: Vec<PathBuf> = vec!["tailscale".into()];
    if cfg!(target_os = "windows") {
        names.push(r"C:\Program Files\Tailscale\tailscale.exe".into());
        names.push(r"C:\Program Files (x86)\Tailscale\tailscale.exe".into());
    } else if cfg!(target_os = "macos") {
        names.push("/Applications/Tailscale.app/Contents/MacOS/Tailscale".into());
        names.push("/usr/local/bin/tailscale".into());
        names.push("/opt/homebrew/bin/tailscale".into());
    } else {
        names.push("/usr/bin/tailscale".into());
        names.push("/usr/local/bin/tailscale".into());
    }
    names.into_iter().find(|p| which(p))
}

/// `tailscale` 是否可用（设置界面用来决定开关是否可点 / 提示文案）
pub fn available() -> bool {
    cli_path().is_some()
}

fn which(p: &PathBuf) -> bool {
    if p.is_absolute() {
        return p.is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let full = dir.join(p);
                full.is_file()
            })
        })
        .unwrap_or(false)
}

/// 枚举 tailnet 里在线的节点（阻塞调用，放 spawn_blocking 里跑）
pub fn list_nodes() -> Result<Vec<Node>, String> {
    let exe = cli_path().ok_or_else(|| "未找到 tailscale 命令".to_string())?;
    let raw = run_status(&exe)?;
    parse_nodes(&raw)
}

fn run_status(exe: &PathBuf) -> Result<String, String> {
    let mut cmd = Command::new(exe);
    cmd.args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("启动 tailscale 失败: {e}"))?;

    // 边等边读，避免大 tailnet 的输出把管道写满导致互相等死
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "tailscale stdout 不可用".to_string())?;
    let reader = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        buf
    });

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().unwrap_or_default();
                if !status.success() {
                    return Err(format!(
                        "tailscale status 退出码 {:?}: {}",
                        status.code(),
                        out.trim().lines().next().unwrap_or("")
                    ));
                }
                return Ok(out);
            }
            Ok(None) => {
                if start.elapsed() > STATUS_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("tailscale status 超时".into());
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => return Err(format!("等待 tailscale 失败: {e}")),
        }
    }
}

/// 从 `tailscale status --json` 里挑出在线节点（只取 tailnet IPv4）。
/// 单独拆出来便于用固定样本做单元测试。
pub fn parse_nodes(raw: &str) -> Result<Vec<Node>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|e| format!("tailscale status 解析失败: {e}"))?;

    let state = v.get("BackendState").and_then(|s| s.as_str()).unwrap_or("");
    if !state.is_empty() && state != "Running" {
        return Err(format!("Tailscale 未运行（{state}）"));
    }

    let mut out: Vec<Node> = Vec::new();
    let Some(peers) = v.get("Peer").and_then(|p| p.as_object()) else {
        return Ok(out);
    };
    for peer in peers.values() {
        if !peer.get("Online").and_then(|o| o.as_bool()).unwrap_or(false) {
            continue;
        }
        let host = peer
            .get("HostName")
            .and_then(|h| h.as_str())
            .unwrap_or("")
            .to_string();
        let Some(ips) = peer.get("TailscaleIPs").and_then(|a| a.as_array()) else {
            continue;
        };
        for ip in ips.iter().filter_map(|s| s.as_str()) {
            // 只收 tailnet IPv4（跳过 IPv6 与 100.100.100.100 这类 MagicDNS 地址）
            let Ok(ip) = ip.parse::<Ipv4Addr>() else { continue };
            if !is_tailnet_ipv4(ip) || is_reserved(ip) {
                continue;
            }
            if out.iter().any(|n| n.ip == ip) {
                continue;
            }
            out.push(Node {
                host: host.clone(),
                ip,
            });
        }
    }
    // 输出顺序稳定，便于日志与测试
    out.sort_by_key(|n| n.ip);
    Ok(out)
}

/// tailnet 内部保留地址（100.100.100.100 = MagicDNS/四合一地址，探测它没有意义）
fn is_reserved(ip: Ipv4Addr) -> bool {
    ip.octets() == [100, 100, 100, 100]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "Version": "1.104.6",
      "BackendState": "Running",
      "Self": { "HostName": "demo-laptop", "TailscaleIPs": ["100.64.0.1", "2001:db8::1"], "Online": true },
      "Peer": {
        "nodekey:aaa": {
          "HostName": "demo-desktop",
          "TailscaleIPs": ["100.64.0.2", "2001:db8::2"],
          "Online": true,
          "OS": "windows"
        },
        "nodekey:bbb": {
          "HostName": "offline-desktop",
          "TailscaleIPs": ["100.64.0.3"],
          "Online": false
        },
        "nodekey:ccc": {
          "HostName": "phone",
          "TailscaleIPs": ["2001:db8::4"],
          "Online": true
        },
        "nodekey:ddd": {
          "HostName": "relay",
          "TailscaleIPs": ["100.100.100.100"],
          "Online": true
        }
      }
    }"#;

    #[test]
    fn parses_online_tailnet_ipv4_only() {
        let nodes = parse_nodes(SAMPLE).unwrap();
        assert_eq!(
            nodes,
            vec![Node {
                host: "demo-desktop".into(),
                ip: Ipv4Addr::new(100, 64, 0, 2)
            }]
        );
    }

    #[test]
    fn rejects_status_when_backend_not_running() {
        let raw = r#"{"BackendState":"NeedsLogin","Peer":{}}"#;
        assert!(parse_nodes(raw).is_err());
        let raw = r#"{"Peer":{}}"#;
        assert!(parse_nodes(raw).unwrap().is_empty());
    }

    #[test]
    fn tolerates_bom_and_legacy_without_peers() {
        let raw = format!("\u{feff}{{\"BackendState\":\"Running\"}}");
        assert!(parse_nodes(&raw).unwrap().is_empty());
    }

    #[test]
    fn cli_lookup_does_not_panic() {
        // 无 Tailscale 的机器上为 false，有则为 true；两种都合法
        let _ = available();
    }
}