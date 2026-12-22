// 应用卸载模块
// 负责执行卸载流程、扫描残留项、执行清理

use serde::{Deserialize, Serialize};

#[cfg(windows)]
use std::collections::HashSet;
#[cfg(windows)]
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
#[cfg(windows)]
use std::thread;
#[cfg(windows)]
use std::time::Duration;
#[cfg(windows)]
use walkdir::WalkDir;
#[cfg(windows)]
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
#[cfg(windows)]
use winreg::{HKEY, RegKey};
#[cfg(windows)]
use sysinfo::System;

/// 绝对不能作为删除目标的系统目录名
///
/// 必须按"整段路径名"精确匹配。早期这里用的是子串匹配，结果把
/// `RoachPet-1.0.0-windows-x64-portable` 这类便携应用目录（名字里带 windows）
/// 误判成系统目录，直接拒绝卸载——这是必须避免的误伤。
#[cfg(windows)]
const PROTECTED_DIRECTORY_NAMES: &[&str] = &[
    "windows",
    "system32",
    "syswow64",
    "winsxs",
    "windowsapps",
    "windows defender",
    "common files",
    "microsoft",
    "webview2",
    "tauri",
    "$recycle.bin",
    "system volume information",
    "recovery",
    "boot",
    "perflogs",
    "msocache",
];

/// 目录指纹最多统计的条目数：限制轮询成本，避免超大安装目录拖慢等待
#[cfg(windows)]
const MAX_FINGERPRINT_ENTRIES: usize = 5_000;
/// 等待卸载完成的最大轮数（每轮 1 秒）
#[cfg(windows)]
const MAX_WAIT_ROUNDS: usize = 60;
/// 连续多少轮"目录无变化"后认定卸载完成
#[cfg(windows)]
const STABLE_ROUNDS_TO_FINISH: u32 = 2;
/// 卸载器进程占着目录但无动静时，最多再等多少轮
#[cfg(windows)]
const MAX_IDLE_BUSY_ROUNDS: u32 = 30;

/// 卸载请求参数
/// 支持按 app_id（通常传显示名）或 registry_path 定位应用
#[derive(Debug, Deserialize)]
pub struct UninstallInput {
    pub app_id: Option<String>,
    pub registry_path: Option<String>,
    /// 前端传入的安装路径（scanner 可能从 DisplayIcon 推导得出，
    /// 此时注册表中的 InstallLocation 实际为空，强删需要这个字段才能定位目录）
    pub install_location: Option<String>,
    /// 扫描器识别到的实际可执行文件，用于校验“通用目录名 + 应用 exe”的便携应用。
    pub display_icon: Option<String>,
    /// 是否使用回收站（null/None 默认 true，即移入回收站而非彻底删除）
    pub use_recycle_bin: Option<bool>,
    /// 强制删除预览中用户选中的安装目录直接子项；None 表示删除整个安装目录。
    pub selected_paths: Option<Vec<String>>,
}

#[cfg(windows)]
fn sanitize_search_text(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .trim_matches('"')
        .to_string()
}

#[cfg(windows)]
#[derive(Debug, Clone)]
struct StrictScanContext {
    app_name_exact: String,
    app_folder_name: String,
    publisher_name: Option<String>,
    install_location: Option<String>,
    uninstall_path_hints: Vec<String>,
}

#[cfg(windows)]
fn normalize_match_text(raw: &str) -> String {
    sanitize_search_text(raw).to_lowercase()
}

#[cfg(windows)]
pub(crate) fn normalize_windows_path(raw: &str) -> String {
    normalize_match_text(raw).replace('/', r"\")
}

#[cfg(windows)]
fn extract_last_path_component(path: &str) -> Option<String> {
    let normalized = normalize_windows_path(path);
    if normalized.is_empty() {
        return None;
    }

    Path::new(&normalized)
        .file_name()
        .map(|v| normalize_match_text(&v.to_string_lossy()))
        .filter(|v| !v.is_empty())
}

#[cfg(windows)]
fn build_strict_scan_context(
    app_name: &str,
    publisher: Option<&str>,
    install_location: Option<&str>,
) -> Option<StrictScanContext> {
    let app_name_exact = normalize_match_text(app_name);
    if app_name_exact.is_empty() {
        return None;
    }

    let install_location = install_location
        .map(normalize_windows_path)
        .filter(|v| !v.is_empty());

    let app_folder_name = install_location
        .as_deref()
        .and_then(extract_last_path_component)
        .or_else(|| {
            app_name_exact
                .split(|c: char| matches!(c, '\\' | '/' | ':' | '"' | '*' | '?' | '<' | '>' | '|'))
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .max_by_key(|v| v.len())
                .map(|v| v.to_string())
        })?;

    let publisher_name = publisher
        .map(normalize_match_text)
        .filter(|v| !v.is_empty());

    let uninstall_path_hints = collect_uninstall_path_hints(&app_name_exact, install_location.as_deref());

    Some(StrictScanContext {
        app_name_exact,
        app_folder_name,
        publisher_name,
        install_location,
        uninstall_path_hints,
    })
}

#[cfg(windows)]
fn matches_keywords(text: &str, keywords: &[String]) -> bool {
    keywords.iter().any(|kw| keyword_matches(text, kw))
}

#[cfg(windows)]
fn keyword_matches(text: &str, keyword: &str) -> bool {
    if keyword.is_empty() {
        return false;
    }

    if keyword.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return contains_ascii_keyword_with_boundary(text, keyword);
    }

    text.contains(keyword)
}

#[cfg(windows)]
fn contains_ascii_keyword_with_boundary(text: &str, keyword: &str) -> bool {
    for (start, _) in text.match_indices(keyword) {
        let end = start + keyword.len();

        let before_is_word = if start == 0 {
            false
        } else {
            text[..start]
                .chars()
                .last()
                .map(|c| c.is_ascii_alphanumeric())
                .unwrap_or(false)
        };

        let after_is_word = if end >= text.len() {
            false
        } else {
            text[end..]
                .chars()
                .next()
                .map(|c| c.is_ascii_alphanumeric())
                .unwrap_or(false)
        };

        if !before_is_word && !after_is_word {
            return true;
        }
    }

    false
}

#[cfg(windows)]
fn is_safe_registry_cleanup_target(
    hkey: HKEY,
    sub_path: &str,
    keywords: &[String],
    install_location: Option<&str>,
) -> bool {
    let normalized = sub_path.trim().trim_matches('\\').to_lowercase();
    if normalized.is_empty() || normalized == "software" {
        return false;
    }

    if is_blacklisted_registry_path(hkey, &normalized) {
        return false;
    }

    // 仅允许清理 Software 子树，避免触碰系统关键分支
    if !normalized.starts_with("software\\") {
        return false;
    }

    // 顶层供应商目录风险高（如 Software\Microsoft），至少要求二级路径
    if normalized.split('\\').count() < 3 {
        return false;
    }

    let key = match RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ) {
        Ok(v) => v,
        Err(_) => return false,
    };

    // 空键可安全删除（常见于卸载后残留空壳）
    if is_registry_key_empty(&key) {
        return true;
    }

    if !keywords.is_empty() && registry_key_belongs_to_app(&key, &normalized, keywords) {
        return true;
    }

    // 应用注册项（App Paths / CLSID / 文件关联）的键名往往不含应用名，
    // 用“键值是否指向安装目录”作为归属证据，避免误删其他应用的同名注册项。
    install_location
        .map(|location| registry_key_points_to_location(&key, location))
        .unwrap_or(false)
}

/// 判断安装目录是否足够具体（不能是盘符根或一级浅层目录）
#[cfg(windows)]
fn is_specific_install_location(install_location: &str) -> bool {
    let path = Path::new(install_location.trim());
    if !path.is_absolute() {
        return false;
    }
    path.parent()
        .and_then(|parent| parent.parent())
        .is_some()
}

/// 注册表键（自身及两层子键）的值中是否有路径落在安装目录内
#[cfg(windows)]
fn registry_key_points_to_location(key: &RegKey, install_location: &str) -> bool {
    if !is_specific_install_location(install_location) {
        return false;
    }
    let normalized_location = normalize_windows_path(install_location)
        .trim_end_matches('\\')
        .to_string();
    scan_key_values_for_path(key, &normalized_location, 2)
}

#[cfg(windows)]
fn scan_key_values_for_path(key: &RegKey, normalized_location: &str, depth: u8) -> bool {
    for (value_name, _) in key.enum_values().filter_map(|value| value.ok()) {
        let Ok(text) = key.get_value::<String, _>(&value_name) else {
            continue;
        };
        let expanded = expand_windows_environment_variables(&text);
        let normalized = normalize_windows_path(&expanded);
        if normalized == normalized_location
            || normalized.starts_with(&format!("{}\\", normalized_location))
            || normalized.contains(&format!("{}\\", normalized_location))
        {
            return true;
        }
    }
    if depth == 0 {
        return false;
    }
    for child_name in key.enum_keys().filter_map(|name| name.ok()) {
        if let Ok(child) = key.open_subkey_with_flags(&child_name, KEY_READ) {
            if scan_key_values_for_path(&child, normalized_location, depth - 1) {
                return true;
            }
        }
    }
    false
}

#[cfg(windows)]
fn is_registry_key_empty(key: &RegKey) -> bool {
    key.enum_keys().next().is_none() && key.enum_values().next().is_none()
}

#[cfg(windows)]
fn registry_key_belongs_to_app(key: &RegKey, sub_path: &str, keywords: &[String]) -> bool {
    if matches_keywords(sub_path, keywords) {
        return true;
    }

    let display_name: String = key.get_value("DisplayName").unwrap_or_default();
    let publisher: String = key.get_value("Publisher").unwrap_or_default();
    let install_location: String = key.get_value("InstallLocation").unwrap_or_default();
    let uninstall_string: String = key.get_value("UninstallString").unwrap_or_default();

    [display_name, publisher, install_location, uninstall_string]
        .into_iter()
        .map(|v| sanitize_search_text(&v).to_lowercase())
        .any(|v| !v.is_empty() && matches_keywords(&v, keywords))
}

#[cfg(windows)]
fn wait_until_uninstalled(input: &UninstallInput, store_package: Option<&str>) -> bool {
    // 卸载进程已退出，等待子进程启动（Inno Setup 等会 fork 自身到临时目录再执行）
    thread::sleep(Duration::from_millis(2000));

    // MS Store 应用没有卸载注册表键，只能用 Appx 包是否还在来判断
    if let Some(package_full_name) = store_package {
        for _ in 0..60 {
            if !crate::app_manager::appx::is_package_installed(package_full_name) {
                return true;
            }
            thread::sleep(Duration::from_millis(1000));
        }
        return false;
    }

    let install_location = resolve_install_location(input);
    let install_path = install_location.as_deref().map(Path::new);
    let mut previous_fingerprint = install_path.and_then(directory_fingerprint);
    // 连续"无变化"轮数：达到阈值即认定结束
    let mut stable_rounds = 0u32;
    // 已经观察到目录变化后，卸载器进程「占着但没动静」的连续轮数
    let mut idle_busy_rounds = 0u32;
    // 是否见过目录变化：没见过就没有理由因为进程存在而继续等
    let mut seen_change = false;

    for _ in 0..MAX_WAIT_ROUNDS {
        let still_installed = is_application_still_installed(input);
        let fingerprint = install_path.and_then(directory_fingerprint);

        // 主判据：目录仍在变小，说明卸载器正在删除。
        // 安装目录往往先被删掉顶层 exe，此时"还有没有 exe"已经为假，
        // 只看它就会过早判定完成（PyCharm 这类卸载器正是如此）。
        let shrinking = matches!(
            (previous_fingerprint, fingerprint),
            (Some(before), Some(after)) if after < before
        );

        if shrinking {
            seen_change = true;
            idle_busy_rounds = 0;
            stable_rounds = 0;
        } else if seen_change && install_path.map(has_process_touching_directory).unwrap_or(false) {
            // 辅助判据：卸载器进程还在，但目录暂时没动（可能在等用户点下一步）。
            // 只在"本来就见过变化"时才继续等，且设上限——否则停在完成页的卸载器
            // 会让等待白白拖满，最后反而报"未卸载成功"。
            idle_busy_rounds += 1;
            stable_rounds = 0;
            if idle_busy_rounds > MAX_IDLE_BUSY_ROUNDS {
                return !still_installed;
            }
        } else if !still_installed {
            stable_rounds += 1;
            // 连续两轮没有变化才算结束，避免卸载器在两步操作之间被误判
            if stable_rounds >= STABLE_ROUNDS_TO_FINISH {
                return true;
            }
        } else {
            stable_rounds = 0;
        }

        previous_fingerprint = fingerprint;
        thread::sleep(Duration::from_millis(1000));
    }
    false
}

/// 解析安装目录：优先用前端传入的路径，其次从卸载注册表项读取
#[cfg(windows)]
fn resolve_install_location(input: &UninstallInput) -> Option<String> {
    input
        .install_location
        .as_ref()
        .map(|location| sanitize_search_text(location))
        .filter(|location| !location.is_empty())
        .or_else(|| {
            let registry_path = input.registry_path.as_ref()?.trim();
            let (hkey, sub_path) = parse_registry_path(registry_path)?;
            let key = RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ).ok()?;
            read_install_location_with_fallback(&key)
        })
}

/// 目录是否仍在被卸载相关进程使用
///
/// 两个判据：进程可执行文件位于该目录内，或命令行里出现该目录
/// （很多卸载器会把自己复制到临时目录再执行，此时只有命令行能对上）。
#[cfg(windows)]
fn has_process_touching_directory(dir: &Path) -> bool {
    let location = dir.to_string_lossy().trim_end_matches('\\').to_lowercase();
    if location.is_empty() {
        return false;
    }

    let mut system = System::new_all();
    system.refresh_all();
    let current_pid = std::process::id();

    system.processes().iter().any(|(pid, process)| {
        // 绝不把自己算进去
        if pid.as_u32() == current_pid {
            return false;
        }
        let command_line: Vec<String> = process
            .cmd()
            .iter()
            .map(|argument| argument.to_string_lossy().to_string())
            .collect();
        process_touches_directory(process.exe(), &command_line, &location)
    })
}

/// 进程是否正在使用该目录（纯判据，便于单测）
///
/// 两个条件：可执行文件位于目录内，或命令行里出现该目录。
/// 后半条是必要的——很多卸载器会把自己复制到临时目录再执行，
/// 此时只有命令行（通常带上安装目录作为参数）能对上。
#[cfg(windows)]
fn process_touches_directory(exe: Option<&Path>, command_line: &[String], location: &str) -> bool {
    if location.is_empty() {
        return false;
    }
    if let Some(exe) = exe {
        let exe_lower = exe.to_string_lossy().to_lowercase();
        if exe_lower.starts_with(&format!("{}\\", location)) {
            return true;
        }
    }
    command_line
        .iter()
        .any(|argument| argument.to_lowercase().contains(location))
}

/// 目录变化指纹（只统计两层，代价可控）
///
/// 取两层目录的"条目数 + 修改时间"混合值：卸载器删除文件或子目录都会让
/// 对应目录的修改时间变化，据此判断卸载是否仍在进行。
/// 刻意不做全量遍历——实测 20 万文件的目录全量统计要几十秒，不能放进轮询。
#[cfg(windows)]
fn directory_fingerprint(dir: &Path) -> Option<u64> {
    if !dir.is_dir() {
        return None;
    }

    let mut fingerprint: u64 = 0;
    for (index, entry) in WalkDir::new(dir)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .take(MAX_FINGERPRINT_ENTRIES)
        .enumerate()
    {
        fingerprint = fingerprint.wrapping_add((index as u64 + 1).wrapping_mul(31));
        if let Ok(metadata) = entry.metadata() {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0);
            fingerprint = fingerprint.wrapping_add(modified);
        }
    }
    Some(fingerprint)
}

#[cfg(windows)]
fn is_application_still_installed(input: &UninstallInput) -> bool {
    // 文件系统是卸载完成的强证据：很多卸载器会延迟删除注册表键，不能只看注册表判断失败。
    if let Some(location) = resolve_install_location(input) {
        return directory_contains_executables(Path::new(&location));
    }

    // 没有可用安装路径时，注册表键仍是保守兜底证据，避免误报卸载成功。
    if let Some(registry_path) = input.registry_path.as_ref().filter(|p| !p.trim().is_empty()) {
        if let Some((hkey, sub_path)) = parse_registry_path(registry_path) {
            if RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ).is_ok() {
                return true;
            }
        }
    }

    // 最后按 DisplayName 搜索注册表，覆盖扫描结果没有 registry_path 的应用。
    if let Some(app_id) = input.app_id.as_ref() {
        if find_uninstall_by_display_name(app_id).is_some() {
            return true;
        }
    }

    false
}

/// 检查目录顶层是否仍包含 exe/dll 文件，用于判断卸载器是否已执行清理
#[cfg(windows)]
fn directory_contains_executables(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }

    // 只检查两层，既能覆盖常见的 bin 子目录，又避免每秒递归整个大型安装目录。
    for entry in WalkDir::new(dir)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
            let lower = ext.to_lowercase();
            if lower == "exe" || lower == "dll" {
                return true;
            }
        }
    }
    false
}

/// 残留项结构
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct LeftoverItem {
    pub path: String,
    pub item_type: String, // Folder | File | Registry
    pub size_mb: f64,
    pub selected: bool,
}

/// 卸载命令返回结果
#[derive(Debug, Serialize, Deserialize)]
pub struct UninstallResult {
    pub success: bool,
    /// 安装目录是否已完全移除；部分选择删除时 success 仍可为 true，但不能从缓存和历史中移除应用。
    pub application_removed: bool,
    pub message: String,
    pub command: Option<String>,
    pub leftovers: Vec<LeftoverItem>,
    /// 本次实际释放的字节数（被占用/未删除的项目不计入）
    #[serde(default)]
    pub freed_bytes: u64,
    /// 因文件被占用而安排到重启后自动删除的项目
    #[serde(default)]
    pub scheduled_for_reboot: Vec<String>,
}

/// 清理执行结果
#[derive(Debug, Serialize, Deserialize)]
pub struct CleanupResult {
    pub success: bool,
    pub message: String,
    pub cleaned_count: usize,
    pub failed_items: Vec<String>,
    /// 本次实际释放的字节数
    #[serde(default)]
    pub freed_bytes: u64,
    /// 因文件被占用而安排到重启后自动删除的项目
    #[serde(default)]
    pub scheduled_for_reboot: Vec<String>,
}

/// 应用相关进程（强制删除 / 残留清理前提示用户先结束它们）
#[derive(Debug, Serialize)]
pub struct AppProcessInfo {
    pub pid: u32,
    pub name: String,
    pub exe_path: String,
}

/// 结束进程的结果
#[derive(Debug, Serialize)]
pub struct ProcessKillResult {
    /// 成功结束的进程数
    pub killed: u32,
    /// 结束失败的原因（含进程名）
    pub failed: Vec<String>,
}

/// 判断进程是否属于目标应用
///
/// 两条判据（任一成立即可，且都必须排除系统目录里的同名进程）：
/// 1. 进程可执行文件位于安装目录内 —— 最强证据
/// 2. 进程名与应用名一致（忽略大小写与 .exe）
///
/// 单独抽出便于单测：结束进程是不可逆操作，判定逻辑必须可验证。
#[cfg(windows)]
fn is_related_process(
    exe_path: Option<&Path>,
    process_name: &str,
    install_location: Option<&Path>,
    app_name: &str,
) -> bool {
    // 系统目录里的进程永不结束：即使名字撞上也不能动（如 explorer、svchost）
    if let Some(exe) = exe_path {
        let exe_lower = exe.to_string_lossy().to_lowercase();
        if exe_lower.contains(r"\windows\") || exe_lower.contains(r"\windows\system32") {
            return false;
        }
    }

    if let (Some(exe), Some(location)) = (exe_path, install_location) {
        let exe_lower = exe.to_string_lossy().to_lowercase();
        let location_lower = location.to_string_lossy().trim_end_matches('\\').to_lowercase();
        if !location_lower.is_empty()
            && (exe_lower == location_lower || exe_lower.starts_with(&format!("{}\\", location_lower)))
        {
            return true;
        }
    }

    let app_lower = app_name.trim().to_lowercase();
    if app_lower.is_empty() {
        return false;
    }
    let name_lower = process_name.trim().to_lowercase();
    let name_without_ext = name_lower.strip_suffix(".exe").unwrap_or(&name_lower);
    name_lower == app_lower
        || name_without_ext == app_lower
        || name_without_ext == app_lower.strip_suffix(".exe").unwrap_or(&app_lower)
}

/// 列出目标应用正在运行的进程
#[tauri::command]
pub fn list_app_processes(
    install_location: Option<String>,
    app_name: Option<String>,
) -> Result<Vec<AppProcessInfo>, String> {
    #[cfg(windows)]
    {
        let location = install_location
            .as_deref()
            .map(sanitize_search_text)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let name = app_name.unwrap_or_default();

        let mut system = System::new_all();
        system.refresh_all();
        let current_pid = std::process::id();

        let mut processes: Vec<AppProcessInfo> = system
            .processes()
            .iter()
            .filter(|(pid, process)| {
                // 绝不把 Viap 自己列进来
                pid.as_u32() != current_pid
                    && is_related_process(
                        process.exe(),
                        &process.name().to_string_lossy(),
                        location.as_deref(),
                        &name,
                    )
            })
            .map(|(pid, process)| AppProcessInfo {
                pid: pid.as_u32(),
                name: process.name().to_string_lossy().to_string(),
                exe_path: process
                    .exe()
                    .map(|path| path.to_string_lossy().to_string())
                    .unwrap_or_default(),
            })
            .collect();

        processes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(processes)
    }

    #[cfg(not(windows))]
    {
        let _ = (install_location, app_name);
        Ok(Vec::new())
    }
}

/// 结束目标应用的进程
///
/// 不信任前端传来的 PID 列表：逐个重新校验（仍属于该应用）后才结束，
/// 避免过期/伪造的 PID 误杀无关进程。
#[tauri::command]
pub fn kill_app_processes(
    pids: Vec<u32>,
    install_location: Option<String>,
    app_name: Option<String>,
) -> Result<ProcessKillResult, String> {
    #[cfg(windows)]
    {
        let location = install_location
            .as_deref()
            .map(sanitize_search_text)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let name = app_name.unwrap_or_default();
        let current_pid = std::process::id();

        let mut system = System::new_all();
        system.refresh_all();

        let mut killed = 0u32;
        let mut failed: Vec<String> = Vec::new();

        for pid_value in pids {
            if pid_value == current_pid {
                continue;
            }
            let Some(process) = system.process(sysinfo::Pid::from_u32(pid_value)) else {
                continue;
            };
            let process_name = process.name().to_string_lossy().to_string();
            if !is_related_process(process.exe(), &process_name, location.as_deref(), &name) {
                failed.push(crate::localized_format!("{}（已跳过：不再属于该应用）",
                    "{} (skipped because it no longer belongs to this app)", process_name));
                continue;
            }
            if process.kill() {
                killed += 1;
            } else {
                failed.push(format!("{}（PID {}）", process_name, pid_value));
            }
        }

        Ok(ProcessKillResult { killed, failed })
    }

    #[cfg(not(windows))]
    {
        let _ = (pids, install_location, app_name);
        Ok(ProcessKillResult { killed: 0, failed: Vec::new() })
    }
}

/// 卸载命令预览结果
#[derive(Debug, Serialize, Deserialize)]
pub struct UninstallPreview {
    pub commands: Vec<String>,
}

/// 预览卸载命令（不执行）
/// 供前端在确认对话框中展示即将运行的卸载命令
pub fn preview_uninstall(input: UninstallInput) -> Result<UninstallPreview, String> {
    #[cfg(windows)]
    {
        let commands = resolve_uninstall_commands(&input)?;
        Ok(UninstallPreview { commands })
    }

    #[cfg(not(windows))]
    {
        let _ = input;
        Ok(UninstallPreview { commands: vec![crate::i18n::text("仅支持 Windows", "Windows only").to_string()] })
    }
}

/// 强制删除（跳过卸载器）
/// 用于卸载程序已损坏/缺失的场景，直接删除安装目录并清理注册表
/// 返回被删除的路径列表，供前端决定是否继续残留扫描
pub fn force_remove_application(input: UninstallInput) -> Result<UninstallResult, String> {
    #[cfg(windows)]
    {
        let app_name = input
            .app_id
            .as_deref()
            .unwrap_or(crate::i18n::text("未知应用", "Unknown app"))
            .to_string();
        let use_recycle = input.use_recycle_bin.unwrap_or(true);

        let outcome = execute_force_remove(&input, use_recycle)?;
        let ForceRemoveOutcome {
            deleted_files,
            deleted_registry,
            install_location,
            application_removed,
            freed_bytes,
            scheduled_for_reboot,
        } = outcome;

        // 写入操作日志（审计追溯）
        crate::storage::operation_log::add_operation_log(
            &app_name,
            "force_remove",
            if application_removed { "success" } else { "partial" },
            &crate::localized_format!("强制删除完成，文件已删除:{}, 注册表已清理:{}",
                "Force removal complete. Files removed: {}, registry cleaned: {}", deleted_files, deleted_registry),
            Some(if use_recycle { "recycle_bin" } else { "permanent" }),
        );

        // 清理该应用的迁移记录和兜底元数据（避免已卸载的应用仍显示为"已迁移"）
        if application_removed {
            if let Some(ref loc) = install_location {
                crate::storage::history::delete_migration_record_by_path(loc);
            }
        }

        let parts: Vec<&str> = vec![
            if deleted_files { Some(crate::i18n::text("文件已删除", "Files removed")) } else { None },
            if deleted_registry { Some(crate::i18n::text("注册表已清理", "Registry cleaned")) } else { None },
        ]
        .into_iter()
        .flatten()
        .collect();

        let method_label = if use_recycle { crate::i18n::text("（已移入回收站）", " (moved to Recycle Bin)") } else { "" };
        // 释放量与"重启后自动删除"都直接写进消息：用户最关心的就是这两点
        let freed_label = if freed_bytes > 0 {
            crate::localized_format!("，已释放 {}",
                ", {} freed", crate::migration::format_bytes(freed_bytes))
        } else {
            String::new()
        };
        let reboot_label = if scheduled_for_reboot.is_empty() {
            String::new()
        } else {
            crate::localized_format!("\n其中 {} 项正被占用，已安排在下次重启时自动删除。",
                    "\n{} locked items are scheduled for deletion at the next restart.",
                scheduled_for_reboot.len()
            )
        };

        Ok(UninstallResult {
            success: true,
            application_removed,
            message: crate::localized_format!("强制删除完成：{}{}{}。{}{}",
                    "Force removal complete: {}{}{}. {}{}",
                parts.join("，"),
                freed_label,
                method_label,
                if application_removed {
                    crate::i18n::text("建议运行残留扫描彻底清理。", "Run a leftover scan to check for additional items.")
                } else {
                    crate::i18n::text("安装目录仍保留未选项目，请继续处理剩余内容。", "Unselected items remain in the installation folder.")
                },
                reboot_label,
            ),
            command: Some("force_remove".to_string()),
            leftovers: Vec::new(),
            freed_bytes,
            scheduled_for_reboot,
        })
    }

    #[cfg(not(windows))]
    {
        let _ = input;
        Ok(UninstallResult {
            success: false,
            application_removed: false,
            message: crate::i18n::text("强制删除仅支持 Windows", "Force removal is available only on Windows").to_string(),
            command: None,
            leftovers: Vec::new(),
        })
    }
}

/// 预览强制删除：扫描安装目录，列出将被删除的所有文件和子目录
/// 前端通过此接口获取文件列表，展示给用户确认后再执行 force_remove_application
pub fn preview_force_remove(input: UninstallInput) -> Result<Vec<LeftoverItem>, String> {
    #[cfg(windows)]
    {
        let install_location = input
            .install_location
            .as_ref()
            .ok_or(crate::i18n::text("缺少安装路径参数", "Installation path is missing"))?;
        let dir = Path::new(install_location);
        if !dir.exists() || !dir.is_dir() {
            return Err(crate::localized_format!("安装目录不存在: {}",
                "Installation folder does not exist: {}", install_location));
        }

        let mut items: Vec<LeftoverItem> = Vec::new();
        // 读取失败不能伪装成空目录，否则前端可能跳过预览直接删除整个安装目录。
        let entries = std::fs::read_dir(dir)
            .map_err(|e| crate::localized_format!("无法读取安装目录 {}: {}",
                "Could not read installation folder {}: {}", install_location, e))?;
        // 仅展示顶级内容（文件 + 子目录），子目录标注体积。
        for entry in entries {
            let entry = entry
                .map_err(|e| crate::localized_format!("读取安装目录项目失败: {}",
                    "Could not read an installation folder entry: {}", e))?;
            let path = entry.path();
            let item_type = if path.is_dir() { "Folder" } else { "File" };
            let size_mb = if path.is_dir() {
                bytes_to_mb(compute_dir_size(&path))
            } else {
                bytes_to_mb(path.metadata().map(|m| m.len()).unwrap_or(0))
            };
            items.push(LeftoverItem {
                path: path.to_string_lossy().to_string(),
                item_type: item_type.to_string(),
                size_mb,
                selected: true,
            });
        }

        // 按体积降序排列，大文件排前面
        items.sort_by(|a, b| b.size_mb.partial_cmp(&a.size_mb).unwrap_or(std::cmp::Ordering::Equal));

        Ok(items)
    }

    #[cfg(not(windows))]
    {
        let _ = input;
        Ok(Vec::new())
    }
}

#[cfg(windows)]
struct ForceRemoveOutcome {
    deleted_files: bool,
    deleted_registry: bool,
    install_location: Option<String>,
    application_removed: bool,
    freed_bytes: u64,
    scheduled_for_reboot: Vec<String>,
}

/// 判断用户勾选的顶层项是否覆盖安装目录当前全部内容。
///
/// 全覆盖时按“整体删除安装目录”处理：目录内只要有被占用文件，整棵目录树
/// 都会进入重启后删除，并且注册表同步清理；否则目录删不掉却把注册表留着，
/// 会留下“已安装但卸载器已消失”的半成品状态。
#[cfg(windows)]
fn selection_covers_install_dir(
    install_path: &Path,
    selected_targets: &[PathBuf],
) -> Result<bool, String> {
    let entries = fs::read_dir(install_path).map_err(|e| crate::localized_format!(
        "读取安装目录失败 {}: {}",
        "Could not read installation folder {}: {}", install_path.display(), e
    ))?;
    let mut top_level: HashSet<String> = HashSet::new();
    for entry in entries {
        let entry = entry.map_err(|e| crate::localized_format!(
            "读取安装目录条目失败 {}: {}",
            "Could not read an installation folder entry in {}: {}", install_path.display(), e
        ))?;
        top_level.insert(
            normalize_windows_path(&entry.path().to_string_lossy())
                .trim_end_matches('\\')
                .to_string(),
        );
    }
    if top_level.is_empty() {
        return Ok(false);
    }
    let selected: HashSet<String> = selected_targets
        .iter()
        .map(|path| {
            normalize_windows_path(&path.to_string_lossy())
                .trim_end_matches('\\')
                .to_string()
        })
        .collect();
    Ok(top_level == selected)
}

#[cfg(windows)]
fn execute_force_remove(
    input: &UninstallInput,
    use_recycle_bin: bool,
) -> Result<ForceRemoveOutcome, String> {
    let mut deleted_files = false;
    let mut deleted_registry = false;
    let mut freed_bytes: u64 = 0;
    let mut scheduled_for_reboot: Vec<String> = Vec::new();

    let app_id = input
        .app_id
        .as_deref()
        .unwrap_or("");
    let mut registry_targets: Vec<(HKEY, String)> = Vec::new();

    // 优先使用前端传入的安装路径（scanner 可能从 DisplayIcon 推导）
    let mut install_location: Option<String> = input
        .install_location
        .as_ref()
        .map(|v| sanitize_search_text(v))
        .filter(|v| !v.is_empty());

    // 按 registry_path 定位安装目录（补充 install_location + 删除注册表键）
    if let Some(registry_path) = input.registry_path.as_ref().filter(|p| !p.trim().is_empty()) {
        if let Some((hkey, sub_path)) = parse_registry_path(registry_path) {
            if let Ok(key) = RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ) {
                // 如果前端没传安装路径，尝试从注册表读取（含 DisplayIcon 回退推导）
                if install_location.is_none() {
                    install_location = read_install_location_with_fallback(&key);
                }
            }

            // 先记录目标，等安装文件处理成功后再删除注册表，避免留下“已卸载但文件仍在”的半完成状态。
            registry_targets.push((hkey, sub_path.to_string()));
        }
    }

    // 按 app_id 回退查找安装目录和注册表
    if let Some(app_id_val) = input.app_id.as_ref() {
        let registry_roots: [(HKEY, &str); 4] = [
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        ];

        for (hkey, root) in registry_roots {
            let uninstall_key = match RegKey::predef(hkey).open_subkey_with_flags(root, KEY_READ) {
                Ok(v) => v,
                Err(_) => continue,
            };

            for subkey_name in uninstall_key.enum_keys().filter_map(|x| x.ok()) {
                let subkey = match uninstall_key.open_subkey_with_flags(&subkey_name, KEY_READ) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let dn: String = subkey.get_value("DisplayName").unwrap_or_default();
                if dn.trim().to_lowercase() != app_id_val.trim().to_lowercase() {
                    continue;
                }

                // 如果前端没传安装路径，尝试从注册表读取（含 DisplayIcon 回退推导）
                if install_location.is_none() {
                    install_location = read_install_location_with_fallback(&subkey);
                }

                // 记录匹配项，后续统一做安全检查后删除（不能只删第一条：
                // 同一应用可能同时存在 32/64 位或 HKCU/HKLM 多份卸载登记项）
                let full_path = format!(r"{}\{}", root, subkey_name);
                registry_targets.push((hkey, full_path));
                break; // 找到当前根下的匹配项，退出内层循环
            }
        }
    }

    let mut application_removed = install_location
        .as_deref()
        .map(|location| !Path::new(location).exists())
        .unwrap_or(true);

    // 删除安装目录（多重安全检查）
    if let Some(ref loc) = install_location {
        let install_path = Path::new(loc);
        if install_path.exists() {
            // 安全检查：验证目标目录确实是当前应用的目录，而非误识别的上级/无关目录
            validate_deletion_target(
                install_path,
                app_id,
                input.display_icon.as_deref(),
                input.registry_path.as_deref(),
            )?;

            let selected_targets = match input.selected_paths.as_ref() {
                Some(paths) => Some(resolve_force_delete_targets(install_path, Some(paths))?),
                None => None,
            };
            let full_removal = match selected_targets.as_ref() {
                None => true,
                Some(targets) => selection_covers_install_dir(install_path, targets)?,
            };

            if full_removal {
                let size = path_size_bytes(install_path);
                match delete_path_with_policy(install_path, use_recycle_bin)? {
                    DeleteOutcome::Deleted => {
                        freed_bytes += size;
                        application_removed = true;
                    }
                    DeleteOutcome::ScheduledOnReboot => {
                        scheduled_for_reboot.push(install_path.to_string_lossy().to_string());
                        // 整目录（含被占用项）已登记重启后删除，视为卸载动作完整：
                        // 同步清理注册表，避免重启后残留空壳卸载项卡在应用列表里
                        application_removed = true;
                    }
                }
                deleted_files = true;
            } else if let Some(targets) = selected_targets {
                // 部分勾选：只删所选顶层项，保留注册表与应用可识别性
                for path in targets {
                    if !path.exists() {
                        continue;
                    }
                    // 先量体积再删除：删除后就没法统计本次释放了多少空间
                    let size = path_size_bytes(&path);
                    match delete_path_with_policy(&path, use_recycle_bin)? {
                        DeleteOutcome::Deleted => freed_bytes += size,
                        DeleteOutcome::ScheduledOnReboot => {
                            scheduled_for_reboot.push(path.to_string_lossy().to_string())
                        }
                    }
                    deleted_files = true;
                }
                application_removed = !install_path.exists();
            }
        }
    }

    // 仅在安装目录已完整移除（或整目录已安排重启后删除）时删除卸载注册表项，
    // 部分勾选删除仍保留应用可识别性。
    if application_removed {
        let cleanup_keywords = build_keywords(app_id, None, install_location.as_deref());
        for (hkey, sub_path) in &registry_targets {
            if is_safe_registry_cleanup_target(
                *hkey,
                sub_path,
                &cleanup_keywords,
                install_location.as_deref(),
            ) {
                deleted_registry |= delete_registry_key_robust(*hkey, sub_path);
            }
        }
    }

    if !deleted_files && !deleted_registry {
        return Err(crate::i18n::text("未找到可清理的文件或注册表项。应用可能已被完全卸载。", "No files or registry entries found to clean up. The app may already be completely removed.").to_string());
    }

    // 安排重启删除的项统一记一次，供下次启动核对是否真的删掉了
    crate::storage::reboot_cleanup::record_pending_many(&scheduled_for_reboot, app_id);

    Ok(ForceRemoveOutcome {
        deleted_files,
        deleted_registry,
        install_location,
        application_removed,
        freed_bytes,
        scheduled_for_reboot,
    })
}

/// 删除目标必须位于盘符根以下至少两层（拒绝盘符根与 C:\Foo 这类直接子目录）。
/// 纯路径判断，便于单测覆盖。
#[cfg(windows)]
fn has_safe_deletion_depth(target: &Path) -> bool {
    target
        .parent()
        .and_then(|parent| parent.parent())
        .is_some()
}

/// 删除目标安全校验：确保不会误删无关目录
/// 多层防护：黑名单 → 路径深度 → 目录名匹配
#[cfg(windows)]
fn validate_deletion_target(
    target: &Path,
    app_id: &str,
    display_icon: Option<&str>,
    registry_path: Option<&str>,
) -> Result<(), String> {
    // 第 0 层：必须存在
    if !target.exists() {
        return Err(crate::localized_format!("目标路径不存在: {}",
            "Destination path does not exist: {}", target.display()));
    }

    // 第 1 层：黑名单（系统目录 / 通用父目录）
    if is_blacklisted_path(target) {
        return Err(crate::localized_format!("拒绝删除系统/受保护目录: {}。该目录在黑名单中。",
                "Refusing to delete protected system folder: {}",
            target.display()
        ));
    }

    // 第 2 层：路径深度检测，拒绝盘符根及其直接子目录（如 C:\Foo）。
    // 至少需要两级目录深度（例如 C:\Users\xxx\AppName）。
    if !has_safe_deletion_depth(target) {
        return Err(crate::localized_format!(
            "拒绝删除盘符根或直接位于盘符根下的目录: {}。至少需要两级目录深度。",
            "Refusing to delete a drive root or a folder directly under it: {}. The path must be at least two folders deep.",
            target.display()
        ));
    }

    // 第 3 层：目录名与应用名匹配检测。
    // 目录名匹配是最强的低成本证据，保持原有优先路径。
    if !app_id.is_empty() {
        let dir_name = target
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let app_lower = app_id.to_lowercase();

        // 直接包含关系
        if dir_name.contains(&app_lower) || app_lower.contains(&dir_name) {
            return Ok(());
        }

        // 分词匹配：应用名中的关键词至少有一个出现在目录名中
        // 例如 "Postman x64" → ["postman", "x64"]，目录 "Postman" 匹配 "postman"
        let app_keywords: Vec<&str> = app_lower.split_whitespace().collect();
        if app_keywords.iter().any(|kw| dir_name.contains(kw)) {
            return Ok(());
        }

        // 便携应用常放在 SystemTools、PortableApps 等通用目录中，
        // 此时使用实际 exe、DisplayIcon 或注册表安装路径作为第二类证据。
        if directory_contains_matching_executable(target, &app_lower)
            || display_icon_points_to_target(display_icon, target)
            || registry_path_points_to_target(registry_path, target)
        {
            return Ok(());
        }

        // 都不匹配 → 拒绝
        return Err(crate::localized_format!("安全校验未通过：目录名 '{}' 与应用名 '{}' 无匹配关系，拒绝删除以防误删无关应用。",
                "Folder name '{}' does not match app name '{}'. Deletion stopped to protect unrelated apps.",
            dir_name, app_id
        ));
    }

    Ok(())
}

#[cfg(windows)]
fn directory_contains_matching_executable(target: &Path, normalized_app_name: &str) -> bool {
    if normalized_app_name.is_empty() {
        return false;
    }

    let app_tokens: Vec<&str> = normalized_app_name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| token.chars().count() >= 3)
        .collect();

    WalkDir::new(target)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| {
            let path = entry.path();
            let extension = path.extension()?.to_string_lossy().to_lowercase();
            if extension != "exe" {
                return None;
            }
            Some(path.file_stem()?.to_string_lossy().to_lowercase())
        })
        .any(|file_stem| {
            file_stem == normalized_app_name
                || file_stem.contains(normalized_app_name)
                || normalized_app_name.contains(&file_stem)
                || app_tokens.iter().any(|token| file_stem.contains(token))
        })
}

#[cfg(windows)]
fn display_icon_points_to_target(display_icon: Option<&str>, target: &Path) -> bool {
    let Some(display_icon) = display_icon.filter(|value| !value.trim().is_empty()) else {
        return false;
    };

    let expanded_icon = expand_windows_environment_variables(display_icon);
    derive_install_location_from_icon(&expanded_icon)
        .map(|icon_dir| {
            normalize_windows_path(&icon_dir).trim_end_matches('\\').to_string()
                == normalize_windows_path(&target.to_string_lossy())
                    .trim_end_matches('\\')
        })
        .unwrap_or(false)
}

#[cfg(windows)]
fn registry_path_points_to_target(registry_path: Option<&str>, target: &Path) -> bool {
    let Some(registry_path) = registry_path.filter(|value| !value.trim().is_empty()) else {
        return false;
    };
    let Some((hkey, sub_path)) = parse_registry_path(registry_path) else {
        return false;
    };
    let Ok(key) = RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ) else {
        return false;
    };

    read_install_location_with_fallback(&key)
        .map(|location| {
            normalize_windows_path(&location).trim_end_matches('\\').to_string()
                == normalize_windows_path(&target.to_string_lossy())
                    .trim_end_matches('\\')
        })
        .unwrap_or(false)
}

#[cfg(windows)]
fn resolve_force_delete_targets(
    install_path: &Path,
    selected_paths: Option<&Vec<String>>,
) -> Result<Vec<PathBuf>, String> {
    let Some(selected_paths) = selected_paths else {
        return Ok(vec![install_path.to_path_buf()]);
    };

    if selected_paths.is_empty() {
        return Err(crate::i18n::text("未选择需要删除的安装目录项目", "No installation folder items selected for deletion").to_string());
    }

    let root = normalize_windows_path(&install_path.to_string_lossy())
        .trim_end_matches('\\')
        .to_string();
    let mut targets = Vec::new();

    for raw_path in selected_paths {
        let path = PathBuf::from(sanitize_search_text(raw_path));
        let parent = path
            .parent()
            .ok_or_else(|| crate::localized_format!("删除目标缺少父目录: {}",
                "Deletion target has no parent folder: {}", raw_path))?;
        let normalized_parent = normalize_windows_path(&parent.to_string_lossy())
            .trim_end_matches('\\')
            .to_string();

        // 只接受安装目录的直接子项，阻止前端参数被篡改后越界删除。
        if normalized_parent != root || is_blacklisted_path(&path) {
            return Err(crate::localized_format!("删除目标不在安装目录内: {}",
                "Deletion target is outside the installation folder: {}", raw_path));
        }

        if path.exists()
            && !targets.iter().any(|existing: &PathBuf| {
                normalize_windows_path(&existing.to_string_lossy())
                    .eq_ignore_ascii_case(&normalize_windows_path(&path.to_string_lossy()))
            })
        {
            targets.push(path);
        }
    }

    Ok(targets)
}

#[cfg(windows)]
fn delete_path_with_policy(path: &Path, use_recycle_bin: bool) -> Result<DeleteOutcome, String> {
    if use_recycle_bin {
        // 默认使用回收站，保留用户撤销误删的机会；永久删除由设置显式控制。
        trash::delete(path)
            .map(|_| DeleteOutcome::Deleted)
            .map_err(|e| crate::localized_format!("移入回收站失败: {}。已拒绝直接删除以确保安全。",
                "Could not move item to the Recycle Bin: {}. The item was kept.", e))
    } else {
        force_delete_path(path)
    }
}

/// 统计路径占用空间（删除前调用，用于汇报实际释放量）
#[cfg(windows)]
fn path_size_bytes(path: &Path) -> u64 {
    if path.is_dir() {
        compute_dir_size(path)
    } else {
        path.metadata().map(|m| m.len()).unwrap_or(0)
    }
}

/// 强力卸载入口
/// 1) 解析并执行卸载命令（等待卸载进程退出）
/// 2) 返回成功后由前端手动确认是否触发残留扫描
pub async fn uninstall_application(input: UninstallInput) -> Result<UninstallResult, String> {
    #[cfg(windows)]
    {
        let app_name = input
            .app_id
            .as_deref()
            .unwrap_or(crate::i18n::text("未知应用", "Unknown app"))
            .to_string();
        let uninstall_cmds = resolve_uninstall_commands(&input)?;
        eprintln!("[viap][uninstall] 候选卸载命令数量: {}", uninstall_cmds.len());
        let mut executed_cmd: Option<String> = None;
        let mut command_errors: Vec<String> = Vec::new();

        for uninstall_cmd in uninstall_cmds {
            eprintln!("[viap][uninstall] 尝试执行命令: {}", uninstall_cmd);
            // Appx 卸载命令需要额外的结果校验手段（没有注册表键可查）
            let store_package = if is_appx_remove_command(&uninstall_cmd) {
                crate::app_manager::appx::resolve_package(
                    &app_name,
                    input.install_location.as_deref().map(Path::new),
                )
                .map(|package| package.package_full_name)
            } else {
                None
            };

            match start_uninstall_process(&uninstall_cmd) {
                Ok(_) => {
                    executed_cmd = Some(uninstall_cmd.clone());
                    if !wait_until_uninstalled(&input, store_package.as_deref()) {
                        eprintln!("[viap][uninstall] 命令执行后仍检测到已安装，继续尝试下一条命令");
                        continue;
                    }

                    crate::storage::operation_log::add_operation_log(
                        &app_name,
                        "uninstall",
                        "success",
                        &crate::localized_format!("卸载命令已执行: {}",
                            "Uninstall command executed: {}", uninstall_cmd),
                        None,
                    );

                    // 清理该应用的迁移记录和兜底元数据（避免已卸载的应用仍显示为"已迁移"）
                    if let Some(ref loc) = input.install_location {
                        crate::storage::history::delete_migration_record_by_path(loc);
                    }

                    return Ok(UninstallResult {
                        success: true,
                        application_removed: true,
                        message: crate::i18n::text("卸载流程已完成。请在前端手动确认后再触发残留扫描。", "Uninstaller finished. Confirm in Viap to start scanning for leftovers.").to_string(),
                        command: Some(uninstall_cmd),
                        leftovers: Vec::new(),
                        freed_bytes: 0,
                        scheduled_for_reboot: Vec::new(),
                    });
                }
                Err(err) => {
                    command_errors.push(format!("{} => {}", uninstall_cmd, err));
                }
            }
        }

        if let Some(cmd) = executed_cmd {
            let message = crate::localized_format!("卸载命令已执行，但仍检测到应用存在：可能卸载程序还在后台运行，或未在卸载向导中确认完成：{}",
                    "App is still installed. The uninstaller may still be running or its wizard may need confirmation: {}",
                cmd
            );
            // 失败命令也写入操作日志，便于用户下次反馈时定位具体卸载器行为。
            crate::storage::operation_log::add_operation_log(
                &app_name,
                "uninstall",
                "failure",
                &message,
                None,
            );
            return Err(message);
        }

        if !command_errors.is_empty() {
            let message = crate::localized_format!("卸载命令执行失败：{}",
                "Uninstall command failed: {}", command_errors.join(" | "));
            crate::storage::operation_log::add_operation_log(
                &app_name,
                "uninstall",
                "failure",
                &message,
                None,
            );
            return Err(message);
        }

        let message = crate::i18n::text("未找到可执行的卸载命令", "No executable uninstall command found").to_string();
        crate::storage::operation_log::add_operation_log(
            &app_name,
            "uninstall",
            "failure",
            &message,
            None,
        );
        Err(message)
    }

    #[cfg(not(windows))]
    {
        let _ = input;
        Ok(UninstallResult {
            success: false,
            application_removed: false,
            message: crate::i18n::text("卸载功能仅支持 Windows 系统", "Uninstall is available only on Windows").to_string(),
            command: None,
            leftovers: Vec::new(),
            freed_bytes: 0,
            scheduled_for_reboot: Vec::new(),
        })
    }
}

/// 独立残留扫描命令
/// 供前端在需要时单独触发扫描
pub fn scan_app_residue(
    app_name: String,
    publisher: Option<String>,
    install_location: Option<String>,
) -> Result<Vec<LeftoverItem>, String> {
    #[cfg(windows)]
    {
        let mut leftovers = scan_app_residue_internal(app_name, publisher, install_location)?;
        leftovers.sort_by(|a, b| b.size_mb.partial_cmp(&a.size_mb).unwrap_or(std::cmp::Ordering::Equal));
        Ok(leftovers)
    }

    #[cfg(not(windows))]
    {
        let _ = (app_name, publisher, install_location);
        Ok(Vec::new())
    }
}

/// 执行清理命令
/// items 支持两类输入：
/// - 文件/目录路径: C:\\xxx\\yyy
/// - 注册表路径: HKCU\\Software\\xxx 或 HKLM\\Software\\xxx
pub fn execute_cleanup(
    items: Vec<String>,
    app_name: Option<String>,
    publisher: Option<String>,
    install_location: Option<String>,
    use_recycle_bin: Option<bool>,
) -> Result<CleanupResult, String> {
    #[cfg(windows)]
    {
        let cleanup_keywords = build_keywords(
            app_name.as_deref().unwrap_or_default(),
            publisher.as_deref(),
            None,
        );
        let install_location = install_location
            .map(|value| sanitize_search_text(&value))
            .filter(|value| !value.is_empty());
        let use_recycle_bin = use_recycle_bin
            .unwrap_or_else(|| crate::storage::user_settings::load_current_settings().use_recycle_bin);

        if items.is_empty() {
            return Ok(CleanupResult {
                success: true,
                message: crate::i18n::text("没有需要清理的项目", "No items to clean up").to_string(),
                cleaned_count: 0,
                failed_items: Vec::new(),
                freed_bytes: 0,
                scheduled_for_reboot: Vec::new(),
            });
        }

        let mut cleaned_count = 0usize;
        let mut failed_items: Vec<String> = Vec::new();
        let mut freed_bytes: u64 = 0;
        let mut scheduled_for_reboot: Vec<String> = Vec::new();

        for item in items {
            // 1) 服务/驱动/计划任务清理标识（viap-trace://kind/name）
            if let Some((kind, name)) = crate::app_manager::traces::parse_trace_path(&item) {
                match crate::app_manager::traces::delete_system_trace(
                    &kind,
                    &name,
                    install_location.as_deref().unwrap_or(""),
                ) {
                    Ok(()) => cleaned_count += 1,
                    Err(err) => {
                        log_warn!("uninstall", "清理系统痕迹失败 {}: {}", item, err);
                        failed_items.push(item);
                    }
                }
                continue;
            }

            // 2) 注册表值残留（Run/RunOnce 启动项）：key_path::value_name
            if let Some((key_path, value_name)) =
                crate::app_manager::residue_extra::parse_registry_value_path(&item)
            {
                let Some((hkey, sub_path)) = parse_registry_path(&key_path) else {
                    failed_items.push(item);
                    continue;
                };
                if !crate::app_manager::residue_extra::is_startup_value_root(hkey, sub_path) {
                    failed_items.push(item);
                    continue;
                }
                if delete_registry_value_robust(hkey, sub_path, &value_name) {
                    cleaned_count += 1;
                } else {
                    failed_items.push(item);
                }
                continue;
            }

            // 3) 注册表键残留
            if let Some((hkey, sub_path)) = parse_registry_path(&item) {
                if !is_safe_registry_cleanup_target(
                    hkey,
                    sub_path,
                    &cleanup_keywords,
                    install_location.as_deref(),
                ) {
                    failed_items.push(item);
                    continue;
                }

                if delete_registry_key_robust(hkey, sub_path) {
                    cleaned_count += 1;
                } else {
                    failed_items.push(item);
                }
                continue;
            }

            // 4) 文件/目录残留：尊重“删除文件移入回收站”设置
            let path = PathBuf::from(item.trim());
            if !path.exists() {
                continue;
            }

            if is_blacklisted_path(&path) {
                failed_items.push(path.to_string_lossy().to_string());
                continue;
            }

            // 先量体积再删除，删除后无法再统计
            let size = path_size_bytes(&path);
            match delete_path_with_policy(&path, use_recycle_bin) {
                Ok(DeleteOutcome::Deleted) => {
                    cleaned_count += 1;
                    freed_bytes += size;
                }
                Ok(DeleteOutcome::ScheduledOnReboot) => {
                    cleaned_count += 1;
                    scheduled_for_reboot.push(path.to_string_lossy().to_string());
                }
                Err(err) => {
                    log_warn!("uninstall", "残留清理失败 {}: {}", path.display(), err);
                    failed_items.push(path.to_string_lossy().to_string());
                }
            }
        }

        let success = failed_items.is_empty();
        let freed_label = if freed_bytes > 0 {
            crate::localized_format!("，释放 {}",
                ", {} freed", crate::migration::format_bytes(freed_bytes))
        } else {
            String::new()
        };
        let reboot_label = if scheduled_for_reboot.is_empty() {
            String::new()
        } else {
            crate::localized_format!("；{} 项被占用，将在重启后自动删除",
                ". {} locked items will be deleted after restart", scheduled_for_reboot.len())
        };
        let message = if success {
            crate::localized_format!("清理完成，共删除 {} 项{}{}",
                "Cleanup complete. Removed {} items{}{}", cleaned_count, freed_label, reboot_label)
        } else if cleaned_count == 0 {
            crate::localized_format!("所有 {} 项清理均失败（可能需管理员权限），请以管理员身份运行后重试",
                    "All {} items failed to clean up. Try running as administrator.",
                failed_items.len()
            )
        } else {
            crate::localized_format!("清理部分完成：成功 {} 项，失败 {} 项（失败项可能需管理员权限）",
                    "Cleanup partially completed. Removed {} items. {} failed and may require administrator privileges.",
                cleaned_count,
                failed_items.len()
            )
        };

        crate::storage::operation_log::add_operation_log(
            app_name.as_deref().unwrap_or(crate::i18n::text("未知应用", "Unknown app")),
            "cleanup",
            if success { "success" } else { "partial_failure" },
            &message,
            None,
        );

        crate::storage::reboot_cleanup::record_pending_many(
            &scheduled_for_reboot,
            app_name.as_deref().unwrap_or(crate::i18n::text("未知应用", "Unknown app")),
        );

        Ok(CleanupResult {
            success,
            message,
            cleaned_count,
            failed_items,
            freed_bytes,
            scheduled_for_reboot,
        })
    }

    #[cfg(not(windows))]
    {
        let _ = (items, app_name, publisher, install_location, use_recycle_bin);
        Ok(CleanupResult {
            success: false,
            message: crate::i18n::text("清理功能仅支持 Windows 系统", "Cleanup is available only on Windows").to_string(),
            cleaned_count: 0,
            failed_items: Vec::new(),
            freed_bytes: 0,
            scheduled_for_reboot: Vec::new(),
        })
    }
}

// ============================================================================
// 卸载命令解析与执行
// ============================================================================

#[cfg(windows)]
/// 判断是否为 MS Store / UWP 的移除命令
#[cfg(windows)]
fn is_appx_remove_command(command: &str) -> bool {
    command.contains("Remove-AppxPackage")
}

fn resolve_uninstall_commands(input: &UninstallInput) -> Result<Vec<String>, String> {
    let mut tried_registry_path = false;

    // 1. 按 registry_path 读取卸载命令
    if let Some(registry_path) = input.registry_path.as_ref().filter(|p| !p.trim().is_empty()) {
        tried_registry_path = true;
        let cmds = read_uninstall_commands_from_registry_path(registry_path);
        if !cmds.is_empty() {
            return Ok(cmds);
        }
        // registry_path 无有效命令时回退到 app_id 搜索，而非立即报错
        eprintln!(
            "[viap][uninstall] registry_path 无卸载命令，回退按 DisplayName 搜索: {}",
            registry_path
        );
    }

    // 2. 按 app_id（DisplayName 精确匹配）搜索注册表
    if let Some(app_id) = input.app_id.as_ref() {
        let cmds = find_uninstall_commands_by_display_name(app_id);
        if !cmds.is_empty() {
            return Ok(cmds);
        }
        // DisplayName 精确匹配失败时，回退按 InstallLocation 搜索
        // 文件系统扫描到的应用，display_name 取自目录名，可能与注册表 DisplayName 不完全一致
        if let Some(location) = input.install_location.as_ref().filter(|l| !l.trim().is_empty()) {
            let cmds = find_uninstall_commands_by_install_location(location);
            if !cmds.is_empty() {
                return Ok(cmds);
            }
            // 最后兜底：在安装目录中扫描卸载器可执行文件
            // 适用于注册表中完全没有有效卸载信息的便携/绿色应用
            if let Some(exe_path) = scan_uninstaller_in_directory(location) {
                return Ok(vec![exe_path]);
            }
        }
        // 3. 最后一档：MS Store / UWP 应用没有 Uninstall 键，改走系统组件移除
        if let Some(command) = resolve_store_uninstall_command(input) {
            return Ok(vec![command]);
        }
        let msg = crate::localized_format!("未找到应用 '{}' 的卸载命令",
            "No uninstall command found for '{}'", app_id);
        return Err(msg);
    }

    if let Some(command) = resolve_store_uninstall_command(input) {
        return Ok(vec![command]);
    }

    if tried_registry_path {
        Err(crate::i18n::text("未在注册表中找到可用的卸载命令，且未提供应用名称用于搜索。", "No usable uninstall command in the registry and no app name supplied for the search.").to_string())
    } else {
        Err(crate::i18n::text("参数无效：请提供 app_id 或 registry_path", "Invalid parameters. Provide app_id or registry_path.").to_string())
    }
}

/// 常规注册表途径找不到卸载命令时，尝试按 MS Store / UWP 包处理
///
/// 只在能唯一确定包的情况下才给出命令：多个同名包时宁可让用户自己判断，
/// 也不要猜错包名去卸载别的应用。
#[cfg(windows)]
fn resolve_store_uninstall_command(input: &UninstallInput) -> Option<String> {
    let app_name = input.app_id.as_deref().unwrap_or("").trim();
    if app_name.is_empty() {
        return None;
    }
    let location = input
        .install_location
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(Path::new);

    let package = crate::app_manager::appx::resolve_package(app_name, location)?;
    crate::app_manager::appx::build_remove_command(&package.package_full_name)
}

#[cfg(not(windows))]
fn resolve_store_uninstall_command(_input: &UninstallInput) -> Option<String> {
    None
}

#[cfg(windows)]
fn start_uninstall_process(uninstall_cmd: &str) -> Result<(), String> {
    // 注册表卸载命令经常使用 %ProgramFiles%、%SystemRoot% 等变量，先展开再解析路径。
    let expanded_command = expand_windows_environment_variables(uninstall_cmd);
    let cmd = expanded_command.trim();
    if cmd.is_empty() {
        return Err(crate::i18n::text("卸载命令为空", "Empty uninstall command").to_string());
    }

    // 解析命令为程序路径 + 参数
    let (program, args) = parse_program_and_args(cmd)
        .ok_or_else(|| crate::localized_format!("无法解析卸载命令: {}",
            "Could not parse uninstall command: {}", cmd))?;

    if is_definitely_invalid_program(&program) {
        return Err(crate::localized_format!("卸载命令无效，程序路径非法: {}",
            "Invalid program path in uninstall command: {}", program));
    }

    // 对本地路径检查可执行文件是否存在（msiexec 等系统命令除外）
    let is_path_like = program.contains('\\') || program.contains(':');
    if is_path_like
        && !program.eq_ignore_ascii_case("msiexec")
        && !program.eq_ignore_ascii_case("msiexec.exe")
    {
        if !Path::new(&program).exists() {
            return Err(crate::localized_format!("卸载程序不存在: {}",
                "Uninstaller does not exist: {}", program));
        }
    }

    let working_dir = derive_working_dir(&program);
    eprintln!(
        "[viap][uninstall] 直接启动: {} {} | cwd: {}",
        program,
        args.join(" "),
        working_dir
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "<default>".to_string())
    );

    // 方案 A：直接执行卸载程序（等待进程退出）
    match spawn_and_wait(&program, &args, working_dir.as_deref()) {
        Ok(_) => return Ok(()),
        Err(err) => {
            // 方案 B：权限不足时提权重试（唯一合理的回退路径）
            if is_elevation_required_error(&err) {
                eprintln!(
                    "[viap][uninstall] 检测到权限提升需求，尝试提权执行: {} {}",
                    program,
                    args.join(" ")
                );
                return spawn_elevated_and_wait(&program, &args, working_dir.as_deref());
            }
            return Err(err);
        }
    }
}

#[cfg(windows)]
fn is_elevation_required_error(message: &str) -> bool {
    let normalized = message.to_lowercase();
    normalized.contains("os error 740")
        || normalized.contains("elevation")
        || normalized.contains("需要提升")
}

#[cfg(windows)]
pub(crate) fn spawn_elevated_and_wait(program: &str, args: &[String], working_dir: Option<&Path>) -> Result<(), String> {
    let escaped_program = escape_ps_single_quoted(program);
    let escaped_working_dir = working_dir
        .map(|dir| escape_ps_single_quoted(&dir.to_string_lossy()))
        .unwrap_or_default();

    let arg_clause = if args.is_empty() {
        String::new()
    } else {
        let quoted_args = args
            .iter()
            .map(|arg| format!("'{}'", escape_ps_single_quoted(arg)))
            .collect::<Vec<_>>()
            .join(", ");
        format!(" -ArgumentList @({})", quoted_args)
    };

    let script = if escaped_working_dir.is_empty() {
        format!(
            "$ErrorActionPreference='Stop'; \
             $p=Start-Process -FilePath '{}'{} -Verb RunAs -Wait -PassThru; \
             exit $p.ExitCode",
            escaped_program, arg_clause
        )
    } else {
        format!(
            "$ErrorActionPreference='Stop'; \
             $p=Start-Process -FilePath '{}'{} -WorkingDirectory '{}' -Verb RunAs -Wait -PassThru; \
             exit $p.ExitCode",
            escaped_program, arg_clause, escaped_working_dir
        )
    };

    let mut command = Command::new("powershell");
    command
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-Command")
        .arg(script);

    let mut child = command
        .spawn()
        .map_err(|e| crate::localized_format!("启动提权卸载失败: {}",
            "Could not start elevated uninstaller: {}", e))?;

    let status = child
        .wait()
        .map_err(|e| crate::localized_format!("等待提权卸载结束失败: {}",
            "Could not wait for elevated uninstaller: {}", e))?;

    if !status.success() {
        let code = status.code().unwrap_or(-1);
        if is_successful_uninstall_exit_code(code) {
            eprintln!("[viap][uninstall] 提权卸载返回可接受退出码: {}", code);
        } else {
            return Err(crate::localized_format!("提权执行卸载失败，退出码: {}",
                "Elevated uninstall failed with exit code {}", code));
        }
    }

    Ok(())
}

#[cfg(windows)]
fn escape_ps_single_quoted(value: &str) -> String {
    value.replace("'", "''")
}

#[cfg(windows)]
fn is_successful_uninstall_exit_code(exit_code: i32) -> bool {
    // MSI 的“已卸载/需要重启”也属于成功结果，不能按普通非零进程失败处理。
    matches!(exit_code, 0 | 1605 | 1614 | 1641 | 3010)
}

#[cfg(windows)]
fn spawn_and_wait(program: &str, args: &[String], working_dir: Option<&Path>) -> Result<(), String> {
    let mut command = Command::new(program);
    command.args(args);
    if let Some(dir) = working_dir {
        command.current_dir(dir);
    }

    let mut child = command
        .spawn()
        .map_err(|e| crate::localized_format!("启动卸载程序失败: {}",
            "Could not start uninstaller: {}", e))?;

    // 关键变更：等待子进程结束，确保后续残留扫描在卸载完成后执行
    let status = child
        .wait()
        .map_err(|e| crate::localized_format!("等待卸载程序结束失败: {}",
            "Could not wait for uninstaller: {}", e))?;

    if !status.success() {
        let exit_code = status.code().unwrap_or(-1);
        eprintln!(
            "[viap][uninstall] 进程退出: program={} code={} args={}",
            program,
            exit_code,
            args.join(" ")
        );

        // 退出码 3010 = 需要重启完成卸载，视为成功但记录日志
        if is_successful_uninstall_exit_code(exit_code) {
            eprintln!("[viap][uninstall] 卸载返回可接受退出码: {}", exit_code);
            return Ok(());
        }
        return Err(crate::localized_format!("卸载程序执行失败，退出码: {}",
            "Uninstaller failed with exit code {}", exit_code));
    }

    Ok(())
}

#[cfg(windows)]
fn derive_working_dir(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.exists() {
        return path.parent().map(|p| p.to_path_buf());
    }
    None
}

#[cfg(windows)]
pub(crate) fn expand_windows_environment_variables(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut remaining = input;

    while let Some(start) = remaining.find('%') {
        output.push_str(&remaining[..start]);
        let after_start = &remaining[start + 1..];
        let Some(end) = after_start.find('%') else {
            output.push('%');
            output.push_str(after_start);
            remaining = "";
            break;
        };

        let variable_name = &after_start[..end];
        if variable_name.is_empty() {
            output.push_str("%%");
        } else if let Ok(value) = std::env::var(variable_name) {
            output.push_str(&value);
        } else {
            // 未知变量保留原文，避免破坏卸载器自己的占位符语义。
            output.push('%');
            output.push_str(variable_name);
            output.push('%');
        }
        remaining = &after_start[end + 1..];
    }

    if !remaining.is_empty() {
        output.push_str(remaining);
    }
    output
}

#[cfg(windows)]
fn parse_program_and_args(command: &str) -> Option<(String, Vec<String>)> {
    let cmd = command.trim();
    if cmd.is_empty() {
        return None;
    }

    // 引号包裹的路径直接提取引号内容作为程序路径
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        let program = rest[..end].trim().to_string();
        let args_raw = rest[end + 1..].trim();
        return Some((program, split_command_args(args_raw)));
    }

    // 无引号命令：不能简单按第一个空格拆分，因为路径可能含空格
    // 例如 C:\Program Files (x86)\App\uninst.exe /S
    // 从最长可能前缀开始递减试探，找到第一个实际存在的文件/目录作为程序路径
    // 若都不存在则回退到原始简单拆分（兼容 msiexec /X{GUID} 等 PATH 命令）
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    for i in (1..=tokens.len()).rev() {
        let candidate = tokens[..i].join(" ");
        if Path::new(&candidate).exists() {
            let args = if i < tokens.len() {
                tokens[i..].iter().map(|s| s.to_string()).collect()
            } else {
                Vec::new()
            };
            return Some((candidate, args));
        }
    }

    // 回退：没有任何拼接路径存在时，取第一个 token 作为程序名
    let program = tokens[0].to_string();
    let args = if tokens.len() > 1 {
        tokens[1..].iter().map(|s| s.to_string()).collect()
    } else {
        Vec::new()
    };
    Some((program, args))
}

#[cfg(windows)]
fn split_command_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in input.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ' ' | '\t' if !in_quotes => {
                if !current.is_empty() {
                    args.push(current.clone());
                    current.clear();
                }
            }
            _ => current.push(ch),
        }
    }

    if !current.is_empty() {
        args.push(current);
    }

    args
}

#[cfg(windows)]
fn is_definitely_invalid_program(program: &str) -> bool {
    let p = program.trim().trim_matches('"').trim();
    p.is_empty() || p == "\\" || p == "\\\\" || p == "/"
}

// ============================================================================
// 残留扫描逻辑（与卸载逻辑解耦）
// ============================================================================

#[cfg(windows)]
fn scan_app_residue_internal(
    app_name: String,
    publisher: Option<String>,
    install_location: Option<String>,
) -> Result<Vec<LeftoverItem>, String> {
    let Some(context) = build_strict_scan_context(&app_name, publisher.as_deref(), install_location.as_deref()) else {
        return Ok(Vec::new());
    };

    let mut roots = build_scan_roots(&app_name, install_location);
    roots.sort();
    roots.dedup();

    let mut items = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    scan_filesystem_residue(&roots, &context, &mut items, &mut seen);
    scan_registry_residue(&context, &mut items, &mut seen);

    // 补充扫描：启动项值、App Paths、COM CLSID
    crate::app_manager::residue_extra::scan_extra_registry_residue(
        &crate::app_manager::residue_extra::ExtraScanContext {
            install_location: context.install_location.clone(),
        },
        &mut items,
        &mut seen,
    );

    // 服务/驱动/计划任务：仅纳入“内容确实指向安装目录”的强证据项，其余仍只在提示里展示
    for trace in crate::app_manager::traces::list_cleanable_traces(&app_name, context.install_location.as_deref()) {
        let item_type = match trace.kind.as_str() {
            "service" => "Service",
            "driver" => "Driver",
            "task" => "Task",
            _ => continue,
        };
        let path = crate::app_manager::traces::encode_trace_path(&trace.kind, &trace.name);
        if !seen.insert(path.to_lowercase()) {
            continue;
        }
        items.push(LeftoverItem {
            path,
            item_type: item_type.to_string(),
            size_mb: 0.0,
            selected: true,
        });
    }

    // MS Store / UWP 应用的包数据目录（%LOCALAPPDATA%\Packages\<包家族名>）
    // 包全名带版本/架构，按它匹配不到该目录，这里按包名 + PublisherId 推导
    if let Some(location) = context.install_location.as_deref() {
        if location.to_lowercase().contains(r"\windowsapps\") {
            if let Some(package) = crate::app_manager::appx::resolve_package(&app_name, Some(Path::new(location))) {
                if let (Some(family), Ok(local_appdata)) =
                    (crate::app_manager::appx::package_family_name(&package), std::env::var("LOCALAPPDATA"))
                {
                    let data_dir = Path::new(&local_appdata).join("Packages").join(family);
                    if data_dir.is_dir() {
                        let canonical = normalize_path(&data_dir);
                        if seen.insert(canonical) {
                            items.push(LeftoverItem {
                                path: data_dir.to_string_lossy().to_string(),
                                item_type: "Folder".to_string(),
                                size_mb: bytes_to_mb(compute_dir_size(&data_dir)),
                                selected: true,
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(items)
}

#[cfg(windows)]
fn build_keywords(app_name: &str, publisher: Option<&str>, install_location: Option<&str>) -> Vec<String> {
    let mut values = vec![sanitize_search_text(app_name)];
    if let Some(pub_name) = publisher {
        values.push(sanitize_search_text(pub_name));
    }

    if let Some(location) = install_location {
        values.push(sanitize_search_text(location));
    }

    let mut keywords = Vec::new();
    for raw in values {
        if raw.is_empty() {
            continue;
        }
        for part in raw.split(|c: char| !c.is_alphanumeric()) {
            let token = part.trim().to_lowercase();
            if is_meaningful_keyword(&token) && !keywords.contains(&token) {
                keywords.push(token);
            }
        }
    }
    keywords
}

#[cfg(windows)]
fn is_meaningful_keyword(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }

    let generic_ascii_words = [
        "app", "apps", "group", "company", "co", "ltd", "inc", "corp", "corporation", "limited", "tech",
        "technology", "software", "network", "internet", "china", "beijing", "shanghai", "windows", "microsoft",
    ];
    let generic_cn_words = ["公司", "集团", "技术", "网络", "软件", "中国", "有限", "科技"];

    if generic_ascii_words.iter().any(|w| *w == token) {
        return false;
    }

    if generic_cn_words.iter().any(|w| *w == token) {
        return false;
    }

    if token.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return token.len() >= 3;
    }

    token.chars().count() >= 2
}

#[cfg(windows)]
fn build_scan_roots(app_name: &str, install_location: Option<String>) -> Vec<(String, usize)> {
    // 每个根目录单独给出遍历深度：用户数据目录层级较深，Program Files 只需要看直接子目录，
    // 否则光是扫描这两棵大树就会明显拖慢残留扫描。
    let mut roots: Vec<(String, usize)> = vec![
        (std::env::var("APPDATA").unwrap_or_default(), 5),
        (std::env::var("LOCALAPPDATA").unwrap_or_default(), 5),
        (
            std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string()),
            5,
        ),
    ];

    // 开始菜单快捷方式：卸载后残留的快捷方式在这里（Geek 之类工具也会清）
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push((
            format!(r"{}\Microsoft\Windows\Start Menu\Programs", appdata),
            4,
        ));
    }
    // 桌面与公共桌面快捷方式（用户卸载后常见 `应用名.lnk` 残留）
    if let Ok(profile) = std::env::var("USERPROFILE") {
        roots.push((format!(r"{}\Desktop", profile), 2));
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        roots.push((format!(r"{}\Desktop", public), 2));
        roots.push((
            format!(
                r"{}\Microsoft\Windows\Start Menu\Programs",
                std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string())
            ),
            4,
        ));
    }
    // LocalLow：部分应用（尤其游戏/浏览器插件）把数据放这里
    if let Ok(profile) = std::env::var("USERPROFILE") {
        roots.push((format!(r"{}\AppData\LocalLow", profile), 4));
    }
    // Program Files 根：注册表没写 InstallLocation 时，卸载残留目录只在这里能看到
    let program_files = [
        std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string()),
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".to_string()),
    ];
    for path in program_files {
        roots.push((path, 1));
    }

    if let Some(path) = install_location {
        if !path.trim().is_empty() {
            roots.push((path, 5));
        }
    }

    for path in find_install_locations_by_app_name(app_name) {
        roots.push((path, 5));
    }

    roots.retain(|(path, _)| !path.trim().is_empty());
    roots
}

#[cfg(windows)]
fn scan_filesystem_residue(
    roots: &[(String, usize)],
    context: &StrictScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    for (root, max_depth) in roots {
        let root_path = Path::new(root);
        if !root_path.exists() || !root_path.is_dir() || !is_scan_root_allowed(root_path) {
            continue;
        }

        // 命中应用目录后直接收敛为一个可清理条目，避免继续遍历子项并重复计算体积。
        let mut entries = WalkDir::new(root_path)
            .max_depth(*max_depth)
            .into_iter();
        while let Some(result) = entries.next() {
            let Ok(entry) = result else { continue };
            if entry.depth() == 0 {
                continue;
            }

            let path = entry.path();
            if is_scan_blocked_path(path) {
                // 黑名单目录下不可能产生合法残留，直接剪枝可显著减少 ProgramData 扫描量。
                if entry.file_type().is_dir() {
                    entries.skip_current_dir();
                }
                continue;
            }

            if !matches_strict_leftover_path(path, context) {
                continue;
            }

            let canonical = normalize_path(path);
            if seen.contains(&canonical) {
                continue;
            }

            seen.insert(canonical);

            let item_type = if path.is_dir() { "Folder" } else { "File" };
            let size_mb = if path.is_dir() {
                bytes_to_mb(compute_dir_size(path))
            } else {
                bytes_to_mb(path.metadata().map(|m| m.len()).unwrap_or(0))
            };

            output.push(LeftoverItem {
                path: path.to_string_lossy().to_string(),
                item_type: item_type.to_string(),
                size_mb,
                selected: true,
            });

            if entry.file_type().is_dir() {
                // 父目录已覆盖全部子项，继续向下扫描只会产生重复结果和重复 IO。
                entries.skip_current_dir();
            }
        }
    }
}

#[cfg(windows)]
fn scan_registry_residue(
    context: &StrictScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    let registry_roots: [(HKEY, &str, &str); 4] = [
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];

    for (hkey, hive_name, root_path) in registry_roots {
        let uninstall_root = match RegKey::predef(hkey).open_subkey_with_flags(root_path, KEY_READ) {
            Ok(v) => v,
            Err(_) => continue,
        };

        for subkey_name in uninstall_root.enum_keys().filter_map(|x| x.ok()) {
            let full_sub_path = format!(r"{}\{}", root_path, subkey_name);
            let subkey = match RegKey::predef(hkey).open_subkey_with_flags(&full_sub_path, KEY_READ) {
                Ok(v) => v,
                Err(_) => continue,
            };

            if !matches_registry_key_strict(&subkey, context) {
                continue;
            }

            let registry_path = format!(r"{}\{}", hive_name, full_sub_path);
            let canonical = registry_path.to_lowercase();
            if seen.contains(&canonical) {
                continue;
            }

            seen.insert(canonical);
            output.push(LeftoverItem {
                path: registry_path,
                item_type: "Registry".to_string(),
                size_mb: 0.0,
                selected: true,
            });
        }
    }

    // 扩展扫描：发布商路径（Software\<Publisher>）
    scan_publisher_registry_residue(context, output, seen);

    // 扩展扫描：文件关联（Software\Classes\Applications\<app_name>）
    scan_classes_registry_residue(context, output, seen);
}

/// 扫描发布商注册表路径残留
/// Geek 等专业卸载器会扫描这些路径，大量应用残留存在于 Software\<Publisher> 下
#[cfg(windows)]
fn scan_publisher_registry_residue(
    context: &StrictScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    let publisher = match context.publisher_name.as_ref() {
        Some(p) => p.clone(),
        None => return,
    };
    if publisher.is_empty() {
        return;
    }

    let publisher_roots: [(HKEY, &str, &str); 4] = [
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE"),
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\WOW6432Node"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\WOW6432Node"),
    ];

    for (hkey, hive_name, root_path) in publisher_roots {
        let _root = match RegKey::predef(hkey).open_subkey_with_flags(root_path, KEY_READ) {
            Ok(v) => v,
            Err(_) => continue,
        };

        // 尝试打开 Software\<Publisher>
        let publisher_path = format!(r"{}\{}", root_path, publisher);
        let publisher_key = match RegKey::predef(hkey).open_subkey_with_flags(&publisher_path, KEY_READ) {
            Ok(v) => v,
            Err(_) => continue,
        };

        // 扫描发布商下的子键（如 <AppName>、<Version>）
        for subkey_name in publisher_key.enum_keys().filter_map(|x| x.ok()) {
            let full_path = format!(r"{}\{}", publisher_path, subkey_name);
            let registry_path = format!(r"{}\{}", hive_name, full_path);
            let canonical = registry_path.to_lowercase();
            if seen.contains(&canonical) {
                continue;
            }

            // 匹配检查：子键名是否与应用名或安装路径相关
            let subkey_lower = subkey_name.to_lowercase();
            let matches_app = subkey_lower.contains(&context.app_folder_name)
                || context.app_folder_name.contains(&subkey_lower);
            let matches_install = context
                .install_location
                .as_ref()
                .map(|loc| {
                    loc.split('\\')
                        .last()
                        .map(|last| subkey_lower.contains(last) || last.to_lowercase().contains(&subkey_lower))
                        .unwrap_or(false)
                })
                .unwrap_or(false);

            if !matches_app && !matches_install {
                continue;
            }

            // 验证子键可打开（成功则继续，失败则跳过）
            if RegKey::predef(hkey).open_subkey_with_flags(&full_path, KEY_READ).is_err() {
                continue;
            }

            // 安全校验
            if !is_safe_registry_cleanup_target(
                hkey,
                &full_path,
                &[publisher.clone()],
                context.install_location.as_deref(),
            ) {
                continue;
            }

            seen.insert(canonical);
            output.push(LeftoverItem {
                path: registry_path,
                item_type: "Registry".to_string(),
                size_mb: 0.0,
                selected: true,
            });
        }
    }
}

/// 扫描 Classes 文件关联残留
/// Windows 应用常在 Software\Classes\Applications\<appname.exe> 注册文件关联
#[cfg(windows)]
fn scan_classes_registry_residue(
    context: &StrictScanContext,
    output: &mut Vec<LeftoverItem>,
    seen: &mut HashSet<String>,
) {
    let classes_roots: [(HKEY, &str, &str); 2] = [
        (HKEY_LOCAL_MACHINE, "HKLM", r"SOFTWARE\Classes\Applications"),
        (HKEY_CURRENT_USER, "HKCU", r"SOFTWARE\Classes\Applications"),
    ];

    for (hkey, hive_name, root_path) in classes_roots {
        let root = match RegKey::predef(hkey).open_subkey_with_flags(root_path, KEY_READ) {
            Ok(v) => v,
            Err(_) => continue,
        };

        for subkey_name in root.enum_keys().filter_map(|x| x.ok()) {
            let subkey_lower = subkey_name.to_lowercase();

            // 匹配：子键包含应用目录名（如 appname.exe）
            if !subkey_lower.contains(&context.app_folder_name) {
                continue;
            }

            let full_path = format!(r"{}\{}", root_path, subkey_name);
            let registry_path = format!(r"{}\{}", hive_name, full_path);
            let canonical = registry_path.to_lowercase();
            if seen.contains(&canonical) {
                continue;
            }

            seen.insert(canonical);
            output.push(LeftoverItem {
                path: registry_path,
                item_type: "Registry".to_string(),
                size_mb: 0.0,
                selected: true,
            });
        }
    }
}

#[cfg(windows)]
fn matches_registry_key_strict(key: &RegKey, context: &StrictScanContext) -> bool {
    let display_name: String = key.get_value("DisplayName").unwrap_or_default();
    let display_name = normalize_match_text(&display_name);
    if !display_name.is_empty() && display_name == context.app_name_exact {
        return true;
    }

    let uninstall_candidates = [
        key.get_value::<String, _>("UninstallString").unwrap_or_default(),
        key.get_value::<String, _>("QuietUninstallString").unwrap_or_default(),
    ];

    uninstall_candidates
        .into_iter()
        .map(|v| normalize_windows_path(&v))
        .filter(|v| !v.is_empty())
        .any(|value| {
            context
                .uninstall_path_hints
                .iter()
                .any(|hint| !hint.is_empty() && value.contains(hint))
        })
}

#[cfg(windows)]
fn matches_strict_leftover_path(path: &Path, context: &StrictScanContext) -> bool {
    let normalized_path = normalize_path(path);
    if is_blacklisted_path(path) {
        return false;
    }

    // `.lnk` 文件名主干匹配（应用名/安装目录名），覆盖桌面、开始菜单、启动文件夹的快捷方式
    if crate::app_manager::residue_extra::shortcut_name_matches(
        path,
        &context.app_name_exact,
        &context.app_folder_name,
    ) {
        return true;
    }

    if let Some(install_location) = context.install_location.as_ref() {
        if normalized_path == *install_location {
            return true;
        }
    }

    let components: Vec<String> = path
        .components()
        .map(|c| normalize_match_text(&c.as_os_str().to_string_lossy()))
        .filter(|v| !v.is_empty())
        .collect();

    if components.is_empty() {
        return false;
    }

    let app_indexes: Vec<usize> = components
        .iter()
        .enumerate()
        .filter_map(|(idx, value)| {
            if *value == context.app_folder_name
                || crate::app_manager::residue_extra::updater_folder_name_matches(
                    value,
                    &context.app_name_exact,
                    &context.app_folder_name,
                )
            {
                Some(idx)
            } else {
                None
            }
        })
        .collect();

    if app_indexes.is_empty() {
        return false;
    }

    if let Some(publisher) = context.publisher_name.as_ref() {
        if normalized_path.contains(publisher) {
            let publisher_index = components
                .iter()
                .position(|value| value.contains(publisher) || publisher.contains(value));

            // Rule B: 命中发布商目录时，必须在更深层出现精确应用目录名
            match publisher_index {
                Some(pub_idx) if app_indexes.iter().any(|app_idx| *app_idx > pub_idx) => return true,
                Some(_) => return false,
                None => return false,
            }
        }
    }

    // Rule A: 任意层出现精确应用目录名，才视为残留
    true
}

#[cfg(windows)]
fn collect_uninstall_path_hints(app_name_exact: &str, install_location: Option<&str>) -> Vec<String> {
    let mut hints: Vec<String> = Vec::new();

    if let Some(location) = install_location {
        let normalized = normalize_windows_path(location);
        if !normalized.is_empty() {
            hints.push(normalized);
        }
    }

    let registry_roots: [(HKEY, &str); 4] = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];

    for (hkey, path) in registry_roots {
        let uninstall_key = match RegKey::predef(hkey).open_subkey_with_flags(path, KEY_READ) {
            Ok(v) => v,
            Err(_) => continue,
        };

        for subkey_name in uninstall_key.enum_keys().filter_map(|x| x.ok()) {
            let subkey = match uninstall_key.open_subkey_with_flags(&subkey_name, KEY_READ) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let display_name: String = subkey.get_value("DisplayName").unwrap_or_default();
            if normalize_match_text(&display_name) != app_name_exact {
                continue;
            }

            for command in [
                subkey.get_value::<String, _>("UninstallString").unwrap_or_default(),
                subkey.get_value::<String, _>("QuietUninstallString").unwrap_or_default(),
            ] {
                if let Some(path_hint) = extract_uninstall_path_hint(&command) {
                    hints.push(path_hint);
                }
            }
        }
    }

    hints.sort();
    hints.dedup();
    hints
}

#[cfg(windows)]
fn extract_uninstall_path_hint(command: &str) -> Option<String> {
    let expanded_command = expand_windows_environment_variables(command);
    let (program, _) = parse_program_and_args(&expanded_command)?;
    let normalized = normalize_windows_path(&program);
    if normalized.is_empty() {
        return None;
    }

    // MSI GUID 这类非路径命令不作为路径证据
    if normalized.contains("msiexec") && !normalized.contains('\\') {
        return None;
    }

    Some(normalized)
}

#[cfg(windows)]
fn find_install_locations_by_app_name(app_name: &str) -> Vec<String> {
    let query = normalize_match_text(app_name);
    if query.is_empty() {
        return Vec::new();
    }

    let mut paths = Vec::new();
    let registry_roots: [(HKEY, &str); 4] = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];

    for (hkey, path) in registry_roots {
        let uninstall_key = match RegKey::predef(hkey).open_subkey(path) {
            Ok(k) => k,
            Err(_) => continue,
        };

        for subkey_name in uninstall_key.enum_keys().filter_map(|x| x.ok()) {
            let subkey = match uninstall_key.open_subkey(&subkey_name) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let display_name: String = subkey.get_value("DisplayName").unwrap_or_default();
            if normalize_match_text(&display_name) != query {
                continue;
            }

            // InstallLocation 为空时，使用 DisplayIcon/UninstallString 推导目录，扩大残留扫描覆盖面。
            if let Some(location) = read_install_location_with_fallback(&subkey) {
                paths.push(location);
            }
        }
    }

    paths
}

#[cfg(windows)]
fn compute_dir_size(path: &Path) -> u64 {
    WalkDir::new(path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|entry| entry.metadata().ok())
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .sum()
}

#[cfg(windows)]
fn bytes_to_mb(bytes: u64) -> f64 {
    ((bytes as f64) / 1024.0 / 1024.0 * 100.0).round() / 100.0
}

#[cfg(windows)]
fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 路径是否位于 Windows 目录内（Windows 可能不在 C 盘，因此按环境变量判断）
#[cfg(windows)]
fn is_inside_windows_directory(path: &Path) -> bool {
    let Ok(system_root) = std::env::var("SystemRoot") else {
        return false;
    };
    let normalized_path = normalize_path(path);
    let normalized_root = normalize_path(Path::new(&system_root))
        .trim_end_matches('\\')
        .to_string();
    if normalized_root.is_empty() {
        return false;
    }
    normalized_path == normalized_root
        || normalized_path.starts_with(&format!("{}\\", normalized_root))
}

/// 路径是否本身就是受保护的根目录（删掉它们会直接破坏系统或用户环境）
#[cfg(windows)]
fn is_protected_root(path: &Path) -> bool {
    // 盘符根目录没有父目录
    if path.parent().is_none() {
        return true;
    }

    let normalized = normalize_path(path).trim_end_matches('\\').to_string();
    let mut protected_roots: Vec<String> = Vec::new();
    for key in ["SystemRoot", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "ProgramData"] {
        if let Ok(value) = std::env::var(key) {
            protected_roots.push(value);
        }
    }
    // Program Files 可能装在非系统盘，两个盘符都算上
    for drive in [std::env::var("SystemDrive").unwrap_or_default(), "C:".to_string()] {
        if drive.is_empty() {
            continue;
        }
        protected_roots.push(format!(r"{}\Program Files", drive));
        protected_roots.push(format!(r"{}\Program Files (x86)", drive));
        protected_roots.push(format!(r"{}\ProgramData", drive));
    }

    protected_roots.iter().any(|root| {
        !root.trim().is_empty() && normalize_path(Path::new(root)).trim_end_matches('\\') == normalized
    })
}

/// 路径中是否存在受保护的系统目录名（整段精确匹配）
#[cfg(windows)]
fn has_protected_directory_component(path: &Path) -> bool {
    path.components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_lowercase();
        !name.is_empty() && PROTECTED_DIRECTORY_NAMES.contains(&name.as_str())
    })
}

/// 计算开始菜单根目录（用户 + 所有用户）
///
/// 开始菜单路径本身包含 `Microsoft\Windows` 段，如果直接套用组件黑名单，
/// 整棵开始菜单树会被跳过，快捷方式残留永远扫不到；这里只对这些特定路径放行。
#[cfg(windows)]
fn start_menu_roots() -> &'static [String] {
    static ROOTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    ROOTS.get_or_init(|| {
        let mut roots = Vec::new();
        if let Ok(appdata) = std::env::var("APPDATA") {
            roots.push(
                normalize_path(Path::new(&format!(r"{}\Microsoft\Windows\Start Menu", appdata)))
                    .trim_end_matches('\\')
                    .to_string(),
            );
        }
        let program_data = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
        roots.push(
            normalize_path(Path::new(&format!(r"{}\Microsoft\Windows\Start Menu", program_data)))
                .trim_end_matches('\\')
                .to_string(),
        );
        roots
    })
}

/// 路径是否位于开始菜单目录内部（不包含开始菜单根目录本身）
#[cfg(windows)]
fn is_within_start_menu(path: &Path) -> bool {
    let normalized = normalize_path(path).trim_end_matches('\\').to_string();
    start_menu_roots().iter().any(|root| {
        normalized.len() > root.len()
            && normalized.starts_with(root.as_str())
            && normalized.as_bytes().get(root.len()) == Some(&b'\\')
    })
}

/// 扫描时是否允许穿过该路径：只放行通往开始菜单的祖先链与开始菜单内部。
/// 这样 `AppData\Microsoft` 这层目录本身不会被黑名单整棵剪掉，
/// 但同级的其他 Microsoft 子目录仍会被跳过。
#[cfg(windows)]
fn is_start_menu_traversal_path(path: &Path) -> bool {
    let normalized = normalize_path(path).trim_end_matches('\\').to_string();
    let within = |root: &String| {
        normalized.len() > root.len()
            && normalized.starts_with(root.as_str())
            && normalized.as_bytes().get(root.len()) == Some(&b'\\')
    };
    start_menu_roots().iter().any(|root| {
        normalized == *root
            || within(root)
            // 必须是完整的父级路径前缀，避免 `...\Micro` 这种误匹配
            || root.starts_with(&format!("{}\\", normalized))
    })
}

/// 是否禁止把该路径作为删除目标
///
/// 三个判据：受保护根目录本身、Windows 目录内、路径中出现受保护的系统目录名。
/// 开始菜单内部是用户快捷方式的正常清理目标，单独放行（其路径天然包含 Microsoft\Windows）。
/// 注意这里不用于判断"能不能扫描根目录"，见 `is_scan_blocked_path`。
#[cfg(windows)]
fn is_blacklisted_path(path: &Path) -> bool {
    if is_protected_root(path) || is_inside_windows_directory(path) {
        return true;
    }
    if is_within_start_menu(path) {
        return false;
    }
    has_protected_directory_component(path)
}

/// 残留扫描遍历时的剪枝判断：放行通往开始菜单的路径及其内部，
/// 其余命中系统目录名的子树（如 `AppData\Local\Microsoft` 其他分支）仍跳过
#[cfg(windows)]
fn is_scan_blocked_path(path: &Path) -> bool {
    if is_protected_root(path) || is_inside_windows_directory(path) {
        return true;
    }
    if is_start_menu_traversal_path(path) {
        return false;
    }
    has_protected_directory_component(path)
}

/// 是否允许把该路径当作残留扫描的根目录
///
/// 只挡"绝对不能遍历"的位置：盘符根与 Windows 目录。
/// 复用 `is_blacklisted_path` 会把 ProgramData / Program Files 这些
/// 本来就是扫描根目录的位置一并挡掉，导致残留扫描直接失效。
#[cfg(windows)]
fn is_scan_root_allowed(path: &Path) -> bool {
    path.parent().is_some() && !is_inside_windows_directory(path)
}

/// 强制删除文件或目录
///
/// 三级回退策略：
/// 1. 直接调用 std::fs 删除（大多数场景）
/// 2. 递归清除只读属性后重试（覆盖 Read-only / 部分安装器设置的保护属性）
/// 3. 调用 Windows 的 takeown / icacls 夺回所有权与完全控制权限后再次重试
///    —— 覆盖 "Access Denied / 拒绝访问" 场景
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum DeleteOutcome {
    /// 已经删除
    Deleted,
    /// 文件仍被占用，已安排重启后由系统删除
    ScheduledOnReboot,
}

#[cfg(windows)]
fn force_delete_path(path: &Path) -> Result<DeleteOutcome, String> {
    // 第 1 步：直接尝试
    if try_remove(path).is_ok() {
        return Ok(DeleteOutcome::Deleted);
    }

    // 第 2 步：清除只读属性后重试
    let _ = clear_readonly_recursively(path);
    if let Err(err) = try_remove(path) {
        // 第 3 步：夺权 + 授权 + 重试
        let path_str = path.to_string_lossy().to_string();
        if path.is_dir() {
            let _ = run_silent("takeown", &["/F", &path_str, "/R", "/D", "Y"]);
            // S-1-5-32-544 = BUILTIN\Administrators（避免本地化差异）
            let _ = run_silent(
                "icacls",
                &[&path_str, "/grant", "*S-1-5-32-544:F", "/T", "/C", "/Q"],
            );
        } else {
            let _ = run_silent("takeown", &["/F", &path_str]);
            let _ = run_silent(
                "icacls",
                &[&path_str, "/grant", "*S-1-5-32-544:F", "/C", "/Q"],
            );
        }
        let _ = clear_readonly_recursively(path);

        if let Err(final_err) = try_remove(path) {
            // 第 4 步：文件被占用（多为进程还在跑）→ 交给系统在重启后删除，
            // 比直接报"权限不足"更接近用户预期（Geek 等工具也是这个做法）
            if crate::migration::schedule_remove_on_reboot(path) {
                return Ok(DeleteOutcome::ScheduledOnReboot);
            }
            return Err(crate::localized_format!("删除失败：{}；权限回退后仍失败：{}",
                    "Deletion failed: {}. Permission fallback also failed: {}",
                err, final_err
            ));
        }
    }

    Ok(DeleteOutcome::Deleted)
}

#[cfg(windows)]
fn try_remove(path: &Path) -> Result<(), String> {
    let result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|e| e.to_string())
}

/// 递归清除只读属性；单文件也适用
#[cfg(windows)]
fn clear_readonly_recursively(path: &Path) -> Result<(), String> {
    if path.is_file() {
        return clear_readonly_single(path);
    }
    if path.is_dir() {
        for entry in WalkDir::new(path).into_iter().flatten() {
            let _ = clear_readonly_single(entry.path());
        }
        // 目录本身也清理一次（deny 属性常挂在目录上）
        let _ = clear_readonly_single(path);
    }
    Ok(())
}

#[cfg(windows)]
fn clear_readonly_single(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    let mut perm = meta.permissions();
    if perm.readonly() {
        perm.set_readonly(false);
        fs::set_permissions(path, perm).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 注册表删除失败的归类
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum RegistryDeleteFailure {
    /// 键已经不存在（卸载器自己删掉了，我们删得晚）
    AlreadyGone,
    /// 权限不足，需要提权重试
    NeedsElevation,
    /// 其它错误
    Other,
}

/// 归类注册表删除失败原因
///
/// 单独抽出来是为了可测：`NotFound` 与"权限不足"的处理完全不同——
/// 前者是成功（键确实没了），后者才需要提权。
#[cfg(windows)]
fn classify_registry_delete_failure(error: &std::io::Error) -> RegistryDeleteFailure {
    match error.kind() {
        std::io::ErrorKind::NotFound => RegistryDeleteFailure::AlreadyGone,
        std::io::ErrorKind::PermissionDenied => RegistryDeleteFailure::NeedsElevation,
        _ => RegistryDeleteFailure::Other,
    }
}

/// 判断注册表键当前是否还存在（读不了但存在也按存在处理）
#[cfg(windows)]
fn registry_key_exists(hkey: HKEY, sub_path: &str) -> bool {
    match RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ) {
        Ok(_) => true,
        // 读权限不足说明键还在，只是我们读不了；只有 NotFound 才代表真没了
        Err(error) => classify_registry_delete_failure(&error) != RegistryDeleteFailure::AlreadyGone,
    }
}

/// 把 HKEY 转成 reg.exe 认得的根键名
#[cfg(windows)]
fn registry_hive_label(hkey: HKEY) -> &'static str {
    if hkey == HKEY_CURRENT_USER {
        "HKCU"
    } else {
        "HKLM"
    }
}

/// 删除注册表键，必要时提权重试
///
/// 返回 true 表示"该键现在确实不存在"。注意这里包含两种情况：
/// 1. 我们删掉了它
/// 2. 它本来就已经不存在——卸载器通常会把键一起删掉，我们删得晚，
///    这种情况必须算成功，否则会像 PyCharm 那样把已清理的项报成"未能删除"
#[cfg(windows)]
fn delete_registry_key_robust(hkey: HKEY, sub_path: &str) -> bool {
    if !registry_key_exists(hkey, sub_path) {
        return true;
    }

    match RegKey::predef(hkey).delete_subkey_all(sub_path) {
        Ok(()) => return true,
        Err(error) => {
            // 竞态：别的进程刚好删掉了
            if !registry_key_exists(hkey, sub_path) {
                return true;
            }
            if classify_registry_delete_failure(&error) != RegistryDeleteFailure::NeedsElevation {
                log_warn!("uninstall", "删除注册表键失败 {}: {}", sub_path, error);
                return false;
            }
        }
    }

    // 权限不足：提权后重试一次（用户已确认允许提权，UAC 由系统弹出）
    let full_path = format!("{}\\{}", registry_hive_label(hkey), sub_path);
    let reg_exe = std::env::var("SystemRoot")
        .map(|root| format!(r"{}\System32\reg.exe", root))
        .unwrap_or_else(|_| "reg.exe".to_string());
    log_warn!("uninstall", "注册表键权限不足，提权重试: {}", full_path);
    if let Err(error) = spawn_elevated_and_wait(
        &reg_exe,
        &["delete".to_string(), full_path, "/f".to_string()],
        None,
    ) {
        // reg delete 对"键不存在"也会返回非 0，因此失败只记日志，
        // 最终以"键是否真的还在"为准，避免把已删掉的键报成失败
        log_warn!("uninstall", "提权删除注册表键返回错误: {}", error);
    }
    !registry_key_exists(hkey, sub_path)
}

/// 判断注册表值是否存在（读不了但键在时按存在处理，保守不误报已删）
#[cfg(windows)]
fn registry_value_exists(hkey: HKEY, sub_path: &str, value_name: &str) -> bool {
    match RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ) {
        Ok(key) => key.get_raw_value(value_name).is_ok(),
        Err(error) => classify_registry_delete_failure(&error) != RegistryDeleteFailure::AlreadyGone,
    }
}

/// 删除注册表值（只删值不删键），权限不足时通过 UAC 提权重试一次
#[cfg(windows)]
fn delete_registry_value_robust(hkey: HKEY, sub_path: &str, value_name: &str) -> bool {
    if !registry_value_exists(hkey, sub_path, value_name) {
        return true;
    }
    let key = match RegKey::predef(hkey)
        .open_subkey_with_flags(sub_path, KEY_READ | winreg::enums::KEY_SET_VALUE)
    {
        Ok(key) => key,
        Err(error) => {
            if classify_registry_delete_failure(&error) != RegistryDeleteFailure::NeedsElevation {
                log_warn!("uninstall", "打开启动项注册表键失败 {}: {}", sub_path, error);
                return false;
            }
            return delete_registry_value_elevated(hkey, sub_path, value_name);
        }
    };
    match key.delete_value(value_name) {
        Ok(()) => true,
        Err(error) => {
            if !registry_value_exists(hkey, sub_path, value_name) {
                return true;
            }
            if classify_registry_delete_failure(&error) != RegistryDeleteFailure::NeedsElevation {
                log_warn!("uninstall", "删除注册表值失败 {}\\{}: {}", sub_path, value_name, error);
                return false;
            }
            delete_registry_value_elevated(hkey, sub_path, value_name)
        }
    }
}

#[cfg(windows)]
fn delete_registry_value_elevated(hkey: HKEY, sub_path: &str, value_name: &str) -> bool {
    let full_path = format!("{}\\{}", registry_hive_label(hkey), sub_path);
    let reg_exe = std::env::var("SystemRoot")
        .map(|root| format!(r"{}\System32\reg.exe", root))
        .unwrap_or_else(|_| "reg.exe".to_string());
    if let Err(error) = spawn_elevated_and_wait(
        &reg_exe,
        &[
            "delete".to_string(),
            full_path,
            "/v".to_string(),
            value_name.to_string(),
            "/f".to_string(),
        ],
        None,
    ) {
        log_warn!("uninstall", "提权删除注册表值返回错误: {}", error);
    }
    !registry_value_exists(hkey, sub_path, value_name)
}

/// 在无窗口的情况下执行一个命令行工具，忽略返回码，仅用于权限回退
#[cfg(windows)]
fn run_silent(program: &str, args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn is_blacklisted_registry_path(_hkey: HKEY, sub_path: &str) -> bool {
    let normalized = sub_path.trim().to_lowercase();

    // 防止删除根级 Software 节点
    if normalized == "software" {
        return true;
    }

    // App Paths 下的单个应用条目是常规残留清理目标（仍须通过“值指向安装目录”校验），
    // 不能被 Software\Microsoft\Windows 整段黑名单挡住
    let app_paths_prefix = r"software\microsoft\windows\currentversion\app paths\";
    if normalized.starts_with(app_paths_prefix) && normalized.len() > app_paths_prefix.len() {
        return false;
    }

    // 防止误删系统核心注册表路径
    if normalized == r"software\microsoft" || normalized.starts_with(r"software\microsoft\windows") {
        return true;
    }

    false
}

// ============================================================================
// 注册表/命令辅助函数
// ============================================================================

#[cfg(windows)]
fn read_uninstall_commands_from_registry_path(path: &str) -> Vec<String> {
    let (hkey, sub_path) = match parse_registry_path(path) {
        Some(v) => v,
        None => {
            eprintln!("[viap][uninstall] 无法解析注册表路径: {}", path);
            return Vec::new();
        }
    };
    let key = match RegKey::predef(hkey).open_subkey_with_flags(sub_path, KEY_READ) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "[viap][uninstall] 打开注册表键失败: hive={:?} path={} error={}",
                hkey, sub_path, e
            );
            return Vec::new();
        }
    };

    let mut cmds = Vec::new();

    let quiet: String = key.get_value("QuietUninstallString").unwrap_or_default();
    if is_valid_uninstall_command(&quiet) {
        cmds.push(quiet.trim().to_string());
    }

    let normal: String = key.get_value("UninstallString").unwrap_or_default();
    if is_valid_uninstall_command(&normal) {
        let normalized = normal.trim().to_string();
        if !cmds.iter().any(|v| v.eq_ignore_ascii_case(&normalized)) {
            cmds.push(normalized);
        }
    }

    if cmds.is_empty() {
        eprintln!(
            "[viap][uninstall] 注册表键存在但无有效卸载命令: path={}",
            sub_path
        );
    }

    cmds
}

#[cfg(windows)]
fn find_uninstall_by_display_name(app_id: &str) -> Option<String> {
    find_uninstall_commands_by_display_name(app_id).into_iter().next()
}

#[cfg(windows)]
fn find_uninstall_commands_by_display_name(app_id: &str) -> Vec<String> {
    let query = app_id.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }

    // 遍历四棵 Uninstall 注册表根（含 HKCU 32 位视图）
    let registry_roots: [(HKEY, &str); 4] = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];

    for (hkey, path) in registry_roots {
        let uninstall_key = match RegKey::predef(hkey).open_subkey_with_flags(path, KEY_READ) {
            Ok(k) => k,
            Err(_) => continue,
        };

        for subkey_name in uninstall_key.enum_keys().filter_map(|x| x.ok()) {
            let subkey = match uninstall_key.open_subkey_with_flags(&subkey_name, KEY_READ) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let display_name: String = subkey.get_value("DisplayName").unwrap_or_default();
            if display_name.trim().to_lowercase() != query {
                continue;
            }

            let mut cmds = Vec::new();

            let quiet: String = subkey.get_value("QuietUninstallString").unwrap_or_default();
            if is_valid_uninstall_command(&quiet) {
                cmds.push(quiet.trim().to_string());
            }

            let normal: String = subkey.get_value("UninstallString").unwrap_or_default();
            if is_valid_uninstall_command(&normal) {
                let normalized = normal.trim().to_string();
                if !cmds.iter().any(|v| v.eq_ignore_ascii_case(&normalized)) {
                    cmds.push(normalized);
                }
            }

            if !cmds.is_empty() {
                return cmds;
            }
        }
    }

    Vec::new()
}

/// 按 InstallLocation 回退搜索卸载命令
/// 当 DisplayName 精确匹配失败时调用，用于处理文件系统扫描到的应用
/// （此时 display_name 来自目录名，与注册表 DisplayName 可能不完全一致）
#[cfg(windows)]
fn find_uninstall_commands_by_install_location(install_location: &str) -> Vec<String> {
    let target = install_location.trim().to_lowercase();
    if target.is_empty() {
        return Vec::new();
    }
    // 归一化：统一去除尾部反斜杠，确保路径比较不受格式差异影响
    let normalized = target.trim_end_matches('\\').to_string();

    let registry_roots: [(HKEY, &str); 4] = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];

    for (hkey, path) in registry_roots {
        let uninstall_key = match RegKey::predef(hkey).open_subkey_with_flags(path, KEY_READ) {
            Ok(k) => k,
            Err(_) => continue,
        };

        for subkey_name in uninstall_key.enum_keys().filter_map(|x| x.ok()) {
            let subkey = match uninstall_key.open_subkey_with_flags(&subkey_name, KEY_READ) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let loc: String = subkey.get_value("InstallLocation").unwrap_or_default();
            let expanded_location = expand_windows_environment_variables(&loc);
            if expanded_location.trim().to_lowercase().trim_end_matches('\\') != normalized {
                continue;
            }

            let mut cmds = Vec::new();

            let quiet: String = subkey.get_value("QuietUninstallString").unwrap_or_default();
            if is_valid_uninstall_command(&quiet) {
                cmds.push(quiet.trim().to_string());
            }

            let normal: String = subkey.get_value("UninstallString").unwrap_or_default();
            if is_valid_uninstall_command(&normal) {
                let normalized_cmd = normal.trim().to_string();
                if !cmds.iter().any(|v| v.eq_ignore_ascii_case(&normalized_cmd)) {
                    cmds.push(normalized_cmd);
                }
            }

            if !cmds.is_empty() {
                return cmds;
            }
        }
    }

    Vec::new()
}

/// 在安装目录中扫描卸载器可执行文件（最终兜底策略）
/// 匹配文件名含 "unin"、"uninstall"、"卸载" 的 .exe 文件
/// 扫描范围：安装目录顶层 + 一层子目录
#[cfg(windows)]
fn scan_uninstaller_in_directory(dir: &str) -> Option<String> {
    let install_dir = Path::new(dir);
    if !install_dir.is_dir() {
        return None;
    }
    // 判断文件名是否匹配卸载器特征
    fn looks_like_uninstaller(name: &str) -> bool {
        let lower = name.to_lowercase();
        lower.contains("unin") || lower.contains("uninstall") || lower.contains("卸载")
    }

    // 扫描指定目录，返回第一个匹配的 .exe 的完整路径
    fn scan_single_dir(dir_path: &Path) -> Option<String> {
        let entries = match std::fs::read_dir(dir_path) {
            Ok(e) => e,
            Err(_) => return None,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|e| e == "exe").unwrap_or(false) {
                if let Some(name) = path.file_stem().and_then(|n| n.to_str()) {
                    if looks_like_uninstaller(name) {
                        return Some(path.to_string_lossy().to_string());
                    }
                }
            }
        }
        None
    }

    // 1) 安装目录顶层
    if let Some(found) = scan_single_dir(install_dir) {
        return Some(found);
    }

    // 2) 安装目录下一层子目录
    let sub_entries = match std::fs::read_dir(install_dir) {
        Ok(e) => e,
        Err(_) => return None,
    };
    for sub in sub_entries.flatten() {
        let Ok(ft) = sub.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        if let Some(found) = scan_single_dir(&sub.path()) {
            return Some(found);
        }
    }

    None
}

#[cfg(windows)]
pub(crate) fn parse_registry_path(path: &str) -> Option<(HKEY, &str)> {
    if let Some(rest) = path.strip_prefix("HKLM\\") {
        return Some((HKEY_LOCAL_MACHINE, rest));
    }
    if let Some(rest) = path.strip_prefix("HKEY_LOCAL_MACHINE\\") {
        return Some((HKEY_LOCAL_MACHINE, rest));
    }
    if let Some(rest) = path.strip_prefix("HKCU\\") {
        return Some((HKEY_CURRENT_USER, rest));
    }
    if let Some(rest) = path.strip_prefix("HKEY_CURRENT_USER\\") {
        return Some((HKEY_CURRENT_USER, rest));
    }
    None
}

#[cfg(windows)]
fn is_valid_uninstall_command(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }

    let normalized = trimmed.trim_matches('"').trim();
    if normalized.is_empty() {
        return false;
    }

    normalized != "\\" && normalized != "\\\\" && normalized != "/"
}

/// 从注册表键读取安装路径，含 DisplayIcon / UninstallString 回退推导
/// 与 scanner::derive_install_location_from_icon 逻辑一致，确保
/// 即使注册表 InstallLocation 为空也能找到实际安装目录
#[cfg(windows)]
fn read_install_location_with_fallback(key: &RegKey) -> Option<String> {
    // 1) 直接读取 InstallLocation
    let loc: String = key.get_value("InstallLocation").unwrap_or_default();
    let sanitized = sanitize_search_text(&loc);
    if !sanitized.is_empty() {
        return Some(sanitized);
    }

    // 2) 尝试从 DisplayIcon 推导
    let display_icon: String = key.get_value("DisplayIcon").unwrap_or_default();
    if !display_icon.is_empty() {
        let expanded_icon = expand_windows_environment_variables(&display_icon);
        if let Some(dir) = derive_install_location_from_icon(&expanded_icon) {
            return Some(dir);
        }
    }

    // 3) 尝试从 UninstallString 推导
    let uninstall_string: String = key.get_value("UninstallString").unwrap_or_default();
    if !uninstall_string.is_empty() {
        let expanded_command = expand_windows_environment_variables(&uninstall_string);
        if let Some(dir) = derive_install_location_from_icon(&expanded_command) {
            return Some(dir);
        }
    }

    None
}

/// 从 DisplayIcon / UninstallString 字段尝试推导安装目录
/// 形式如 "C:\path\app.exe,0" 或 "\"C:\path\uninst.exe\" /S"
#[cfg(windows)]
fn derive_install_location_from_icon(icon_or_uninstall: &str) -> Option<String> {
    let raw = icon_or_uninstall.trim();
    if raw.is_empty() {
        return None;
    }

    // 1) 先按逗号分割去掉 ",索引" 后缀（如 "C:\app.exe,0"）
    let (before_comma, _) = raw.split_once(',').unwrap_or((raw, ""));
    let before_comma = before_comma.trim();

    // 2) 提取实际存在的路径
    let path_str = find_existing_path_fragment(before_comma)?;
    let p = Path::new(&path_str);

    // 若候选路径是文件，返回其父目录；若是目录，直接使用
    let dir = if p.is_file() {
        p.parent()?.to_path_buf()
    } else {
        p.to_path_buf()
    };

    // 过滤掉系统/无意义目录
    let lower = dir.to_string_lossy().to_lowercase();
    if lower.contains("\\windows\\system32")
        || lower.contains("\\windows\\syswow64")
        || lower.contains("\\common files\\")
    {
        return None;
    }

    Some(dir.to_string_lossy().to_string())
}

/// 从可能含空格且无引号的字符串中提取第一个实际存在的文件/目录路径
/// 例如 "C:\Program Files\App\app.exe" → 逐词拼接试探直到找到存在路径
/// 如果已用引号包裹，直接提取引号内容
#[cfg(windows)]
fn find_existing_path_fragment(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 引号包裹：直接提取引号内容
    if trimmed.starts_with('"') {
        let rest = &trimmed[1..];
        let end = rest.find('"')?;
        return Some(rest[..end].to_string());
    }

    // 无引号：从最长前缀递减试探，找到第一个存在的文件/目录
    // 处理 C:\Program Files\App\app.exe 这类含空格的路径
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    for i in (1..=tokens.len()).rev() {
        let candidate = tokens[..i].join(" ");
        if Path::new(&candidate).exists() {
            return Some(candidate);
        }
    }

    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn accepts_common_msi_completion_codes() {
        // MSI 的“已卸载”和“需要重启”都代表卸载动作已被系统接受。
        for code in [0, 1605, 1614, 1641, 3010] {
            assert!(is_successful_uninstall_exit_code(code));
        }
        assert!(!is_successful_uninstall_exit_code(1603));
    }

    #[test]
    fn expands_registered_environment_variables() {
        let system_root = std::env::var("SystemRoot").expect("Windows 应提供 SystemRoot 环境变量");
        let expanded = expand_windows_environment_variables(r"%SystemRoot%\System32");
        assert_eq!(expanded, format!(r"{}\System32", system_root));
    }

    #[test]
    fn accepts_portable_app_inside_generic_directory() {
        let test_root = std::env::temp_dir().join(format!(
            "viap-uninstaller-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&test_root).expect("创建卸载器测试目录失败");
        std::fs::write(test_root.join("geek.exe"), b"test").expect("创建测试 exe 失败");

        // 目录名是 SystemTools，但实际 exe 明确属于 geek，应该允许继续安全校验。
        assert!(directory_contains_matching_executable(&test_root, "geek"));
        let _ = std::fs::remove_dir_all(test_root);
    }

    /// 启动项值删除只删指定值，不影响同键其他值；键不存在或值已消失都视为成功
    #[test]
    fn registry_value_cleanup_is_scoped_to_one_value() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let sub_path = format!(r"Software\ViaPUninstallTest_{}\App", suffix);
        let created = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&sub_path)
            .expect("创建测试注册表键失败");
        let (key, _) = created;
        key.set_value("StartupValue", &"test").expect("写入测试值失败");
        key.set_value("KeepValue", &"keep").expect("写入保留值失败");
        drop(key);

        assert!(registry_value_exists(HKEY_CURRENT_USER, &sub_path, "StartupValue"));
        assert!(delete_registry_value_robust(HKEY_CURRENT_USER, &sub_path, "StartupValue"));
        assert!(!registry_value_exists(HKEY_CURRENT_USER, &sub_path, "StartupValue"));
        assert!(registry_value_exists(HKEY_CURRENT_USER, &sub_path, "KeepValue"), "不能误删同键其他值");
        assert!(delete_registry_value_robust(HKEY_CURRENT_USER, &sub_path, "StartupValue"), "重复删除应视为成功");

        let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&sub_path);
    }

    /// 注册项归属校验支持“值指向安装目录”作为强证据（App Paths / CLSID / 文件关联）
    #[test]
    fn registry_key_cleanup_accepts_values_pointing_into_install_location() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let install_dir = std::env::temp_dir().join(format!("viap-reg-loc-{suffix}"));
        std::fs::create_dir_all(&install_dir).expect("创建临时安装目录失败");
        let sub_path = format!(r"Software\ViaPRegistryTest_{}\App", suffix);
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&sub_path)
            .expect("创建测试注册表键失败");
        let server_path = install_dir.join("shell.dll").to_string_lossy().to_string();
        key.set_value("InprocServer32", &server_path).expect("写入测试值失败");
        drop(key);

        assert!(!is_safe_registry_cleanup_target(HKEY_CURRENT_USER, &sub_path, &[], None));
        assert!(is_safe_registry_cleanup_target(
            HKEY_CURRENT_USER,
            &sub_path,
            &[],
            Some(&install_dir.to_string_lossy())
        ));

        let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&sub_path);
        let _ = std::fs::remove_dir_all(&install_dir);
    }

    /// 开始菜单路径天然包含 Microsoft\Windows，扫描和清理都必须放行，
    /// 但同一父目录下其他 Microsoft 子目录仍应跳过
    #[test]
    fn start_menu_paths_are_allowed_through_component_blacklist() {
        let appdata = std::env::var("APPDATA").expect("APPDATA 应存在");
        let start_menu = PathBuf::from(&appdata).join(r"Microsoft\Windows\Start Menu");
        let programs = start_menu.join("Programs");
        let shortcut = programs.join("Beekeeper Studio.lnk");

        assert!(is_within_start_menu(&shortcut));
        assert!(!is_blacklisted_path(&shortcut), "开始菜单快捷方式必须允许作为清理目标");
        assert!(!is_scan_blocked_path(&shortcut));
        assert!(!is_scan_blocked_path(&PathBuf::from(&appdata).join("Microsoft")));
        assert!(!is_scan_blocked_path(&PathBuf::from(&appdata).join(r"Microsoft\Windows")));

        // 与开始菜单无关的 Microsoft 子目录仍然被剪枝
        let sibling = PathBuf::from(&appdata).join(r"Microsoft\Edge");
        assert!(is_scan_blocked_path(&sibling));

        // 匹配上下文命中快捷方式文件名主干
        let context = build_strict_scan_context("Beekeeper Studio", None, None).expect("构建上下文失败");
        assert!(matches_strict_leftover_path(&shortcut, &context));
        assert!(!matches_strict_leftover_path(
            &programs.join("Other App.lnk"),
            &context
        ));
    }

    /// App Paths 单应用项允许进入归属校验；其他 Software\Microsoft\Windows 键仍禁止
    #[test]
    fn registry_blacklist_exempts_only_app_paths_entries() {
        assert!(!is_blacklisted_registry_path(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\app.exe"
        ));
        assert!(is_blacklisted_registry_path(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run"
        ));
        assert!(is_blacklisted_registry_path(
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\App Paths"
        ));
    }

    /// 模拟残留扫描：临时目录中的同名快捷方式、数据目录与更新器目录必须被扫出，无关项不命中
    #[test]
    fn residue_scan_finds_shortcut_and_data_folder() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-residue-sim-{suffix}"));
        let desktop = root.join("Desktop");
        let roaming = root.join("Roaming");
        std::fs::create_dir_all(&desktop).expect("创建模拟桌面失败");
        std::fs::create_dir_all(roaming.join("Beekeeper Studio")).expect("创建模拟数据目录失败");
        std::fs::create_dir_all(roaming.join("Beekeeper Studio-updater")).expect("创建模拟更新器目录失败");
        std::fs::create_dir_all(roaming.join("Other-updater")).expect("创建无关更新器目录失败");
        let matching_shortcut = desktop.join("Beekeeper Studio.lnk");
        let unrelated_shortcut = desktop.join("Other App.lnk");
        std::fs::write(&matching_shortcut, b"lnk").expect("写入快捷方式失败");
        std::fs::write(&unrelated_shortcut, b"lnk").expect("写入快捷方式失败");
        std::fs::write(roaming.join("Beekeeper Studio").join("state.db"), b"data")
            .expect("写入模拟数据失败");

        let context = build_strict_scan_context("Beekeeper Studio", None, None).expect("构建上下文失败");
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        scan_filesystem_residue(
            &[(root.to_string_lossy().to_string(), 5)],
            &context,
            &mut items,
            &mut seen,
        );
        let paths: Vec<String> = items.iter().map(|item| item.path.to_lowercase()).collect();
        assert!(paths.contains(&matching_shortcut.to_string_lossy().to_lowercase()), "同名快捷方式应被扫出");
        assert!(paths.contains(&roaming.join("Beekeeper Studio").to_string_lossy().to_lowercase()), "应用数据目录应被扫出");
        assert!(
            paths.contains(&roaming.join("Beekeeper Studio-updater").to_string_lossy().to_lowercase()),
            "更新器目录应被扫出"
        );
        assert!(!paths.contains(&unrelated_shortcut.to_string_lossy().to_lowercase()), "无关快捷方式不能误报");
        assert!(
            !paths.contains(&roaming.join("Other-updater").to_string_lossy().to_lowercase()),
            "无关更新器目录不能误报"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// uTools 这类安装目录名与显示名不同的应用，也要能识别 AppData\Local\uTools-updater
    #[test]
    fn leftover_path_matches_app_updater_folder() {
        let context = build_strict_scan_context(
            "uTools 8.0.2",
            None,
            Some(r"C:\Users\A\AppData\Local\Programs\uTools"),
        )
        .expect("构建上下文失败");
        assert!(matches_strict_leftover_path(
            Path::new(r"C:\Users\A\AppData\Local\uTools-updater"),
            &context
        ));
        assert!(!matches_strict_leftover_path(
            Path::new(r"C:\Users\A\AppData\Local\uTools-cache"),
            &context
        ));
    }
}

#[cfg(all(test, windows))]
mod process_tests {
    use super::*;

    #[test]
    fn process_touches_directory_covers_exe_and_command_line() {
        let location = r"e:\ide\pycharm 2025.2.4";

        // 卸载器本体就在安装目录里
        assert!(process_touches_directory(
            Some(Path::new(r"E:\IDE\PyCharm 2025.2.4\Uninstall.exe")),
            &[],
            location
        ));
        // 卸载器把自己复制到临时目录，但命令行带着安装目录
        assert!(process_touches_directory(
            Some(Path::new(r"C:\Users\me\AppData\Local\Temp\Un_A.exe")),
            &[r"C:\Users\me\AppData\Local\Temp\Un_A.exe".to_string(), r"E:\IDE\PyCharm 2025.2.4".to_string()],
            location
        ));
        // 与自己无关的进程不能被算进来
        assert!(!process_touches_directory(
            Some(Path::new(r"C:\Windows\explorer.exe")),
            &[],
            location
        ));
        assert!(!process_touches_directory(None, &[], location));
    }

    #[test]
    fn portable_app_folder_with_windows_in_name_is_deletable() {
        // 真实误伤案例：目录名带 -windows-x64 的便携应用曾被当成系统目录拒绝卸载
        for path in [
            r"D:\software\other\RoachPet-1.0.0-windows-x64-portable",
            r"D:\software\other\RoachPet-1.0.0-windows-x64-portable\RoachPet.exe",
            r"C:\Program Files\RoachPet",
            r"D:\apps\tauri-app",
            r"D:\apps\webview2-wrapper",
        ] {
            assert!(
                !is_blacklisted_path(Path::new(path)),
                "普通应用目录不应被当成系统目录: {}",
                path
            );
        }
    }

    #[test]
    fn system_directories_stay_protected() {
        for path in [
            r"C:\Windows",
            r"C:\Windows\System32\drivers",
            r"C:\Program Files",
            r"C:\Program Files\Common Files",
            r"C:\Program Files\WindowsApps",
            r"C:\ProgramData\Microsoft",
            r"D:\apps\tauri",
            r"C:\",
        ] {
            assert!(
                is_blacklisted_path(Path::new(path)),
                "系统目录必须保持受保护: {}",
                path
            );
        }

        // 只按整段目录名匹配：带前缀的目录名不算命中
        assert!(!is_blacklisted_path(Path::new(r"C:\Program Files\Microsoft VS Code")));
    }

    #[test]
    fn scan_roots_allow_data_and_program_directories() {
        // 残留扫描必须能进入这些位置，否则功能整体失效
        for path in [
            r"C:\ProgramData",
            r"C:\Program Files",
            r"C:\Users\me\AppData\Roaming",
            r"C:\Users\me\AppData\Local",
        ] {
            assert!(
                is_scan_root_allowed(Path::new(path)),
                "残留扫描根目录不应被挡住: {}",
                path
            );
        }
        // 盘符根与 Windows 目录仍然不允许遍历
        assert!(!is_scan_root_allowed(Path::new(r"C:\")));
        assert!(!is_scan_root_allowed(Path::new(r"C:\Windows")));
        assert!(!is_scan_root_allowed(Path::new(r"C:\Windows\System32")));
    }

    #[test]
    fn registry_delete_failures_are_classified_by_kind() {
        use std::io::{Error, ErrorKind};

        // NotFound 必须归类为"本来就没有"，否则会把卸载器已清理的项报成失败
        assert_eq!(
            classify_registry_delete_failure(&Error::from(ErrorKind::NotFound)),
            RegistryDeleteFailure::AlreadyGone
        );
        assert_eq!(
            classify_registry_delete_failure(&Error::from(ErrorKind::PermissionDenied)),
            RegistryDeleteFailure::NeedsElevation
        );
        assert_eq!(
            classify_registry_delete_failure(&Error::from(ErrorKind::Other)),
            RegistryDeleteFailure::Other
        );
    }

    #[test]
    fn deleting_a_missing_registry_key_counts_as_success() {
        // 用户目录下的路径不需要提权，可以在测试里真实建删
        let key_path = format!(
            r"Software\ViapTest\{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("系统时间应有效")
                .as_nanos()
        );

        // 键不存在时直接算成功（不能触发提权，否则测试会弹 UAC）
        assert!(
            delete_registry_key_robust(HKEY_CURRENT_USER, &key_path),
            "不存在的键应当视为删除成功"
        );

        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&key_path)
            .expect("创建测试键失败");
        let (child, _) = key.create_subkey("child").expect("创建子键失败");
        drop(child);
        drop(key);
        assert!(registry_key_exists(HKEY_CURRENT_USER, &key_path));

        // 真实删除：包含子键的整棵树都要清掉
        assert!(delete_registry_key_robust(HKEY_CURRENT_USER, &key_path));
        assert!(!registry_key_exists(HKEY_CURRENT_USER, &key_path));

        // 再删一次仍然返回成功，保证重复清理不会报错
        assert!(delete_registry_key_robust(HKEY_CURRENT_USER, &key_path));
    }

    #[test]
    fn directory_fingerprint_changes_when_content_changes() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-fingerprint-{suffix}"));
        std::fs::create_dir_all(root.join("lib")).expect("创建目录失败");
        std::fs::write(root.join("lib").join("a.dll"), b"x").expect("写入文件失败");

        let before = directory_fingerprint(&root).expect("指纹应当可用");
        // 只统计两层：这里删掉的是第三层文件，指纹不保证变化，
        // 因此改为删除第二层的子目录（真实卸载器也会整目录删除）
        std::fs::remove_dir_all(root.join("lib")).expect("删除目录失败");
        let after = directory_fingerprint(&root).expect("指纹应当可用");
        assert_ne!(before, after, "目录内容变化后指纹必须不同");

        // 不存在的目录返回 None，调用方据此跳过判断
        assert!(directory_fingerprint(&root.join("missing")).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn related_process_matching_covers_both_rules() {
        let install = Path::new(r"C:\Program Files\SomeApp");

        // 规则 1：安装目录内的进程
        assert!(is_related_process(
            Some(Path::new(r"C:\Program Files\SomeApp\SomeApp.exe")),
            "SomeApp.exe",
            Some(install),
            "SomeApp"
        ));
        assert!(is_related_process(
            Some(Path::new(r"C:\Program Files\SomeApp\bin\helper.exe")),
            "helper.exe",
            Some(install),
            "SomeApp"
        ));

        // 规则 2：进程名与应用名一致（忽略 .exe 与大小写）
        assert!(is_related_process(
            Some(Path::new(r"D:\other\place\someapp.exe")),
            "SomeApp.exe",
            None,
            "SomeApp"
        ));

        // 系统目录里的进程永远不动
        assert!(!is_related_process(
            Some(Path::new(r"C:\Windows\explorer.exe")),
            "explorer.exe",
            None,
            "explorer"
        ));
        assert!(!is_related_process(
            Some(Path::new(r"C:\Windows\System32\svchost.exe")),
            "svchost.exe",
            None,
            "svchost"
        ));

        // 无关进程
        assert!(!is_related_process(
            Some(Path::new(r"D:\software\other\Clash.exe")),
            "Clash.exe",
            Some(install),
            "SomeApp"
        ));
        // 没有应用名也没有安装目录：不做任何匹配
        assert!(!is_related_process(None, "anything.exe", None, ""));
    }

    /// 盘符根及其直接子目录不能作为删除目标，至少需要两级目录
    #[test]
    fn deletion_depth_rejects_drive_root_and_direct_children() {
        assert!(!has_safe_deletion_depth(Path::new(r"C:\")));
        assert!(!has_safe_deletion_depth(Path::new(r"C:\Foo")));
        assert!(!has_safe_deletion_depth(Path::new(r"\\server\share\App")));
        assert!(has_safe_deletion_depth(Path::new(r"C:\Users\Test\App")));
        assert!(has_safe_deletion_depth(Path::new(r"D:\Apps\Portable\App")));
    }

    /// 勾选全部顶层项时按整目录删除处理；漏选任一项则保持部分删除语义
    #[test]
    fn full_top_level_selection_is_detected() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-force-selection-{suffix}"));
        let install = root.join("App");
        std::fs::create_dir_all(install.join("sub")).expect("创建安装目录失败");
        std::fs::write(install.join("app.exe"), b"exe").expect("写入文件失败");
        std::fs::write(install.join("sub").join("data.bin"), b"data").expect("写入文件失败");

        let all = vec![install.join("app.exe"), install.join("sub")];
        assert!(selection_covers_install_dir(&install, &all).expect("比较失败"));
        assert!(!selection_covers_install_dir(&install, &all[..1]).expect("比较失败"));

        let empty = root.join("Empty");
        std::fs::create_dir_all(&empty).expect("创建空目录失败");
        assert!(!selection_covers_install_dir(&empty, &[]).expect("比较失败"));

        std::fs::remove_dir_all(&root).ok();
    }

    /// 全选强制删除必须连根目录一起删掉；部分勾选只删所选顶层项并保留应用目录
    #[test]
    fn execute_force_remove_handles_full_and_partial_selection() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-force-run-{suffix}"));
        let full_dir = root.join("FullApp");
        std::fs::create_dir_all(full_dir.join("sub")).expect("创建安装目录失败");
        std::fs::write(full_dir.join("app.exe"), b"12345").expect("写入文件失败");
        std::fs::write(full_dir.join("sub").join("data.bin"), b"1234567").expect("写入文件失败");

        let full_input = UninstallInput {
            app_id: Some("FullApp".to_string()),
            registry_path: None,
            install_location: Some(full_dir.to_string_lossy().to_string()),
            display_icon: None,
            use_recycle_bin: Some(false),
            selected_paths: None,
        };
        let outcome = execute_force_remove(&full_input, false).expect("全量强删失败");
        assert!(outcome.deleted_files);
        assert!(outcome.application_removed, "全量删除后应视为应用已移除");
        assert!(!full_dir.exists(), "全选时安装根目录也必须删除");
        assert_eq!(outcome.freed_bytes, 12);

        let partial_dir = root.join("PartialApp");
        std::fs::create_dir_all(&partial_dir).expect("创建安装目录失败");
        let keep_file = partial_dir.join("keep.bin");
        let drop_file = partial_dir.join("drop.bin");
        std::fs::write(&keep_file, b"keep").expect("写入文件失败");
        std::fs::write(&drop_file, b"drop-content").expect("写入文件失败");
        let partial_input = UninstallInput {
            app_id: Some("PartialApp".to_string()),
            registry_path: None,
            install_location: Some(partial_dir.to_string_lossy().to_string()),
            display_icon: None,
            use_recycle_bin: Some(false),
            selected_paths: Some(vec![drop_file.to_string_lossy().to_string()]),
        };
        let outcome = execute_force_remove(&partial_input, false).expect("部分强删失败");
        assert!(outcome.deleted_files);
        assert!(!outcome.application_removed, "部分勾选不能标记为已移除应用");
        assert!(!drop_file.exists());
        assert!(keep_file.exists(), "未勾选的文件必须保留");
        assert!(partial_dir.exists(), "部分删除时不能删除安装根目录");

        std::fs::remove_dir_all(&root).ok();
    }

    /// 残留清理路径应按回收站策略删文件，且不再永久删除时也能正常工作
    #[test]
    fn execute_cleanup_deletes_selected_file() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-cleanup-run-{suffix}"));
        std::fs::create_dir_all(&root).expect("创建测试目录失败");
        let target = root.join("residue.tmp");
        std::fs::write(&target, b"residue").expect("写入文件失败");

        let result = execute_cleanup(
            vec![target.to_string_lossy().to_string()],
            Some("CleanupTest".to_string()),
            None,
            None,
            Some(false),
        )
        .expect("清理失败");
        assert!(result.success);
        assert_eq!(result.cleaned_count, 1);
        assert!(!target.exists());

        std::fs::remove_dir_all(&root).ok();
    }
}
