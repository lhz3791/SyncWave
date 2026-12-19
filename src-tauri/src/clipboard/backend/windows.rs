// Windows 剪贴板后端：arboard（文本/图片） + clipboard-win（文件 CF_HDROP）
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::{AddClipboardFormatListener, GetClipboardSequenceNumber};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
    TranslateMessage, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE, WNDCLASSW,
};

use crate::clipboard::backend::{Captured, ClipboardBackend};
use crate::clipboard::model::{ClipContent, ClipFileInfo};
use crate::error::{AppError, AppResult};

pub struct WindowsBackend {
    arboard: Option<arboard::Clipboard>,
    own_sequence: u32,
}

impl WindowsBackend {
    pub fn create() -> Self {
        let arboard = match arboard::Clipboard::new() {
            Ok(c) => Some(c),
            Err(e) => {
                log::warn!("arboard 初始化失败: {e}");
                None
            }
        };
        Self { arboard, own_sequence: 0 }
    }
}

impl ClipboardBackend for WindowsBackend {
    fn capture(&mut self) -> AppResult<Option<Captured>> {
        // 原生剪贴板可能重新编码 PNG 或只保留纯文本，不能仅靠原字节指纹排除回声。
        if self.own_sequence != 0 && self.own_sequence == unsafe { GetClipboardSequenceNumber() } {
            return Ok(None);
        }
        // 优先级：文件 > 图片 > 文本
        if let Some(files) = read_file_list() {
            if !files.is_empty() {
                let infos: Vec<ClipFileInfo> = files
                    .iter()
                    .map(crate::clipboard::model::file_info_of)
                    .collect();
                let content = ClipContent::Files { files: infos };
                return Ok(Some(Captured {
                    fingerprint: crate::clipboard::model::fingerprint_content(&content),
                    content,
                }));
            }
        }

        if let Some(clip) = self.arboard.as_mut() {
            if let Ok(img) = clip.get_image() {
                // 判空：完全透明的 1x1 视为无图片
                let n = img.bytes.len();
                if img.width > 0 && img.height > 0 && n > 0 && !(img.width == 1 && img.height == 1) {
                    // RGBA → PNG
                    let mut png = Vec::new();
                    let (w, h) = (img.width as u32, img.height as u32);
                    let dyn_img: image::DynamicImage = image::DynamicImage::ImageRgba8(
                        image::RgbaImage::from_raw(w, h, img.bytes.into_owned())
                            .ok_or_else(|| AppError::clipboard("图片尺寸不匹配"))?,
                    );
                    dyn_img
                        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                        .map_err(|e| AppError::clipboard(format!("PNG 编码: {e}")))?;
                    let content = ClipContent::Image { png, width: w, height: h };
                    return Ok(Some(Captured {
                        fingerprint: crate::clipboard::model::fingerprint_content(&content),
                        content,
                    }));
                }
            }

            if let Ok(text) = clip.get_text() {
                if !text.is_empty() {
                    let content = ClipContent::Text { text, html: None };
                    return Ok(Some(Captured {
                        fingerprint: crate::clipboard::model::fingerprint_content(&content),
                        content,
                    }));
                }
            }
        }

        Ok(None)
    }

    fn apply_text(&mut self, text: &str, _html: Option<&str>) -> AppResult<()> {
        match self.arboard.as_mut() {
            Some(clip) => clip
                .set_text(text.to_string())
                .map_err(|e| AppError::clipboard(format!("写入文本: {e}"))),
            None => Err(AppError::clipboard("arboard 不可用")),
        }?;
        self.own_sequence = unsafe { GetClipboardSequenceNumber() };
        Ok(())
    }

    fn apply_image(&mut self, png: &[u8]) -> AppResult<()> {
        let clip = self
            .arboard
            .as_mut()
            .ok_or_else(|| AppError::clipboard("arboard 不可用"))?;
        let img = image::load_from_memory(png)
            .map_err(|e| AppError::clipboard(format!("PNG 解码: {e}")))?;
        let rgba = img.into_rgba8();
        let data = arboard::ImageData {
            width: rgba.width() as usize,
            height: rgba.height() as usize,
            bytes: std::borrow::Cow::from(rgba.into_raw()),
        };
        clip.set_image(data)
            .map_err(|e| AppError::clipboard(format!("写入图片: {e}")))?;
        self.own_sequence = unsafe { GetClipboardSequenceNumber() };
        Ok(())
    }

    fn apply_files(&mut self, paths: &[PathBuf]) -> AppResult<()> {
        use clipboard_win::{formats, Clipboard as WinClipboard, Setter as _};
        let strs: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let _clip = WinClipboard::new_attempts(5)
            .map_err(|e| AppError::clipboard(format!("打开剪贴板失败: {e}")))?;
        formats::FileList
            .write_clipboard(&strs)
            .map_err(|e| AppError::clipboard(format!("写入文件引用失败: {e}")))
    }

    fn name(&self) -> &'static str {
        "windows"
    }
}

/// 读取 CF_HDROP 文件列表（无内容返回 None）
fn read_file_list() -> Option<Vec<PathBuf>> {
    use clipboard_win::{formats, Clipboard as WinClipboard, Getter as _};
    if !clipboard_win::is_format_avail(formats::CF_HDROP) {
        return None;
    }
    let _clip = WinClipboard::new_attempts(5).ok()?;
    let mut out: Vec<String> = Vec::new();
    let n = formats::FileList.read_clipboard(&mut out).ok()?;
    if n == 0 {
        return None;
    }
    Some(out.into_iter().map(PathBuf::from).collect())
}

// ---------------- 变化通知（系统原生消息，不轮询）----------------

use std::sync::OnceLock;

/// 消息窗口的 WndProc 需要拿到广播通道，进程内只有一个监听线程
static CHANGE_SINK: OnceLock<super::ChangeTx> = OnceLock::new();

/// 启动 Windows 原生的剪贴板变化通知：
/// 一个隐藏的 message-only 窗口 + `AddClipboardFormatListener`，
/// 每次剪贴板更新由系统投递 `WM_CLIPBOARDUPDATE`，零轮询。
pub fn start_change_watch(tx: super::ChangeTx) -> bool {
    if CHANGE_SINK.set(tx).is_err() {
        return true; // 已经启动过
    }
    let spawned = std::thread::Builder::new()
        .name("clip-watch-win".into())
        .spawn(|| unsafe { run_message_loop() });
    match spawned {
        Ok(_) => {
            log::info!("剪贴板通知: WM_CLIPBOARDUPDATE 监听已启动");
            true
        }
        Err(e) => {
            log::warn!("剪贴板监听线程启动失败: {e}");
            false
        }
    }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        if let Some(tx) = CHANGE_SINK.get() {
            // 监视线程重启间隙可能没有订阅者，忽略即可
            let _ = tx.send(());
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn run_message_loop() {
    let hinstance = GetModuleHandleW(std::ptr::null());
    let class_name: Vec<u16> = "SyncWaveClipboardWatch\0".encode_utf16().collect();
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    RegisterClassW(&wc);
    let hwnd = CreateWindowExW(
        0,
        class_name.as_ptr(),
        std::ptr::null(),
        0,
        0,
        0,
        0,
        0,
        HWND_MESSAGE,
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        log::warn!("创建剪贴板监听窗口失败");
        return;
    }
    if AddClipboardFormatListener(hwnd) == 0 {
        log::warn!("AddClipboardFormatListener 失败");
        return;
    }
    let mut msg: MSG = std::mem::zeroed();
    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}
