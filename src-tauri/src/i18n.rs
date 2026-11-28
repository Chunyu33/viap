use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    Chinese,
}

// Hold the language for the entire session so in-flight operations and their UI agree.
static ENGLISH: AtomicBool = AtomicBool::new(false);

fn select(saved: Option<Language>, installer: Option<&str>, system_id: u16) -> Language {
    saved.unwrap_or_else(|| match installer {
        Some("1033") => Language::English,
        Some("2052") => Language::Chinese,
        _ if system_id & 0x03ff == 0x04 => Language::Chinese,
        _ => Language::English,
    })
}

pub fn initialize() {
    let saved = crate::storage::user_settings::load_current_settings().language;
    #[cfg(all(windows, not(feature = "portable")))]
    let installer = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\com.chunyu.viap")
        .and_then(|key| key.get_value::<String, _>("InstallerLanguage")).ok();
    #[cfg(any(not(windows), feature = "portable"))]
    let installer: Option<String> = None;
    #[cfg(windows)]
    let system_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    #[cfg(not(windows))]
    let system_id = 1033;
    ENGLISH.store(select(saved, installer.as_deref(), system_id) == Language::English, Ordering::Relaxed);
}

pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

pub fn text<'a>(chinese: &'a str, english_text: &'a str) -> &'a str {
    if english() { english_text } else { chinese }
}

#[tauri::command]
pub fn get_app_language() -> Language {
    // Portable storage may have imported settings since the native setup callback.
    initialize();
    if english() { Language::English } else { Language::Chinese }
}

// Both literal format strings are checked by the compiler, including their arguments.
#[macro_export]
macro_rules! localized_format {
    ($zh:literal, $en:literal $(, $($args:tt)*)?) => {
        if $crate::i18n::english() {
            format!($en $(, $($args)*)?)
        } else {
            format!($zh $(, $($args)*)?)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn language_precedence() {
        assert_eq!(select(None, Some("1033"), 2052), Language::English);
        assert_eq!(select(None, Some("2052"), 1033), Language::Chinese);
        assert_eq!(select(Some(Language::Chinese), Some("1033"), 1033), Language::Chinese);
        assert_eq!(select(None, None, 2052), Language::Chinese);
        assert_eq!(select(None, Some("unknown"), 1033), Language::English);
    }
}
