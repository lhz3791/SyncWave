// Linux 剪贴板后端：Wayland (wl-clipboard-rs) + X11 (x11-clipboard) 组合。
// - 捕获：两个后端各自轮询，任一变化即返回（Wayland 优先）
// - 应用：同时写入两个后端（覆盖各自侧的应用窗口）
use std::path::PathBuf;
use std::time::Duration;

use crate::clipboard::backend::{Captured, ClipboardBackend};
use crate::clipboard::model::{self, ClipContent, ClipFileInfo};
use crate::error::{AppError, AppResult};

// ---------------- 通用工具 ----------------

/// file URI 百分号编码集合：保留路径分隔符与常见安全字符
const URI_SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b'#')
    .add(b'%')
    .add(b'{')
    .add(b'}')
    .add(b'|')
    .add(b'\\')
    .add(b'^')
    .add(b'[')
    .add(b']');

fn encode_uri_component(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, URI_SET).to_string()
}

pub(crate) fn uri_list_to_paths(data: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(data);
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let uri = l.trim();
            if uri.is_empty() {
                return None;
            }
            let path = if let Some(rest) = uri.strip_prefix("file://") {
                // file:///path（本机，无主机）→ rest 以 / 开头；
                // file://host/path → 取 path 并补回前导 /
                let p: String = if rest.starts_with('/') {
                    rest.to_string()
                } else {
                    rest.split_once('/')
                        .map(|(_, p)| format!("/{p}"))
                        .unwrap_or_else(|| rest.to_string())
                };
                percent_encoding::percent_decode_str(&p)
                    .decode_utf8()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|_| p.clone())
            } else {
                // 某些应用直接放绝对路径
                uri.to_string()
            };
            Some(PathBuf::from(path))
        })
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

pub(crate) fn paths_to_uri_list(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = String::new();
    for p in paths {
        out.push_str("file://");
        out.push_str(&encode_uri_component(&p.to_string_lossy()));
        out.push('\n');
    }
    out.into_bytes()
}

pub(crate) fn paths_to_gnome_list(paths: &[PathBuf], op: &str) -> Vec<u8> {
    let mut out = format!("{op}\n");
    for p in paths {
        out.push_str("file://");
        out.push_str(&encode_uri_component(&p.to_string_lossy()));
        out.push('\n');
    }
    out.into_bytes()
}

pub(crate) fn paths_as_plain_text(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = String::new();
    for p in paths {
        out.push_str(&p.to_string_lossy());
        out.push('\n');
    }
    out.into_bytes()
}

/// PNG -> (宽, 高) 快速解析（IHDR），失败回退完整解码
pub(crate) fn png_dimensions(png: &[u8]) -> (u32, u32) {
    // PNG: 8B sig + 4B len + 4B "IHDR" + 4B w + 4B h
    if png.len() >= 24 && png[12..16] == *b"IHDR" {
        let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
        return (w, h);
    }
    (0, 0)
}

// ---------------- 组合后端 ----------------

pub struct CompositeBackend {
    wayland: Option<WlBackend>,
    x11: Option<X11Backend>,
    last_wl_fp: Option<String>,
    last_x11_fp: Option<String>,
}

impl CompositeBackend {
    pub fn create() -> Self {
        let wayland = match WlBackend::create() {
            Ok(b) => {
                log::info!("剪贴板后端: Wayland 可用");
                Some(b)
            }
            Err(e) => {
                log::info!("剪贴板后端: Wayland 不可用 ({e})");
                None
            }
        };
        let x11 = match X11Backend::create() {
            Ok(b) => {
                log::info!("剪贴板后端: X11 可用");
                Some(b)
            }
            Err(e) => {
                log::info!("剪贴板后端: X11 不可用 ({e})");
                None
            }
        };
        Self {
            wayland,
            x11,
            last_wl_fp: None,
            last_x11_fp: None,
        }
    }

    /// 把捕获到的内容写入两个后端的"已见"记录（应用远端内容后调用）
    fn mark_all_seen(&mut self, fp: &str) {
        self.last_wl_fp = Some(fp.to_string());
        self.last_x11_fp = Some(fp.to_string());
        if let Some(b) = self.wayland.as_mut() {
            b.last_fp = Some(fp.to_string());
        }
        if let Some(b) = self.x11.as_mut() {
            b.last_fp = Some(fp.to_string());
        }
    }
}

impl ClipboardBackend for CompositeBackend {
    fn capture(&mut self) -> AppResult<Option<Captured>> {
        // Wayland 优先
        if let Some(b) = self.wayland.as_mut() {
            if let Some(captured) = b.capture()? {
                if Some(&captured.fingerprint) != b.last_fp.as_ref() {
                    b.last_fp = Some(captured.fingerprint.clone());
                    self.last_wl_fp = Some(captured.fingerprint.clone());
                    self.last_x11_fp = Some(captured.fingerprint.clone());
                    if let Some(x) = self.x11.as_mut() {
                        x.last_fp = Some(captured.fingerprint.clone());
                    }
                    return Ok(Some(captured));
                }
            }
        }
        if let Some(b) = self.x11.as_mut() {
            if let Some(captured) = b.capture()? {
                if Some(&captured.fingerprint) != b.last_fp.as_ref() {
                    b.last_fp = Some(captured.fingerprint.clone());
                    return Ok(Some(captured));
                }
            }
        }
        Ok(None)
    }

    fn apply_text(&mut self, text: &str, html: Option<&str>) -> AppResult<()> {
        let fp = crate::net::protocol::fingerprint_text(text, html);
        let mut ok = false;
        if let Some(b) = self.wayland.as_mut() {
            if b.apply_text(text, html).is_ok() {
                ok = true;
            }
        }
        if let Some(b) = self.x11.as_mut() {
            // X11 单 target：文本+HTML 时只写 UTF8_STRING（HTML 丢弃，保底可用）
            if b.apply_text(text, None).is_ok() {
                ok = true;
            }
        }
        if ok {
            self.mark_all_seen(&fp);
            Ok(())
        } else {
            Err(AppError::clipboard("所有剪贴板后端写入失败"))
        }
    }

    fn apply_image(&mut self, png: &[u8]) -> AppResult<()> {
        let fp = crate::net::protocol::fingerprint_bytes("image", png);
        let mut ok = false;
        if let Some(b) = self.wayland.as_mut() {
            if b.apply_image(png).is_ok() {
                ok = true;
            }
        }
        if let Some(b) = self.x11.as_mut() {
            if b.apply_image(png).is_ok() {
                ok = true;
            }
        }
        if ok {
            self.mark_all_seen(&fp);
            Ok(())
        } else {
            Err(AppError::clipboard("所有剪贴板后端写入失败"))
        }
    }

    fn apply_files(&mut self, paths: &[PathBuf]) -> AppResult<()> {
        let infos: Vec<ClipFileInfo> = paths.iter().map(model::file_info_of).collect();
        let fp = crate::clipboard::model::fingerprint_content(&ClipContent::Files { files: infos });
        let mut ok = false;
        if let Some(b) = self.wayland.as_mut() {
            if b.apply_files(paths).is_ok() {
                ok = true;
            }
        }
        if let Some(b) = self.x11.as_mut() {
            if b.apply_files(paths).is_ok() {
                ok = true;
            }
        }
        if ok {
            self.mark_all_seen(&fp);
            Ok(())
        } else {
            Err(AppError::clipboard("所有剪贴板后端写入失败"))
        }
    }

    fn name(&self) -> &'static str {
        "linux-composite"
    }
}

// ---------------- Wayland ----------------

pub struct WlBackend {
    last_fp: Option<String>,
}

impl WlBackend {
    pub fn create() -> AppResult<Self> {
        // 探测：能否建立连接（列出 mime 类型）
        let _ = wl_clipboard_rs::paste::get_mime_types(
            wl_clipboard_rs::paste::ClipboardType::Regular,
            wl_clipboard_rs::paste::Seat::Unspecified,
        )
        .map_err(|e| AppError::clipboard(format!("Wayland 探测失败: {e}")))?;
        Ok(Self { last_fp: None })
    }

    fn read_mime(mime: &str) -> AppResult<Option<Vec<u8>>> {
        use std::io::Read;
        use wl_clipboard_rs::paste::{get_contents, ClipboardType, MimeType, Seat};
        match get_contents(
            ClipboardType::Regular,
            Seat::Unspecified,
            MimeType::Specific(mime),
        ) {
            Ok((mut reader, _)) => {
                let mut buf = Vec::new();
                reader
                    .read_to_end(&mut buf)
                    .map_err(|e| AppError::clipboard(format!("读取 {mime}: {e}")))?;
                Ok(Some(buf))
            }
            Err(
                wl_clipboard_rs::paste::Error::NoSeats
                | wl_clipboard_rs::paste::Error::ClipboardEmpty
                | wl_clipboard_rs::paste::Error::NoMimeType,
            ) => Ok(None),
            Err(e) => Err(AppError::clipboard(format!("Wayland 读取 {mime}: {e}"))),
        }
    }

    fn offered_mimes() -> AppResult<Vec<String>> {
        use wl_clipboard_rs::paste::{get_mime_types, ClipboardType, Seat};
        match get_mime_types(ClipboardType::Regular, Seat::Unspecified) {
            Ok(set) => Ok(set.into_iter().collect()),
            Err(
                wl_clipboard_rs::paste::Error::NoSeats
                | wl_clipboard_rs::paste::Error::ClipboardEmpty
                | wl_clipboard_rs::paste::Error::NoMimeType,
            ) => Ok(Vec::new()),
            Err(e) => Err(AppError::clipboard(format!("Wayland 列出 mime: {e}"))),
        }
    }

    fn offer(sources: Vec<(String, Vec<u8>)>) -> AppResult<()> {
        use wl_clipboard_rs::copy::{copy_multi, MimeType, MimeSource, Options, Source};
        let ms: Vec<MimeSource> = sources
            .into_iter()
            .map(|(mime, data)| MimeSource {
                source: Source::Bytes(data.into_boxed_slice()),
                mime_type: MimeType::Specific(mime),
            })
            .collect();
        copy_multi(Options::new(), ms).map_err(|e| AppError::clipboard(format!("Wayland 写入: {e}")))
    }
}

impl ClipboardBackend for WlBackend {
    fn capture(&mut self) -> AppResult<Option<Captured>> {
        let mimes = Self::offered_mimes()?;
        if mimes.is_empty() {
            return Ok(None);
        }
        let has = |m: &str| mimes.iter().any(|x| x == m);

        // 文件优先（文件管理器复制通常同时提供 text/plain）
        if has("text/uri-list") {
            if let Some(data) = Self::read_mime("text/uri-list")? {
                let paths = uri_list_to_paths(&data);
                if !paths.is_empty() {
                    let files: Vec<ClipFileInfo> = paths.iter().map(model::file_info_of).collect();
                    let content = ClipContent::Files { files };
                    return Ok(Some(Captured {
                        fingerprint: crate::clipboard::model::fingerprint_content(&content),
                        content,
                    }));
                }
            }
        }

        // 图片
        for mime in ["image/png", "image/jpeg"] {
            if has(mime) {
                if let Some(data) = Self::read_mime(mime)? {
                    if let Some(png) = to_png(data, mime)? {
                        let (w, h) = png_dimensions(&png);
                        let content = ClipContent::Image { png, width: w, height: h };
                        return Ok(Some(Captured {
                            fingerprint: crate::clipboard::model::fingerprint_content(&content),
                            content,
                        }));
                    }
                }
            }
        }

        // 文本（+HTML），保留原始字节（含尾随换行）
        if let Some(data) = Self::read_mime("text/plain;charset=utf-8")? {
            let text = String::from_utf8_lossy(&data).into_owned();
            let html = if has("text/html") {
                Self::read_mime("text/html")?
                    .map(|d| String::from_utf8_lossy(&d).into_owned())
            } else {
                None
            };
            let content = ClipContent::Text { text, html };
            return Ok(Some(Captured {
                fingerprint: crate::clipboard::model::fingerprint_content(&content),
                content,
            }));
        }
        Ok(None)
    }

    fn apply_text(&mut self, text: &str, html: Option<&str>) -> AppResult<()> {
        let mut sources = vec![(
            "text/plain;charset=utf-8".to_string(),
            text.as_bytes().to_vec(),
        )];
        if let Some(h) = html {
            sources.push(("text/html".to_string(), h.as_bytes().to_vec()));
        }
        Self::offer(sources)
    }

    fn apply_image(&mut self, png: &[u8]) -> AppResult<()> {
        Self::offer(vec![("image/png".to_string(), png.to_vec())])
    }

    fn apply_files(&mut self, paths: &[PathBuf]) -> AppResult<()> {
        let mut sources = vec![
            (
                "text/uri-list".to_string(),
                paths_to_uri_list(paths),
            ),
            (
                "x-special/gnome-copied-files".to_string(),
                paths_to_gnome_list(paths, "copy"),
            ),
            ("text/plain;charset=utf-8".to_string(), paths_as_plain_text(paths)),
        ];
        // KDE 风格
        sources.push((
            "application/x-kde-cutselection".to_string(),
            b"0".to_vec(),
        ));
        Self::offer(sources)
    }

    fn name(&self) -> &'static str {
        "wayland"
    }
}

// ---------------- X11 ----------------

pub struct X11Backend {
    clip: x11_clipboard::Clipboard,
    last_fp: Option<String>,
}

impl X11Backend {
    pub fn create() -> AppResult<Self> {
        if std::env::var("DISPLAY").map(|d| d.is_empty()).unwrap_or(true) {
            return Err(AppError::clipboard("DISPLAY 未设置"));
        }
        let clip = x11_clipboard::Clipboard::new()
            .map_err(|e| AppError::clipboard(format!("X11 连接失败: {e}")))?;
        Ok(Self { clip, last_fp: None })
    }

    /// 诊断用：列出当前 CLIPBOARD 的 TARGETS（E2E 联调）
    pub fn debug_current_targets() -> Vec<String> {
        match X11Backend::create() {
            Ok(b) => b.target_names(),
            Err(_) => Vec::new(),
        }
    }

    fn atom(&self, name: &str) -> Option<x11rb::protocol::xproto::Atom> {
        self.clip.getter.get_atom(name).ok()
    }

    fn load(&self, target: x11rb::protocol::xproto::Atom) -> Option<Vec<u8>> {
        let timeout = Duration::from_millis(400);
        self.clip
            .load(self.clip.getter.atoms.clipboard, target, self.clip.getter.atoms.property, timeout)
            .ok()
            .filter(|v| !v.is_empty())
    }

    /// CLIPBOARD 是否有属主（无属主 = 空剪贴板，跳过全部转换请求）
    fn has_owner(&self) -> bool {
        use x11rb::protocol::xproto::ConnectionExt as _;
        self.clip
            .getter
            .connection
            .get_selection_owner(self.clip.getter.atoms.clipboard)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.owner != 0)
            .unwrap_or(false)
    }

    /// 按名称加载（TARGETS 提示缺失时的兜底入口）
    fn try_load(&self, name: &str) -> Option<Vec<u8>> {
        self.atom(name).and_then(|a| self.load(a))
    }

    fn target_names(&self) -> Vec<String> {
        use x11_clipboard::error::Error::UnexpectedType;
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
        let getter = &self.clip.getter;
        let a = &getter.atoms;
        let data = match self.clip.load(a.clipboard, a.targets, a.property, Duration::from_millis(400)) {
            Ok(data) => data,
            // ICCCM 规定 TARGETS 以 ATOM 类型返回。x11-clipboard 0.9 要求两者
            // 相同，报错时属性还在。直接取回，避免每次复制都探测 URI、PNG 和 JPEG。
            Err(UnexpectedType(t)) if t == u32::from(AtomEnum::ATOM) => {
                let reply = getter.connection
                    .get_property(true, getter.window, a.property, AtomEnum::ATOM, 0, 4096)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok());
                match reply {
                    Some(r) if r.format == 32 && r.bytes_after == 0 => r.value,
                    _ => return Vec::new(),
                }
            }
            Err(_) => return Vec::new(),
        };
        let mut names = Vec::new();
        for chunk in data.chunks_exact(4) {
            let atom = u32::from_ne_bytes(chunk.try_into().unwrap());
            if let Ok(reply) = self.clip.getter.connection.get_atom_name(atom) {
                if let Ok(r) = reply.reply() {
                    names.push(String::from_utf8_lossy(&r.name).into_owned());
                }
            }
        }
        names
    }

    fn store(&self, target_name: &str, data: Vec<u8>) -> AppResult<()> {
        let target = self
            .atom(target_name)
            .ok_or_else(|| AppError::clipboard(format!("atom {target_name} 不存在")))?;
        self.clip
            .store(self.clip.getter.atoms.clipboard, target, data)
            .map_err(|e| AppError::clipboard(format!("X11 写入 {target_name}: {e}")))
    }
}

impl ClipboardBackend for X11Backend {
    fn capture(&mut self) -> AppResult<Option<Captured>> {
        // 快速路径：无属主 = 空剪贴板
        if !self.has_owner() {
            return Ok(None);
        }
        // TARGETS 仅作提示（部分剪贴板管理器/代理不响应 TARGETS，故不做硬性门槛）
        let names = self.target_names();
        let has = |n: &str| names.iter().any(|x| x == n);

        // 文件引用（优先级最高）
        if names.is_empty() || has("text/uri-list") {
            if let Some(data) = self.try_load("text/uri-list") {
                let paths = uri_list_to_paths(&data);
                if !paths.is_empty() {
                    let files: Vec<ClipFileInfo> = paths.iter().map(model::file_info_of).collect();
                    let content = ClipContent::Files { files };
                    return Ok(Some(Captured {
                        fingerprint: crate::clipboard::model::fingerprint_content(&content),
                        content,
                    }));
                }
            }
        }

        // 图片
        let mimes: &[&str] = if names.is_empty() {
            &["image/png", "image/jpeg"]
        } else if has("image/png") {
            &["image/png"]
        } else if has("image/jpeg") {
            &["image/jpeg"]
        } else {
            &[]
        };
        for mime in mimes {
            if let Some(data) = self.try_load(mime) {
                if let Some(png) = to_png(data, mime)? {
                    let (w, h) = png_dimensions(&png);
                    let content = ClipContent::Image {
                        png,
                        width: w,
                        height: h,
                    };
                    return Ok(Some(Captured {
                        fingerprint: crate::clipboard::model::fingerprint_content(&content),
                        content,
                    }));
                }
            }
        }

        // 文本：UTF8_STRING 优先，TEXT/STRING 兜底（管理器代理场景）
        let text_targets: Vec<x11rb::protocol::xproto::Atom> = ["UTF8_STRING", "TEXT", "STRING"]
            .iter()
            .filter_map(|n| self.atom(n))
            .collect();
        for target in text_targets {
            if let Some(data) = self.load(target) {
                let text = String::from_utf8_lossy(&data).into_owned();
                if text.is_empty() {
                    continue;
                }
                let html = if has("text/html") {
                    self.atom("text/html").and_then(|a| self.load(a)).map(|d| String::from_utf8_lossy(&d).into_owned())
                } else {
                    None
                };
                let content = ClipContent::Text { text, html };
                return Ok(Some(Captured {
                    fingerprint: crate::clipboard::model::fingerprint_content(&content),
                    content,
                }));
            }
        }
        Ok(None)
    }

    fn apply_text(&mut self, text: &str, _html: Option<&str>) -> AppResult<()> {
        self.store("UTF8_STRING", text.as_bytes().to_vec())
    }

    fn apply_image(&mut self, png: &[u8]) -> AppResult<()> {
        self.store("image/png", png.to_vec())
    }

    fn apply_files(&mut self, paths: &[PathBuf]) -> AppResult<()> {
        self.store("text/uri-list", paths_to_uri_list(paths))
    }

    fn name(&self) -> &'static str {
        "x11"
    }
}

// ---------------- 图片格式转换 ----------------

/// 任意图片字节 -> PNG（已是 PNG 直接返回）
pub(crate) fn to_png(data: Vec<u8>, mime: &str) -> AppResult<Option<Vec<u8>>> {
    if mime == "image/png" {
        return Ok(Some(data));
    }
    if data.is_empty() {
        return Ok(None);
    }
    let img = image::load_from_memory(&data)
        .map_err(|e| AppError::clipboard(format!("图片解码({mime}): {e}")))?;
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| AppError::clipboard(format!("图片编码: {e}")))?;
    Ok(Some(out))
}


// ---------------- 变化通知（事件驱动，不轮询）----------------

/// 启动原生剪贴板变化监听：
/// - Wayland：`wl-clipboard-rs` 的 data-control watcher（合成器在选区变化时主动推事件）
/// - X11：XFixes `SetSelectionOwner` 事件（剪贴板属主变化时推事件，覆盖 XWayland 应用）
///
/// 两条都启动：Wayland 下 XWayland 应用的复制走 X11 侧、原生应用走 Wayland 侧；
/// 重复事件由监视线程的指纹去重吞掉。
pub fn start_change_watch(tx: super::ChangeTx) -> bool {
    let mut native = false;

    let tx_wl = tx.clone();
    match wl_clipboard_rs::watch::Watcher::new(
        wl_clipboard_rs::watch::ClipboardType::Regular,
        wl_clipboard_rs::paste::Seat::Unspecified,
    ) {
        Ok(mut watcher) => {
            let spawned = std::thread::Builder::new()
                .name("clip-watch-wayland".into())
                .spawn(move || loop {
                    match watcher.next_event() {
                        Ok(Some(wl_clipboard_rs::watch::ClipboardEvent::Changed { .. })) => {
                            // 无人订阅（监视线程重启间隙）时丢弃即可，不能退出线程
                            let _ = tx_wl.send(());
                        }
                        Ok(Some(wl_clipboard_rs::watch::ClipboardEvent::Cleared { .. })) => {
                            log::debug!("Wayland 剪贴板被清空");
                        }
                        Ok(None) => return, // 被取消
                        Err(e) => {
                            log::warn!("Wayland 剪贴板监听结束: {e}");
                            return;
                        }
                    }
                });
            if spawned.is_ok() {
                log::info!("剪贴板通知: Wayland data-control watch 已启动");
                native = true;
            } else {
                log::warn!("Wayland 剪贴板监听线程启动失败");
            }
        }
        Err(e) => log::info!("Wayland 剪贴板监听不可用: {e}"),
    }

    match start_x11_change_watch(tx) {
        Ok(()) => {
            log::info!("剪贴板通知: X11 XFixes 已启动");
            native = true;
        }
        Err(e) => log::info!("X11 剪贴板监听不可用: {e}"),
    }
    native
}

/// X11：XFixes 选区属主变化事件（`Event::XfixesSelectionNotify`）。
/// 注意 XFixes 在注册监听时会立刻补发一条当前属主状态的事件，
/// 因此这里天然会给监视线程一个"启动即读一次"的触发（与开机同步现有内容的行为一致）。
fn start_x11_change_watch(tx: super::ChangeTx) -> Result<(), String> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xfixes::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::ConnectionExt as _;

    if std::env::var_os("DISPLAY").is_none() {
        return Err("DISPLAY 未设置".into());
    }
    let (conn, screen_num) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let root = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or("没有 root window")?
        .root;
    let clipboard = conn
        .intern_atom(false, b"CLIPBOARD")
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom;
    conn.xfixes_query_version(5, 0)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    conn.xfixes_select_selection_input(
        root,
        clipboard,
        xfixes::SelectionEventMask::SET_SELECTION_OWNER,
    )
    .map_err(|e| e.to_string())?
    .check()
    .map_err(|e| e.to_string())?;

    std::thread::Builder::new()
        .name("clip-watch-x11".into())
        .spawn(move || loop {
            match conn.wait_for_event() {
                Ok(x11rb::protocol::Event::XfixesSelectionNotify(ev)) => {
                    // 属主变成 None（剪贴板被清空）时没有内容可读，等下一次变化
                    if ev.owner != x11rb::NONE {
                        let _ = tx.send(());
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    log::warn!("X11 剪贴板监听结束: {e}");
                    return;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_list_parsing() {
        let data = b"file:///home/u/%E4%B8%AD%E6%96%87.txt\r\nfile:///tmp/b%20c.png\n# comment\n";
        let paths = uri_list_to_paths(data);
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], PathBuf::from("/home/u/中文.txt"));
        assert_eq!(paths[1], PathBuf::from("/tmp/b c.png"));
    }

    #[test]
    fn uri_list_roundtrip() {
        let paths = vec![PathBuf::from("/tmp/文 件.txt"), PathBuf::from("/tmp/b.png")];
        let list = paths_to_uri_list(&paths);
        let back = uri_list_to_paths(&list);
        assert_eq!(back, paths);
    }

    #[test]
    fn plain_paths_fallback() {
        // 某些应用直接给绝对路径
        let paths = uri_list_to_paths(b"/tmp/a.txt\n/tmp/b.txt");
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn png_dim() {
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(7, 3, image::Rgba([1, 2, 3, 4])));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(png_dimensions(&png), (7, 3));
    }
}
