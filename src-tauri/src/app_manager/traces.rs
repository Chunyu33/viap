// 系统痕迹检测（服务 / 驱动 / 计划任务）
//
// 卸载应用后，这些痕迹往往仍然存在：残留的服务会继续在后台运行、计划任务会定期拉起
// 已删除的程序。它们不在文件系统的"残留"范畴里，但用户最需要知道。
//
// 安全边界：这里**只读检测、只做提示**，绝不自动删除。删除服务/驱动/计划任务会
// 直接影响系统与服务管理器状态，交给用户自己按官方方式处理更稳妥。
//
// 性能：全部走注册表枚举（不调用 PowerShell、不扫描磁盘），只应作为"打开卸载确认时"
// 的按需调用，不参与应用列表扫描。

use serde::Serialize;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
use winreg::RegKey;

/// 系统痕迹条目
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SystemTrace {
    /// 类型：service | driver | task
    pub kind: String,
    /// 名称（服务名 / 任务名）
    pub name: String,
    /// 命中原因或可执行路径，便于用户确认
    pub detail: String,
}

/// 痕迹类型：服务
const KIND_SERVICE: &str = "service";
/// 痕迹类型：内核驱动
const KIND_DRIVER: &str = "driver";
/// 痕迹类型：计划任务
const KIND_TASK: &str = "task";

/// 单次检测返回上限，避免命中过多时刷屏
const MAX_TRACES: usize = 30;
/// 计划任务树的最大遍历深度（任务名通常形如 \厂商\产品\任务）
const MAX_TASK_DEPTH: usize = 3;

/// 与服务/任务名匹配时需要忽略的通用词，避免"update"这种词命中一大堆系统项
const GENERIC_TOKENS: &[&str] = &[
    "app", "application", "service", "services", "update", "updater", "setup", "install",
    "installer", "helper", "client", "server", "manager", "launcher", "runtime", "x64", "x86",
    "the", "and", "for", "inc", "ltd", "llc", "corp", "version", "win", "windows", "microsoft",
];

/// 把应用名切成用于匹配的 token（小写、去通用词、至少 3 个字符）
pub(crate) fn build_match_tokens(app_name: &str) -> Vec<String> {
    app_name
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .map(|token| token.to_lowercase())
        .filter(|token| token.len() >= 3 && !GENERIC_TOKENS.contains(&token.as_str()))
        .collect()
}

/// 判断某个服务/任务是否属于目标应用
///
/// 两条判据（任一成立）：
/// 1. 可执行文件路径落在安装目录内（最强证据，独立于名称）
/// 2. 名称或显示名包含应用名 token
pub(crate) fn trace_matches(
    name: &str,
    display_name: &str,
    image_path: Option<&str>,
    tokens: &[String],
    install_location: Option<&str>,
) -> bool {
    if let (Some(image), Some(location)) = (image_path, install_location) {
        let normalized_image = normalize_image_path(image);
        let normalized_location = location.trim_end_matches('\\').to_lowercase();
        if !normalized_location.is_empty() && normalized_image.starts_with(&normalized_location) {
            return true;
        }
    }

    let haystack = format!("{} {}", name.to_lowercase(), display_name.to_lowercase());
    tokens.iter().any(|token| haystack.contains(token.as_str()))
}

/// 归一化服务可执行路径：去掉引号、`\??\` 前缀，并把 `\SystemRoot\` 还原成 Windows 目录
fn normalize_image_path(image_path: &str) -> String {
    let cleaned = image_path
        .trim()
        .trim_matches('"')
        .trim_start_matches(r"\??\")
        .to_string();
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let expanded = cleaned.replace(r"\SystemRoot\", &format!("{}\\", system_root.trim_end_matches('\\')));
    // 服务路径常带启动参数（如 ...\svchost.exe -k netsvcs），只保留可执行文件部分
    let executable = expanded
        .split(" -")
        .next()
        .unwrap_or(&expanded)
        .trim()
        .trim_matches('"');
    executable.to_lowercase()
}

/// 检测目标应用遗留的服务、驱动与计划任务
pub fn detect_system_traces(
    app_name: &str,
    install_location: Option<&str>,
) -> Vec<SystemTrace> {
    let tokens = build_match_tokens(app_name);
    let install_location = install_location
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if tokens.is_empty() && install_location.is_none() {
        return Vec::new();
    }

    let mut traces = Vec::new();
    collect_service_traces(&tokens, install_location.as_deref(), &mut traces);
    collect_task_traces(&tokens, &mut traces);

    traces.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    traces.truncate(MAX_TRACES);
    traces
}

/// 枚举服务树，按名称/路径匹配（驱动也在同一棵树里，用 Type 区分）
fn collect_service_traces(
    tokens: &[String],
    install_location: Option<&str>,
    output: &mut Vec<SystemTrace>,
) {
    let services = match RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SYSTEM\CurrentControlSet\Services", KEY_READ)
    {
        Ok(key) => key,
        Err(error) => {
            log_warn!("uninstall", "读取服务列表失败: {}", error);
            return;
        }
    };

    for service_name in services.enum_keys().filter_map(|name| name.ok()) {
        if output.len() >= MAX_TRACES {
            return;
        }
        let Ok(key) = services.open_subkey_with_flags(&service_name, KEY_READ) else {
            continue;
        };
        let display_name: String = key.get_value("DisplayName").unwrap_or_default();
        let image_path: String = key.get_value("ImagePath").unwrap_or_default();
        // Type: 1/2 为内核驱动，其余为服务
        let service_type: u32 = key.get_value("Type").unwrap_or(0x10);

        if !trace_matches(
            &service_name,
            &display_name,
            Some(&image_path),
            tokens,
            install_location,
        ) {
            continue;
        }

        let kind = if service_type == 1 || service_type == 2 {
            KIND_DRIVER
        } else {
            KIND_SERVICE
        };
        let detail = if display_name.trim().is_empty() {
            image_path.clone()
        } else {
            format!("{} · {}", display_name, image_path)
        };
        output.push(SystemTrace {
            kind: kind.to_string(),
            name: service_name,
            detail: detail.trim_matches(|ch| ch == ' ' || ch == '·').to_string(),
        });
    }
}

/// 枚举计划任务
///
/// 优先读 `%SystemRoot%\System32\Tasks` 下的任务文件：普通用户即可读取；
/// 注册表的 TaskCache 树在非管理员下会被拒绝访问，只作为补充来源。
fn collect_task_traces(tokens: &[String], output: &mut Vec<SystemTrace>) {
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let tasks_dir = std::path::Path::new(&system_root).join("System32").join("Tasks");
    if tasks_dir.is_dir() {
        collect_tasks_from_directory(&tasks_dir, tokens, output);
    }
    if output.len() < MAX_TRACES {
        collect_tasks_from_registry(tokens, output);
    }
}

/// 从任务文件目录收集（文件名即任务名，子目录对应任务路径）
fn collect_tasks_from_directory(
    tasks_dir: &std::path::Path,
    tokens: &[String],
    output: &mut Vec<SystemTrace>,
) {
    for entry in walkdir::WalkDir::new(tasks_dir)
        .max_depth(MAX_TASK_DEPTH)
        .into_iter()
        .filter_map(|entry| entry.ok())
    {
        if output.len() >= MAX_TRACES {
            return;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(tasks_dir) else {
            continue;
        };
        let name = relative.to_string_lossy().replace('/', "\\");
        if !tokens
            .iter()
            .any(|token| name.to_lowercase().contains(token.as_str()))
        {
            continue;
        }
        output.push(SystemTrace {
            kind: KIND_TASK.to_string(),
            name: format!("\\{}", name),
            detail: crate::i18n::text("计划任务：应用卸载后仍可能被定期拉起", "Scheduled task may relaunch the app after uninstall").to_string(),
        });
    }
}

/// 从注册表任务树收集（需要管理员权限，取不到就安静跳过）
fn collect_tasks_from_registry(tokens: &[String], output: &mut Vec<SystemTrace>) {
    let Ok(root) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Schedule\TaskCache\Tree",
        KEY_READ,
    ) else {
        // 非管理员下这里会失败，属于正常情况，不需要打扰用户
        return;
    };

    let mut stack: Vec<(RegKey, String, usize)> = vec![(root, String::new(), 0)];
    while let Some((key, prefix, depth)) = stack.pop() {
        if output.len() >= MAX_TRACES {
            return;
        }
        for child_name in key.enum_keys().filter_map(|name| name.ok()) {
            let Ok(child) = key.open_subkey_with_flags(&child_name, KEY_READ) else {
                continue;
            };
            let full_name = format!("{}\\{}", prefix, child_name);

            if tokens
                .iter()
                .any(|token| child_name.to_lowercase().contains(token.as_str()))
            {
                output.push(SystemTrace {
                    kind: KIND_TASK.to_string(),
                    name: full_name.clone(),
                    detail: crate::i18n::text("计划任务：应用卸载后仍可能被定期拉起", "Scheduled task may relaunch the app after uninstall").to_string(),
                });
            }

            if depth + 1 < MAX_TASK_DEPTH {
                stack.push((child, full_name, depth + 1));
            }
        }
    }
}

// ============================================================================
// 系统痕迹清理（服务 / 驱动 / 计划任务）
// ============================================================================

/// 编码成可放入残留清理列表的路径标识：`viap-trace://<kind>/<name>`
/// 以保留前缀区分真实文件路径，执行清理时按 kind 分派到对应系统接口。
#[cfg(windows)]
pub(crate) const TRACE_PATH_PREFIX: &str = "viap-trace://";

#[cfg(windows)]
pub(crate) fn encode_trace_path(kind: &str, name: &str) -> String {
    format!("{}{}/{}", TRACE_PATH_PREFIX, kind, name)
}

/// 解析痕迹清理标识；返回（kind, name），name 保持原始大小写与路径分隔符
#[cfg(windows)]
pub(crate) fn parse_trace_path(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix(TRACE_PATH_PREFIX)?;
    let (kind, name) = rest.split_once('/')?;
    if name.is_empty() {
        return None;
    }
    let kind = kind.to_ascii_lowercase();
    if !matches!(kind.as_str(), "service" | "driver" | "task") {
        return None;
    }
    Some((kind, name.to_string()))
}

/// 只返回有强证据（服务 ImagePath / 任务内容指向安装目录）的痕迹作为可清理项。
///
/// 仅按名称 token 命中的服务/任务可能是同名无关程序，只保留为提示，不进入清理列表，
/// 避免把系统服务或别的应用的更新任务误删。
#[cfg(windows)]
pub(crate) fn list_cleanable_traces(app_name: &str, install_location: Option<&str>) -> Vec<SystemTrace> {
    let Some(location) = install_location
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.replace('/', "\\"))
    else {
        return Vec::new();
    };
    detect_system_traces(app_name, Some(&location))
        .into_iter()
        .filter(|trace| trace_points_to_install_location(trace, &location))
        .collect()
}

/// 校验痕迹确实指向安装目录（删除前的安全边界，防止前端参数被篡改后误删系统服务）
#[cfg(windows)]
fn trace_points_to_install_location(trace: &SystemTrace, install_location: &str) -> bool {
    let location = normalize_location(install_location);
    if location.is_empty() {
        return false;
    }
    match trace.kind.as_str() {
        KIND_SERVICE | KIND_DRIVER => service_image_path(&trace.name)
            .map(|image| image_points_into_location(&image, &location))
            .unwrap_or(false),
        KIND_TASK => task_definition_contains_location(&trace.name, &location),
        _ => false,
    }
}

#[cfg(windows)]
fn normalize_location(location: &str) -> String {
    location
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

#[cfg(windows)]
fn image_points_into_location(image_path: &str, normalized_location: &str) -> bool {
    if normalized_location.is_empty() {
        return false;
    }
    let normalized_image = normalize_image_path(image_path);
    normalized_image == normalized_location
        || normalized_image.starts_with(&format!("{}\\", normalized_location))
}

#[cfg(windows)]
fn service_image_path(service_name: &str) -> Option<String> {
    // 服务名来自枚举结果，校验不含路径分隔符，避免拼出越界注册表路径
    if service_name.is_empty() || service_name.contains('\\') || service_name.contains('/') {
        return None;
    }
    let services = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SYSTEM\CurrentControlSet\Services", KEY_READ)
        .ok()?;
    let key = services
        .open_subkey_with_flags(service_name, KEY_READ)
        .ok()?;
    let image_path: String = key.get_value("ImagePath").unwrap_or_default();
    if image_path.trim().is_empty() {
        None
    } else {
        Some(image_path)
    }
}

/// 计划任务 XML 文件位置；拒绝 `..` 防止越出任务目录
#[cfg(windows)]
fn task_file_path(task_name: &str) -> Option<std::path::PathBuf> {
    let relative = task_name.trim().trim_start_matches('\\');
    if relative.is_empty()
        || relative
            .split(['\\', '/'])
            .any(|part| part == ".." || part.contains(':'))
    {
        return None;
    }
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let mut path = std::path::PathBuf::from(system_root)
        .join("System32")
        .join("Tasks");
    for segment in relative.split(['\\', '/']).filter(|part| !part.is_empty()) {
        path.push(segment);
    }
    Some(path)
}

#[cfg(windows)]
fn task_definition_contains_location(task_name: &str, normalized_location: &str) -> bool {
    let Some(path) = task_file_path(task_name) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return false;
    };
    // 任务计划文件通常是 UTF-16LE 带 BOM，按纯 UTF-8 读会失败导致任务永远无法验证
    let content = decode_task_text(&bytes);
    content
        .replace('/', "\\")
        .to_lowercase()
        .contains(normalized_location)
}

/// 解码计划任务 XML：支持 UTF-16LE/BE 与 UTF-8（含 BOM）
#[cfg(windows)]
fn decode_task_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn run_tool(program: &str, args: &[&str]) -> Result<(bool, String), String> {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| crate::localized_format!("执行 {} 失败: {}", "Could not run {}: {}", program, error))?;
    let status_ok = output.status.success();
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Ok((status_ok, detail))
}

/// 删除单条系统痕迹（仅限经强证据验证指向安装目录的服务/驱动/计划任务）。
#[cfg(windows)]
pub(crate) fn delete_system_trace(kind: &str, name: &str, install_location: &str) -> Result<(), String> {
    let location = normalize_location(install_location);
    if location.is_empty() {
        return Err(crate::i18n::text(
            "缺少安装目录，无法确认系统痕迹归属，已拒绝删除",
            "Installation folder is missing, so ownership of the system entry cannot be verified. Deletion refused.",
        ).to_string());
    }

    match kind {
        KIND_SERVICE | KIND_DRIVER => {
            let image = service_image_path(name).ok_or_else(|| crate::localized_format!(
                "服务不存在或无法读取: {}", "Service does not exist or cannot be read: {}", name
            ))?;
            if !image_points_into_location(&image, &location) {
                return Err(crate::localized_format!(
                    "服务 {} 的可执行路径不在安装目录内，已拒绝删除",
                    "Service {} does not point into the installation folder. Deletion refused.", name
                ));
            }
            // 先停服务，失败（如已停止）不阻断删除；删除失败时通过一次 UAC 提权重试
            if run_tool("sc.exe", &["stop", name]).map(|(ok, _)| ok).unwrap_or(false) {
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
            match run_tool("sc.exe", &["delete", name]) {
                Ok((true, _)) => {}
                _ => {
                    let script = format!(
                        "& sc.exe stop '{}'; Start-Sleep -Milliseconds 800; & sc.exe delete '{}'",
                        name.replace('\'', "''"),
                        name.replace('\'', "''")
                    );
                    crate::app_manager::uninstaller::spawn_elevated_and_wait(
                        "powershell.exe",
                        &["-NoProfile".to_string(), "-Command".to_string(), script],
                        None,
                    )?;
                }
            }
            // 删除服务键可能是延迟生效（服务控制管理器仍持有句柄时标记为待删除），
            // 短暂轮询确认而不是一次检查就判失败
            for _ in 0..10 {
                if service_image_path(name).is_none() {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(crate::localized_format!(
                "服务 {} 删除后仍存在，请以管理员身份重试",
                "Service {} still exists after deletion. Run Viap as administrator and try again.", name
            ))
        }
        KIND_TASK => {
            if !task_definition_contains_location(name, &location) {
                return Err(crate::localized_format!(
                    "计划任务 {} 的内容不指向安装目录，已拒绝删除",
                    "Scheduled task {} does not reference the installation folder. Deletion refused.", name
                ));
            }
            let task_name = if name.starts_with('\\') {
                name.to_string()
            } else {
                format!("\\{}", name)
            };
            match run_tool("schtasks.exe", &["/Delete", "/TN", &task_name, "/F"]) {
                Ok((true, _)) => {}
                _ => {
                    crate::app_manager::uninstaller::spawn_elevated_and_wait(
                        "schtasks.exe",
                        &["/Delete".to_string(), "/TN".to_string(), task_name.clone(), "/F".to_string()],
                        None,
                    )?;
                }
            }
            if task_file_path(name).map(|path| path.exists()).unwrap_or(false)
                || run_tool("schtasks.exe", &["/Query", "/TN", &task_name]).map(|(ok, _)| ok).unwrap_or(false)
            {
                return Err(crate::localized_format!(
                    "计划任务 {} 删除后仍存在，请以管理员身份重试",
                    "Scheduled task {} still exists after deletion. Run Viap as administrator and try again.", name
                ));
            }
            Ok(())
        }
        _ => Err(crate::i18n::text("不支持的系统痕迹类型", "Unsupported system entry type").to_string()),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn trace_path_round_trips_and_rejects_unknown_kind() {
        let encoded = encode_trace_path("task", r"\Vendor\App Updater");
        assert_eq!(
            parse_trace_path(&encoded),
            Some(("task".to_string(), r"\Vendor\App Updater".to_string()))
        );
        assert_eq!(
            parse_trace_path(&encode_trace_path("service", "AppService")),
            Some(("service".to_string(), "AppService".to_string()))
        );
        assert!(parse_trace_path("viap-trace://command/rm").is_none());
        assert!(parse_trace_path(r"C:\Windows\notepad.exe").is_none());
    }

    #[test]
    fn decode_task_text_handles_utf16le_bom() {
        let text = r#"<Command>C:\Program Files\App\app.exe</Command>"#;
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_task_text(&bytes), text);
        assert_eq!(decode_task_text(br#"<Command>C:\App\run.exe</Command>"#), r#"<Command>C:\App\run.exe</Command>"#);
    }

    #[test]
    fn tokens_drop_generic_and_short_words() {
        let tokens = build_match_tokens("Adobe Acrobat Update Service x64");
        assert!(tokens.contains(&"adobe".to_string()));
        assert!(tokens.contains(&"acrobat".to_string()));
        // 通用词与短词不参与匹配，避免误报一大堆系统项
        assert!(!tokens.contains(&"update".to_string()));
        assert!(!tokens.contains(&"service".to_string()));
        assert!(!tokens.contains(&"x64".to_string()));
    }

    #[test]
    fn matches_by_install_location_even_with_unrelated_name() {
        let tokens = build_match_tokens("Unrelated Name");
        let matched = trace_matches(
            "SomeVendorSvc",
            "Some Vendor Helper",
            Some(r#""C:\Program Files\SomeApp\svc.exe" -k netsvcs"#),
            &tokens,
            Some(r"C:\Program Files\SomeApp"),
        );
        assert!(matched, "可执行文件落在安装目录内时必须命中");
    }

    #[test]
    fn matches_by_name_token_and_ignores_unrelated_services() {
        let tokens = build_match_tokens("Clash Verge");
        assert!(trace_matches(
            "clash_verge_service",
            "Clash Verge Service",
            Some(r"C:\Windows\System32\svchost.exe -k netsvcs"),
            &tokens,
            Some(r"D:\software\other\Clash Verge"),
        ));
        assert!(!trace_matches(
            "WSearch",
            "Windows Search",
            Some(r"C:\Windows\System32\SearchIndexer.exe"),
            &tokens,
            Some(r"D:\software\other\Clash Verge"),
        ));
    }

    #[test]
    fn image_path_normalization_strips_quotes_prefix_and_arguments() {
        assert_eq!(
            normalize_image_path(r#""C:\Program Files\Some App\svc.exe" -k netsvcs"#),
            r"c:\program files\some app\svc.exe"
        );
        assert_eq!(
            normalize_image_path(r"\??\C:\Tools\agent.exe"),
            r"c:\tools\agent.exe"
        );
        // \SystemRoot\ 形式要还原成真实路径，否则永远匹配不上安装目录
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        assert_eq!(
            normalize_image_path(r"\SystemRoot\System32\drivers\foo.sys"),
            format!(r"{}\system32\drivers\foo.sys", system_root.to_lowercase())
        );
    }
}
