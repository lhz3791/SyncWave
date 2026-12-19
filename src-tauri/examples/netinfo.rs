// 调试用：打印 if_addrs 在当前平台上枚举到的地址
fn main() {
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        println!("{} | {} | loopback={}", i.name, i.addr.ip(), i.is_loopback());
    }
}
