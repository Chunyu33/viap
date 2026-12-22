// 补充残留扫描：启动项（Run/RunOnce 值）、App Paths、COM CLSID、快捷方式名匹配
//
// 原有扫描按“路径段精确等于安装目录名”和 Uninstall/Publisher/Classes\Applications
// 判定归属，容易漏掉这几类常见残留：
// - 桌面/开始菜单/启动文件夹里的 `App.lnk`（扩展名导致路径段与目录名不相等）
// - Run/RunOnce 下的**值**（不是子键，且数据里带引号和参数）
// - App Paths / CLSID 注册项（键名不含应用名，只能按值中是否指向安装目录判断）
//
// 安全边界：只按“值/服务/任务内容是否指向安装目录”作为强证据；结果进入用户确认的
// 残留清理列表，不自动删除任何项。

use std::collections::HashSet;
use std::path::Path;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
use winreg::RegKey;

use super::uninstaller::{expand_windows_environment_variables, LeftoverItem};

/// 额外扫描上下文（均已归一化为小写/反斜杠路径）
pub(crate) struct ExtraScanContext {
    pub(crate) install_location: Option<String>,
}

/// 注册表“值”清理项的路径分隔符：`HKLM\...\Run::ValueName`
/// 真实注册表键路径不会含 `::`，解析时按第一个 `::` 拆分。
const REGISTRY_VALUE_SEPARATOR: &str = "::";

/// 扫描 Run/RunOnce 启动值、App Paths 与 CLSID 注册项
pub(crate) fn scan_extra_registry_residue(
    context: &ExtraScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    scan_startup_values(context, output, seen);
    scan_app_paths(context, output, seen);
    scan_com_entries(context, output, seen);
}

/// `.lnk` 快捷方式是否匹配应用（按文件名主干，去掉空格/连字符后比较）
pub(crate) fn shortcut_name_matches(path: &Path, app_name: &str, app_folder_name: &str) -> bool {
    if !path
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("lnk"))
        .unwrap_or(false)
    {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    let stem_compact = compact_name(stem);
    if stem_compact.len() < 3 {
        return false;
    }
    let app_compact = compact_name(app_name);
    let folder_compact = compact_name(app_folder_name);
    stem_compact == app_compact || (!folder_compact.is_empty() && stem_compact == folder_compact)
}

fn compact_name(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

/// 去掉显示名末尾的版本号（如 `uTools 8.0.2` → `uTools`）。
/// 仅处理最后一段全为数字/点的形式，避免截断真实名称。
fn app_name_without_version(app_name: &str) -> &str {
    let trimmed = app_name.trim();
    match trimmed.rsplit_once(char::is_whitespace) {
        Some((head, tail))
            if !head.is_empty()
                && !tail.is_empty()
                && tail.chars().all(|ch| ch.is_ascii_digit() || ch == '.') =>
        {
            head.trim()
        }
        _ => trimmed,
    }
}

/// 更新器目录匹配
///
/// electron-updater 等卸载后会在 `%LOCALAPPDATA%` 留下 `<应用名>-updater`
/// （如 `uTools-updater`、`Beekeeper Studio-updater`），与安装目录名只差一个
/// updater 后缀；严格相等匹配会漏掉它。这里要求紧凑名必须精确等于
/// `<应用名>updater`，避免把 `<应用名>-cache` 之类无关目录误判进来。
pub(crate) fn updater_folder_name_matches(
    component: &str,
    app_name: &str,
    app_folder_name: &str,
) -> bool {
    let component_compact = compact_name(component);
    for source in [app_folder_name, app_name_without_version(app_name)] {
        let base = compact_name(source);
        if base.len() < 3 {
            continue;
        }
        if component_compact == format!("{base}updater") {
            return true;
        }
    }
    false
}

/// 编码注册表值清理项
pub(crate) fn encode_registry_value_path(key_path: &str, value_name: &str) -> String {
    format!("{}{}{}", key_path, REGISTRY_VALUE_SEPARATOR, value_name)
}

/// 解析注册表值清理项
pub(crate) fn parse_registry_value_path(item: &str) -> Option<(String, String)> {
    let (key_path, value_name) = item.split_once(REGISTRY_VALUE_SEPARATOR)?;
    if key_path.trim().is_empty() || value_name.is_empty() {
        return None;
    }
    Some((key_path.to_string(), value_name.to_string()))
}

/// 允许删除的启动项根键（避免前端传入任意键的值被误删）
pub(crate) fn is_startup_value_root(hive: winreg::HKEY, sub_path: &str) -> bool {
    let normalized = sub_path.trim().trim_matches('\\').to_lowercase();
    let allowed = if hive == HKEY_CURRENT_USER {
        [
            r"software\microsoft\windows\currentversion\run",
            r"software\microsoft\windows\currentversion\runonce",
            r"software\wow6432node\microsoft\windows\currentversion\run",
            r"software\wow6432node\microsoft\windows\currentversion\runonce",
        ]
    } else if hive == HKEY_LOCAL_MACHINE {
        [
            r"software\microsoft\windows\currentversion\run",
            r"software\microsoft\windows\currentversion\runonce",
            r"software\wow6432node\microsoft\windows\currentversion\run",
            r"software\wow6432node\microsoft\windows\currentversion\runonce",
        ]
    } else {
        return false;
    };
    allowed.iter().any(|path| normalized == *path)
}

fn scan_startup_values(
    context: &ExtraScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    let Some(location) = context.install_location.as_deref() else {
        return;
    };
    let roots: [(winreg::HKEY, &str, &str); 8] = [
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run"),
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunOnce"),
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run"),
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\RunOnce"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunOnce"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\RunOnce"),
    ];

    for (hive, hive_label, key_path) in roots {
        let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(key_path, KEY_READ) else {
            continue;
        };
        for (value_name, _) in key.enum_values().filter_map(|value| value.ok()) {
            if value_name.is_empty() {
                continue;
            }
            let Ok(command) = key.get_value::<String, _>(&value_name) else {
                continue;
            };
            if !command_references_location(&command, location) {
                continue;
            }
            let full_key = format!("{}\\{}", hive_label, key_path);
            let item_path = encode_registry_value_path(&full_key, &value_name);
            let canonical = item_path.to_lowercase();
            if !seen.insert(canonical) {
                continue;
            }
            output.push(LeftoverItem {
                path: item_path,
                item_type: "RegistryValue".to_string(),
                size_mb: 0.0,
                selected: true,
            });
        }
    }
}

fn scan_app_paths(
    context: &ExtraScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    let Some(location) = context.install_location.as_deref() else {
        return;
    };
    let roots: [(winreg::HKEY, &str, &str); 4] = [
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths"),
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths"),
    ];

    for (hive, hive_label, key_path) in roots {
        let Ok(root) = RegKey::predef(hive).open_subkey_with_flags(key_path, KEY_READ) else {
            continue;
        };
        for subkey_name in root.enum_keys().filter_map(|name| name.ok()) {
            let Ok(subkey) = root.open_subkey_with_flags(&subkey_name, KEY_READ) else {
                continue;
            };
            let default_path: String = subkey.get_value("").unwrap_or_default();
            if !command_references_location(&default_path, location) {
                continue;
            }
            let full_key = format!("{}\\{}\\{}", hive_label, key_path, subkey_name);
            let canonical = full_key.to_lowercase();
            if !seen.insert(canonical) {
                continue;
            }
            output.push(LeftoverItem {
                path: full_key,
                item_type: "Registry".to_string(),
                size_mb: 0.0,
                selected: true,
            });
        }
    }
}

/// 扫描 COM CLSID 中 InprocServer32 / LocalServer32 指向安装目录的注册项
fn scan_com_entries(
    context: &ExtraScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    let Some(location) = context.install_location.as_deref() else {
        return;
    };
    let roots: [(winreg::HKEY, &str, &str); 3] = [
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\Classes\CLSID"),
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\Classes\WOW6432Node\CLSID"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\Classes\CLSID"),
    ];

    for (hive, hive_label, key_path) in roots {
        let Ok(root) = RegKey::predef(hive).open_subkey_with_flags(key_path, KEY_READ) else {
            continue;
        };
        for clsid in root.enum_keys().filter_map(|name| name.ok()) {
            let Ok(clsid_key) = root.open_subkey_with_flags(&clsid, KEY_READ) else {
                continue;
            };
            let points_to_app = ["InprocServer32", "LocalServer32"]
                .iter()
                .any(|server_key| {
                    clsid_key
                        .open_subkey_with_flags(server_key, KEY_READ)
                        .ok()
                        .and_then(|key| key.get_value::<String, _>("").ok())
                        .map(|path| command_references_location(&path, location))
                        .unwrap_or(false)
                });
            if !points_to_app {
                continue;
            }
            let full_key = format!("{}\\{}\\{}", hive_label, key_path, clsid);
            let canonical = full_key.to_lowercase();
            if !seen.insert(canonical) {
                continue;
            }
            output.push(LeftoverItem {
                path: full_key,
                item_type: "Registry".to_string(),
                size_mb: 0.0,
                selected: true,
            });
        }
    }
}

/// 命令/路径文本是否引用安装目录（展开环境变量，统一斜杠与大小写，按路径边界判断）
fn command_references_location(command_or_path: &str, normalized_location: &str) -> bool {
    let location = normalized_location.trim_matches('"').replace('/', "\\").to_lowercase();
    if location.is_empty() {
        return false;
    }
    let expanded = expand_windows_environment_variables(command_or_path)
        .replace('/', "\\")
        .to_lowercase();
    let boundary = format!("{}\\", location);
    expanded == location
        || expanded.starts_with(&format!("\"{}\"", location))
        || expanded.contains(&boundary)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn shortcut_matches_app_name_with_spaces_or_hyphens() {
        assert!(shortcut_name_matches(
            Path::new(r"C:\Users\A\Desktop\Beekeeper Studio.lnk"),
            "beekeeper studio",
            "beekeeper studio"
        ));
        assert!(shortcut_name_matches(
            Path::new(r"C:\Users\A\Desktop\Beekeeper-Studio.lnk"),
            "beekeeper studio",
            "beekeeper studio"
        ));
        assert!(!shortcut_name_matches(
            Path::new(r"C:\Users\A\Desktop\Other App.lnk"),
            "beekeeper studio",
            "beekeeper studio"
        ));
        assert!(!shortcut_name_matches(
            Path::new(r"C:\Users\A\Desktop\Beekeeper Studio.txt"),
            "beekeeper studio",
            "beekeeper studio"
        ));
    }

    /// 更新器目录：`<应用名>-updater` 常见写法都要命中，其他后缀不能误判
    #[test]
    fn updater_folder_name_matches_common_spellings() {
        for component in [
            "uTools-updater",
            "uTools_updater",
            "uTools updater",
            "uToolsUpdater",
        ] {
            assert!(
                updater_folder_name_matches(component, "uTools 8.0.2", "utools"),
                "{component} 应识别为 uTools 更新器目录"
            );
        }
        assert!(updater_folder_name_matches(
            "Beekeeper Studio-updater",
            "Beekeeper Studio",
            "beekeeper studio"
        ));
        for component in ["uTools", "uTools-cache", "uTools-updater-old", "Other-updater"] {
            assert!(
                !updater_folder_name_matches(component, "uTools 8.0.2", "utools"),
                "{component} 不能误判为更新器目录"
            );
        }
    }

    #[test]
    fn registry_value_path_round_trips() {
        let encoded = encode_registry_value_path(
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "My App",
        );
        assert_eq!(
            parse_registry_value_path(&encoded),
            Some((
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run".to_string(),
                "My App".to_string()
            ))
        );
        assert!(parse_registry_value_path(r"HKLM\Software\Foo").is_none());
    }

    #[test]
    fn startup_value_roots_are_strict() {
        assert!(is_startup_value_root(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run"
        ));
        assert!(is_startup_value_root(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\RunOnce"
        ));
        assert!(!is_startup_value_root(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run\SubKey"
        ));
        assert!(!is_startup_value_root(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Explorer"
        ));
    }

    #[test]
    fn command_reference_requires_path_boundary() {
        assert!(command_references_location(
            r#""C:\Program Files\App\app.exe" --startup"#,
            r"C:\Program Files\App"
        ));
        assert!(command_references_location(
            r"C:\Program Files\App\bin\updater.exe /quiet",
            r"C:\Program Files\App"
        ));
        // 前缀相似但目录不同的路径不能误判
        assert!(!command_references_location(
            r"C:\Program Files\App2\app.exe",
            r"C:\Program Files\App"
        ));
    }
}
