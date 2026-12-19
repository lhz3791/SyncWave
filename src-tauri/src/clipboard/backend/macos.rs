//! arboard 使用 NSPasteboard 读写文本、图片和文件 URL。系统不公开变化通知，
//! 独立监听线程只读取 changeCount，变动时才捕获正文。
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSPasteboard;
use std::path::PathBuf;

use super::{Captured, ChangeTx, ClipboardBackend};
use crate::clipboard::model::{file_info_of, fingerprint_content, ClipContent};
use crate::error::{AppError, AppResult};

pub struct MacBackend {
    clip: Option<arboard::Clipboard>,
    own_change: Option<isize>,
}

fn change_count() -> isize {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount())
}

impl MacBackend {
    pub fn create() -> Self {
        Self { clip: None, own_change: None }
    }

    fn clipboard(&mut self) -> AppResult<&mut arboard::Clipboard> {
        if self.clip.is_none() {
            self.clip = Some(arboard::Clipboard::new().map_err(clipboard_error)?);
        }
        Ok(self.clip.as_mut().unwrap())
    }
}

fn clipboard_error(e: arboard::Error) -> AppError {
    AppError::clipboard(e.to_string())
}

impl ClipboardBackend for MacBackend {
    fn capture(&mut self) -> AppResult<Option<Captured>> {
        // NSPasteboard 可能重编码图片，直接跳过本程序写入的版本。
        if self.own_change == Some(change_count()) {
            return Ok(None);
        }
        let clip = self.clipboard()?;
        let files = clip.get().file_list().unwrap_or_default();
        let content = if !files.is_empty() {
            ClipContent::Files {
                files: files.iter().map(file_info_of).collect(),
            }
        } else if let Ok(img) = clip.get_image() {
            let (width, height) = (img.width as u32, img.height as u32);
            let rgba = image::RgbaImage::from_raw(width, height, img.bytes.into_owned())
                .ok_or_else(|| AppError::clipboard("图片尺寸不匹配"))?;
            let mut png = Vec::new();
            rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
            ClipContent::Image { png, width, height }
        } else if let Ok(text) = clip.get_text() {
            if text.is_empty() {
                return Ok(None);
            }
            ClipContent::Text {
                text,
                html: clip.get().html().ok(),
            }
        } else {
            return Ok(None);
        };
        Ok(Some(Captured {
            fingerprint: fingerprint_content(&content),
            content,
        }))
    }

    fn apply_text(&mut self, text: &str, html: Option<&str>) -> AppResult<()> {
        let clip = self.clipboard()?;
        match html {
            Some(html) => clip.set_html(html, Some(text)),
            None => clip.set_text(text),
        }
        .map_err(clipboard_error)?;
        self.own_change = Some(change_count());
        Ok(())
    }

    fn apply_image(&mut self, png: &[u8]) -> AppResult<()> {
        let rgba = image::load_from_memory(png)?.into_rgba8();
        self.clipboard()?
            .set_image(arboard::ImageData {
                width: rgba.width() as usize,
                height: rgba.height() as usize,
                bytes: rgba.into_raw().into(),
            })
            .map_err(clipboard_error)?;
        self.own_change = Some(change_count());
        Ok(())
    }

    fn apply_files(&mut self, paths: &[PathBuf]) -> AppResult<()> {
        self.clipboard()?
            .set()
            .file_list(paths)
            .map_err(clipboard_error)
    }

    fn name(&self) -> &'static str {
        "macos"
    }
}

pub fn start_change_watch(tx: ChangeTx) -> bool {
    std::thread::Builder::new()
        .name("clip-watch-macos".into())
        .spawn(move || {
            let mut last = change_count();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(120));
                let now = change_count();
                if now != last {
                    last = now;
                    let _ = tx.send(());
                }
            }
        })
        .is_ok()
}
