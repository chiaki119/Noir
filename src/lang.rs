//! Keep translations next to the controls that use them. No locale files.
use std::sync::LazyLock;
use windows::Win32::Globalization::GetUserDefaultUILanguage;

pub fn chinese() -> bool {
    static CHINESE: LazyLock<bool> =
        LazyLock::new(|| match std::env::var("NOIR_LANG").as_deref() {
            Ok("en") => false,
            Ok("zh-CN") => true,
            // SAFETY: no arguments or pointers. Match simplified Chinese UI locales.
            _ => matches!(
                unsafe { GetUserDefaultUILanguage() },
                0x0804 | 0x1004 | 0x0004
            ),
        });
    *CHINESE
}

pub fn tr(en: &'static str, zh: &'static str) -> &'static str {
    if chinese() { zh } else { en }
}
