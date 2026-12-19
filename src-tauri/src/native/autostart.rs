//! 只管理当前用户的登录项。新项写入成功后再移除可识别的旧版登录项。
#[cfg(unix)]
use crate::i18n::tr;
use std::io;

#[cfg(target_os = "windows")]
pub fn set(enabled: bool) -> io::Result<()> {
    use winreg::{enums::*, RegKey};
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let (run, _) = root.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        run.set_value(
            "SyncWave",
            &format!("\"{}\"", std::env::current_exe()?.display()),
        )?;
    } else {
        ignore_missing(run.delete_value("SyncWave"))?;
    }
    if let Ok(old) = run.get_value::<String, _>("DataShare") {
        let old = old.trim_matches('"').to_ascii_lowercase();
        if old.ends_with(r"\datashare.exe") || old.ends_with(r"\datashare_portable.exe") {
            ignore_missing(run.delete_value("DataShare"))?;
        }
    }
    Ok(())
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[cfg(unix)]
pub fn set(enabled: bool) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let paths = dirs::config_dir().map(|p| {
        let dir = p.join("autostart");
        (
            dir.join("SyncWave.desktop"),
            dir.join("DataShare.desktop"),
            "Icon=datashare",
        )
    });
    #[cfg(target_os = "macos")]
    let paths = dirs::home_dir().map(|p| {
        let dir = p.join("Library/LaunchAgents");
        (
            dir.join("SyncWave.plist"),
            dir.join("DataShare.plist"),
            "<string>com.datashare.desktop</string>",
        )
    });
    let (path, old, marker) = paths.ok_or_else(|| {
        io::Error::other(tr(
            "找不到用户配置目录",
            "User configuration folder not found",
        ))
    })?;
    if enabled {
        write_entry(&path)?;
    } else {
        ignore_missing(std::fs::remove_file(path))?;
    }
    if std::fs::read_to_string(&old).is_ok_and(|s| s.contains(marker)) {
        ignore_missing(std::fs::remove_file(old))?;
    }
    Ok(())
}

#[cfg(unix)]
fn write_entry(path: &std::path::Path) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .ok_or_else(|| io::Error::other(tr("启动路径不是 UTF-8", "Startup path is not UTF-8")))?;
    if exe.contains(['\r', '\n']) {
        return Err(io::Error::other(tr("非法启动路径", "Invalid startup path")));
    }
    let contents = entry(exe);
    if std::fs::read_to_string(path).ok().as_ref() != Some(&contents) {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, contents)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn entry(exe: &str) -> String {
    let mut cmd = String::new();
    for c in exe.chars() {
        match c {
            '"' | '$' | '`' => cmd.push_str("\\\\"),
            '\\' => cmd.push_str("\\\\\\"),
            '%' => cmd.push('%'),
            _ => {}
        }
        cmd.push(c);
    }
    format!("[Desktop Entry]\nType=Application\nName=SyncWave\nExec=\"{cmd}\"\nIcon=syncwave\nTerminal=false\n")
}

#[cfg(target_os = "macos")]
fn entry(exe: &str) -> String {
    let path = exe
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.syncwave.desktop</string>
<key>ProgramArguments</key><array><string>{path}</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>"#
    )
}
