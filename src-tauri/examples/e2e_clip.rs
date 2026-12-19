//! E2E 联调辅助：用与应用相同的剪贴板后端进行读写
//!
//! 用法：
//!   e2e_clip set-text "内容"          # 写入文本（进程需保活以服务剪贴板）
//!   e2e_clip set-file /path[/...]     # 写入文件引用（uri-list）
//!   e2e_clip set-image /path/a.png    # 写入图片
//!   e2e_clip get                      # 打印当前剪贴板内容摘要（JSON）
//!
//! 注意：Wayland/X11 剪贴板需要数据源进程存活，set-* 模式会持续运行（配合 timeout 使用）

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("用法: e2e_clip <set-text|set-file|set-image|get> [参数]");
        std::process::exit(2);
    }

    let mut backend = syncwave_lib::clipboard::backend::create_backend();
    let action = args[1].as_str();

    // 读取模式：一次性输出后退出
    if action == "targets" {
        #[cfg(target_os = "linux")]
        {
            let names = syncwave_lib::clipboard::backend::linux::X11Backend::debug_current_targets();
            println!("{names:?}");
        }
        return;
    }

    if action == "get" {
        match backend.capture() {
            Ok(Some(captured)) => {
                use syncwave_lib::clipboard::model::ClipContent;
                let desc = match &captured.content {
                    ClipContent::Text { text, html } => {
                        format!(
                            "{{\"kind\":\"text\",\"text\":{},\"html\":{}}}",
                            json_str(text),
                            html.as_ref().map(|h| json_str(h)).unwrap_or_else(|| "null".into())
                        )
                    }
                    ClipContent::Image { width, height, png } => format!(
                        "{{\"kind\":\"image\",\"width\":{width},\"height\":{height},\"bytes\":{}}}",
                        png.len()
                    ),
                    ClipContent::Files { files } => {
                        let list: Vec<String> = files
                            .iter()
                            .map(|f| format!("{{\"path\":{},\"size\":{}}}", json_str(&f.path.to_string_lossy()), f.size))
                            .collect();
                        format!("{{\"kind\":\"files\",\"files\":[{}]}}", list.join(","))
                    }
                };
                println!("{desc}");
                return;
            }
            Ok(None) => {
                println!("null");
                return;
            }
            Err(e) => {
                eprintln!("捕获失败: {e}");
                std::process::exit(1);
            }
        }
    }

    let result: syncwave_lib::error::AppResult<String> = match action {
        "set-text" if args.len() == 3 => {
            backend.apply_text(&args[2], None).map(|_| "文本已写入".into())
        }
        "set-file" if args.len() >= 3 => {
            let paths: Vec<PathBuf> = args[2..].iter().map(PathBuf::from).collect();
            backend.apply_files(&paths).map(|_| "文件引用已写入".into())
        }
        "set-image" if args.len() == 3 => {
            let png = std::fs::read(&args[2]).expect("读取图片失败");
            backend.apply_image(&png).map(|_| "图片已写入".into())
        }
        _ => {
            eprintln!("用法: e2e_clip <set-text|set-file|set-image|targets|get> [参数]");
            std::process::exit(2);
        }
    };

    match result {
        Ok(msg) => {
            eprintln!("{msg}（后端 {}，保活服务中…）", backend.name());
            // Wayland/X11 都要求源进程存活，持续服务剪贴板
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        Err(e) => {
            eprintln!("写入失败: {e}");
            std::process::exit(1);
        }
    }
}

/// 最小 JSON 字符串转义
fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
