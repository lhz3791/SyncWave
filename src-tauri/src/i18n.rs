//! The UI and background notifications share one language per process. Only
//! application-owned literals are translated, never user content or protocol IDs.
use crate::config::Language;
use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub(crate) fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

pub(crate) fn apply(language: Language) {
    let en = match language {
        Language::System => !system_is_chinese(),
        Language::Zh => false,
        Language::En => true,
    };
    ENGLISH.store(en, Ordering::Relaxed);
}

pub(crate) fn tr(zh: &'static str, en: &'static str) -> &'static str {
    if english() {
        en
    } else {
        zh
    }
}

// Keep both templates as literals so Rust checks all format arguments at compile time.
macro_rules! tr_format {
    ($zh:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::english() {
            format!($en $(, $arg)*)
        } else {
            format!($zh $(, $arg)*)
        }
    };
}

#[cfg(any(not(windows), test))]
fn chinese_locale(locale: &str) -> bool {
    locale
        .split(['-', '_', '.', '@', ':'])
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("zh"))
}

#[cfg(target_os = "linux")]
fn system_is_chinese() -> bool {
    ["LC_ALL", "LANGUAGE", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|s| !s.is_empty())
        .is_some_and(|s| chinese_locale(&s))
}

#[cfg(windows)]
fn system_is_chinese() -> bool {
    // SAFETY: The Win32 function takes no pointers. PRIMARYLANGID masks out the sublanguage.
    let lang = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    lang & 0x3ff == 0x04
}

#[cfg(target_os = "macos")]
fn system_is_chinese() -> bool {
    objc2::rc::autoreleasepool(|_| {
        objc2_foundation::NSLocale::preferredLanguages()
            .firstObject()
            .is_some_and(|s| chinese_locale(&s.to_string()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_locale_uses_first_language() {
        for locale in ["zh", "zh_CN.UTF-8", "zh-Hans", "ZH-TW:en"] {
            assert!(chinese_locale(locale));
        }
        for locale in ["", "C", "en_US.UTF-8", "en:zh_CN", "ja-JP", "zho"] {
            assert!(!chinese_locale(locale));
        }
    }
}
