// 调试用：裸 mdns-sd 浏览 _datashare._tcp，打印所有事件
use std::time::Duration;

fn main() {
    let daemon = mdns_sd::ServiceDaemon::new().expect("daemon");
    let rx = daemon.browse("_datashare._tcp.local.").expect("browse");
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(ev) => match ev {
                mdns_sd::ServiceEvent::ServiceResolved(info) => {
                    println!(
                        "RESOLVED name={} addrs={:?} v4={:?} txt={:?}",
                        info.get_fullname(),
                        info.get_addresses(),
                        info.get_addresses_v4(),
                        info.get_properties()
                    );
                }
                other => println!("EVENT {other:?}"),
            },
            Err(_) => {}
        }
    }
    let _ = daemon.shutdown();
}
