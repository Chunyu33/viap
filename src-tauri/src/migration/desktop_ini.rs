// 目录链接的本地化显示名映射（desktop.ini）
//
// 资源管理器只对真实目录应用其根部的 desktop.ini（且目录需带只读属性）；
// 可见的目录链接始终按链接自身的物理名显示（Desktop / Downloads），
// 不会读取链接目标里的 desktop.ini。这是迁移用户文件夹后中文名变英文的根因。
//
// 解决办法是改链接父目录的 desktop.ini：在 [LocalizedFileNames] 里登记
// 「物理目录名=本地化名称表达式」，资源管理器枚举父目录和按路径查询显示名
// 都会采用它；父目录需要带只读属性，desktop.ini 保持隐藏+系统属性。

use std::fs;
use std::path::Path;

/// 从目录根部的 desktop.ini 读取 [.ShellClassInfo] 下的 LocalizedResourceName
pub(crate) fn localized_resource_name(folder: &Path) -> Option<String> {
    let bytes = fs::read(folder.join("desktop.ini")).ok()?;
    let (text, _) = decode_ini(&bytes);
    let mut in_shell_class_info = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let section = trimmed[1..trimmed.len() - 1].trim();
            in_shell_class_info = section.eq_ignore_ascii_case(".ShellClassInfo");
            continue;
        }
        if !in_shell_class_info {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            if key.trim().eq_ignore_ascii_case("LocalizedResourceName") {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// 为迁移后的目录链接在父目录 desktop.ini 登记本地化显示名。
///
/// 返回是否修改了父目录的 desktop.ini；目标目录根部没有配置本地化名称时
/// 不做任何改动并返回 false。
pub(crate) fn register_localized_link_name(link: &Path) -> Result<bool, String> {
    let Some(localized_name) = localized_resource_name(link) else {
        return Ok(false);
    };
    let parent = link.parent().ok_or_else(|| {
        crate::localized_format!("目录链接缺少父目录: {}",
            "Directory link has no parent folder: {}", link.display())
    })?;
    // 盘符/共享根目录不写 desktop.ini，避免改动系统级目录的只读属性
    if parent.parent().is_none() {
        return Ok(false);
    }
    let child_name = link.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
        crate::localized_format!("无法读取目录链接名称: {}",
            "Could not read the directory link name: {}", link.display())
    })?;

    let changed = update_localized_file_names(parent, child_name, Some(&localized_name))?;
    prepare_parent_folder_desktop_ini(parent)?;
    Ok(changed)
}

/// 还原为真实目录后移除父目录 desktop.ini 中对应的映射；没有映射时不做改动。
pub(crate) fn unregister_localized_link_name(folder: &Path) -> Result<bool, String> {
    let Some(parent) = folder.parent() else {
        return Ok(false);
    };
    if parent.parent().is_none() {
        return Ok(false);
    }
    let Some(child_name) = folder.file_name().and_then(|name| name.to_str()) else {
        return Ok(false);
    };
    update_localized_file_names(parent, child_name, None)
}

/// 父目录 desktop.ini 的生效条件：父目录带只读属性，desktop.ini 隐藏+系统
fn prepare_parent_folder_desktop_ini(parent: &Path) -> Result<(), String> {
    let parent_attributes = crate::utils::shell_folder_attributes(parent);
    if parent_attributes & crate::utils::FILE_ATTRIBUTE_READONLY == 0 {
        crate::utils::set_shell_folder_attributes(
            parent,
            parent_attributes | crate::utils::FILE_ATTRIBUTE_READONLY,
        )
        .map_err(|e| crate::localized_format!("设置父目录只读属性失败 {}: {}",
            "Could not set the ReadOnly attribute on the parent folder {}: {}", parent.display(), e))?;
    }
    let ini_path = parent.join("desktop.ini");
    if ini_path.is_file() {
        let attributes = crate::utils::shell_folder_attributes(&ini_path);
        let desired = attributes | crate::utils::DESKTOP_INI_ATTRIBUTES;
        if attributes != desired {
            crate::utils::set_shell_folder_attributes(&ini_path, desired)
                .map_err(|e| crate::localized_format!("设置 desktop.ini 属性失败 {}: {}",
                    "Could not set attributes on desktop.ini {}: {}", ini_path.display(), e))?;
        }
    }
    Ok(())
}

/// 修改父目录 desktop.ini 的 [LocalizedFileNames]：`child_name=value`。
/// `value` 为 None 表示删除该条映射。返回内容是否发生变化。
fn update_localized_file_names(
    parent: &Path,
    child_name: &str,
    value: Option<&str>,
) -> Result<bool, String> {
    let ini_path = parent.join("desktop.ini");
    let (original, encoding) = match fs::read(&ini_path) {
        Ok(bytes) => decode_ini(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let Some(value) = value else {
                return Ok(false);
            };
            // 新建文件用 UTF-16LE 带 BOM，与系统生成的 desktop.ini 编码一致
            let content = format!("[LocalizedFileNames]\r\n{child_name}={value}\r\n");
            fs::write(&ini_path, encode_ini(&content, DesktopIniEncoding::Utf16Le)).map_err(|e| {
                crate::localized_format!("写入 desktop.ini 失败 {}: {}",
                    "Could not write desktop.ini {}: {}", ini_path.display(), e)
            })?;
            return Ok(true);
        }
        Err(error) => {
            return Err(crate::localized_format!("读取 desktop.ini 失败 {}: {}",
                "Could not read desktop.ini {}: {}", ini_path.display(), error));
        }
    };

    let updated = edit_localized_file_names(&original, child_name, value);
    if updated == original {
        return Ok(false);
    }
    fs::write(&ini_path, encode_ini(&updated, encoding)).map_err(|e| {
        crate::localized_format!("写入 desktop.ini 失败 {}: {}",
            "Could not write desktop.ini {}: {}", ini_path.display(), e)
    })?;
    Ok(true)
}

/// 文本级编辑 [LocalizedFileNames] 段：只增改/删除目标条目，保留其他内容与换行风格
fn edit_localized_file_names(content: &str, child_name: &str, value: Option<&str>) -> String {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else if content.contains('\n') {
        "\n"
    } else {
        "\r\n"
    };
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();

    let section = find_section(&lines, "localizedfilenames");
    let mut changed = false;
    match (section, value) {
        (Some((start, end)), Some(new_value)) => {
            let entry = (start + 1..end).find(|&index| {
                line_key(&lines[index])
                    .map(|key| key.eq_ignore_ascii_case(child_name))
                    .unwrap_or(false)
            });
            match entry {
                Some(index) => {
                    // 保留原键名大小写，只更新等号右侧的本地化名称
                    let key = lines[index]
                        .split_once('=')
                        .map(|(key, _)| key.trim())
                        .unwrap_or(child_name);
                    let replacement = format!("{key}={new_value}");
                    if lines[index] != replacement {
                        lines[index] = replacement;
                        changed = true;
                    }
                }
                None => {
                    // 插到段内最后一个非空行之后，不破坏段尾空行分隔
                    let mut insert_at = end;
                    while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
                        insert_at -= 1;
                    }
                    lines.insert(insert_at, format!("{child_name}={new_value}"));
                    changed = true;
                }
            }
        }
        (Some((start, end)), None) => {
            if let Some(index) = (start + 1..end).find(|&index| {
                line_key(&lines[index])
                    .map(|key| key.eq_ignore_ascii_case(child_name))
                    .unwrap_or(false)
            }) {
                lines.remove(index);
                changed = true;
            }
        }
        (None, Some(new_value)) => {
            if !lines.is_empty() && !lines.last().map(|line| line.trim().is_empty()).unwrap_or(false) {
                lines.push(String::new());
            }
            lines.push("[LocalizedFileNames]".to_string());
            lines.push(format!("{child_name}={new_value}"));
            changed = true;
        }
        (None, None) => {}
    }
    if !changed {
        return content.to_string();
    }
    let mut result = lines.join(newline);
    if trailing_newline || value.is_some() {
        result.push_str(newline);
    }
    result
}

/// 找到指定 INI 段的起止行号（start 为段标题行，end 为段后一行）
fn find_section(lines: &[String], target_lower: &str) -> Option<(usize, usize)> {
    let start = lines
        .iter()
        .position(|line| section_name(line).as_deref() == Some(target_lower))?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| section_name(line).is_some())
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());
    Some((start, end))
}

fn section_name(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        Some(trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase())
    } else {
        None
    }
}

fn line_key(line: &str) -> Option<&str> {
    line.split_once('=').map(|(key, _)| key.trim())
}

/// desktop.ini 可能来自系统（UTF-16LE）或用户手改（UTF-8/ANSI），按原编码读写
#[derive(Clone, Copy)]
enum DesktopIniEncoding {
    Utf16Le,
    Utf16Be,
    Utf8,
    Utf8Bom,
    Ansi,
}

/// 测试辅助：按文件自身编码解出 desktop.ini 文本
#[cfg(test)]
pub(crate) fn decode_ini_text(bytes: &[u8]) -> String {
    decode_ini(bytes).0
}

fn decode_ini(bytes: &[u8]) -> (String, DesktopIniEncoding) {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return (decode_utf16(rest, true), DesktopIniEncoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return (decode_utf16(rest, false), DesktopIniEncoding::Utf16Be);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(rest).into_owned(), DesktopIniEncoding::Utf8Bom);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), DesktopIniEncoding::Utf8),
        Err(_) => (decode_ansi(bytes), DesktopIniEncoding::Ansi),
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// 非 UTF-8 的旧式 desktop.ini 按系统 ANSI 代码页解码，避免改写时损坏已有中文
fn decode_ansi(bytes: &[u8]) -> String {
    let mut buffer = vec![0u16; bytes.len()];
    let len = unsafe {
        windows::Win32::Globalization::MultiByteToWideChar(
            windows::Win32::Globalization::CP_ACP,
            windows::Win32::Globalization::MB_PRECOMPOSED,
            bytes,
            Some(&mut buffer),
        )
    };
    if len <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&buffer[..len as usize])
}

fn encode_ini(text: &str, encoding: DesktopIniEncoding) -> Vec<u8> {
    match encoding {
        DesktopIniEncoding::Utf16Le => encode_utf16(text, true),
        DesktopIniEncoding::Utf16Be => encode_utf16(text, false),
        DesktopIniEncoding::Utf8 => text.as_bytes().to_vec(),
        DesktopIniEncoding::Utf8Bom => {
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(text.as_bytes());
            bytes
        }
        // ANSI 文件改写后保存为 UTF-16LE：内容不丢失且系统能正常识别
        DesktopIniEncoding::Ansi => encode_utf16(text, true),
    }
}

fn encode_utf16(text: &str, little_endian: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    if little_endian {
        bytes.extend_from_slice(&[0xFF, 0xFE]);
    } else {
        bytes.extend_from_slice(&[0xFE, 0xFF]);
    }
    for unit in text.encode_utf16() {
        if little_endian {
            bytes.extend_from_slice(&unit.to_le_bytes());
        } else {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
    }
    bytes
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 每个测试使用独立的临时父目录，避免并行测试互相干扰
    fn unique_root(tag: &str) -> PathBuf {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-desktop-ini-{tag}-{suffix}"));
        fs::create_dir_all(&root).expect("创建测试根目录失败");
        root
    }

    /// 写入系统风格的 desktop.ini（UTF-16LE + 隐藏/系统属性）
    fn write_system_desktop_ini(folder: &Path, content: &str) {
        let path = folder.join("desktop.ini");
        fs::write(&path, encode_ini(content, DesktopIniEncoding::Utf16Le)).expect("写入 desktop.ini 失败");
        crate::utils::set_shell_folder_attributes(&path, crate::utils::DESKTOP_INI_ATTRIBUTES)
            .expect("设置 desktop.ini 属性失败");
    }

    /// 查询 Shell 对路径的显示名（快捷访问、外壳链接解析路径时使用同一套命名逻辑）
    fn shell_display_name(path: &Path) -> String {
        use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
        use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_DISPLAYNAME};
        let text = path.to_string_lossy().replace('/', "\\");
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut info = SHFILEINFOW::default();
        let ok = unsafe {
            SHGetFileInfoW(
                windows::core::PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_DISPLAYNAME,
            )
        };
        if ok == 0 {
            return String::new();
        }
        let len = info.szDisplayName.iter().position(|&c| c == 0).unwrap_or(info.szDisplayName.len());
        String::from_utf16_lossy(&info.szDisplayName[..len])
    }

    fn cleanup(root: &Path, extra_paths: &[&Path]) {
        for path in extra_paths {
            let _ = crate::utils::set_shell_folder_attributes(path, 0);
        }
        let _ = crate::utils::set_shell_folder_attributes(root, 0);
        let ini = root.join("desktop.ini");
        let _ = crate::utils::set_shell_folder_attributes(&ini, 0);
        let _ = fs::remove_dir_all(root);
    }

    /// 登记映射时保留父目录 desktop.ini 的其他段与条目，重复登记幂等，还原后能移除
    #[test]
    fn registers_mapping_preserving_existing_desktop_ini() {
        let root = unique_root("preserve");
        let target = root.join("migrated");
        let link = root.join("Desktop");
        fs::create_dir_all(&target).expect("创建目标目录失败");
        write_system_desktop_ini(&target, "[.ShellClassInfo]\r\nLocalizedResourceName=ViaP测试名\r\n");
        junction::create(&target, &link).expect("创建目录联接失败");

        // 父目录已有用户内容：其他映射和自定义段都不能被覆盖
        let parent_ini = "[.ShellClassInfo]\r\nLocalizedResourceName=父目录\r\n\r\n\
            [LocalizedFileNames]\r\nOther=另一个名字\r\n\r\n[CustomSection]\r\nKeep=1\r\n";
        fs::write(root.join("desktop.ini"), parent_ini).expect("写入父目录 desktop.ini 失败");

        assert_eq!(localized_resource_name(&link).as_deref(), Some("ViaP测试名"));
        assert!(register_localized_link_name(&link).expect("登记失败"));
        assert_ne!(crate::utils::shell_folder_attributes(&root) & 1, 0, "父目录应带只读属性");
        let ini_path = root.join("desktop.ini");
        let attributes = crate::utils::shell_folder_attributes(&ini_path);
        assert_ne!(attributes & crate::utils::DESKTOP_INI_ATTRIBUTES, 0);
        let (text, _) = decode_ini(&fs::read(&ini_path).expect("读取 desktop.ini 失败"));
        assert!(text.contains("Other=另一个名字"), "既有映射被覆盖: {text}");
        assert!(text.contains("[CustomSection]\r\nKeep=1"), "其他段被破坏: {text}");
        assert!(text.contains("Desktop=ViaP测试名"), "未写入目标映射: {text}");

        // 幂等：内容一致时不再报告修改
        assert!(!register_localized_link_name(&link).expect("重复登记失败"));

        assert!(unregister_localized_link_name(&link).expect("移除映射失败"));
        let (text, _) = decode_ini(&fs::read(&ini_path).expect("读取 desktop.ini 失败"));
        assert!(!text.contains("Desktop="), "映射未移除: {text}");
        assert!(text.contains("Other=另一个名字"), "移除时误删其他映射: {text}");
        assert!(!unregister_localized_link_name(&link).expect("重复移除失败"));

        crate::utils::set_shell_folder_attributes(&link, 0).ok();
        fs::remove_dir(&link).expect("删除链接失败");
        cleanup(&root, &[&target, &target.join("desktop.ini")]);
    }

    /// Shell 契约验证：可见的目录链接默认显示物理名；登记父目录映射后显示本地化名称
    #[test]
    fn shell_resolves_junction_name_through_parent_mapping() {
        let root = unique_root("shell");
        let target = root.join("migrated");
        let link = root.join("Desktop");
        fs::create_dir_all(&target).expect("创建目标目录失败");
        write_system_desktop_ini(&target, "[.ShellClassInfo]\r\nLocalizedResourceName=ViaP桌面\r\n");
        crate::utils::set_shell_folder_attributes(&target, crate::utils::FILE_ATTRIBUTE_READONLY)
            .expect("设置目标只读失败");
        junction::create(&target, &link).expect("创建目录联接失败");

        // 真实目标目录读取自己的 desktop.ini 显示本地化名称
        assert_eq!(shell_display_name(&target), "ViaP桌面");
        // 可见链接不会读取目标 desktop.ini，仍显示物理名
        assert_eq!(shell_display_name(&link), "Desktop");

        // 父目录登记映射后，按路径查询链接也得到本地化名称（快捷访问/地址栏同源）
        assert!(register_localized_link_name(&link).expect("登记失败"));
        assert_eq!(shell_display_name(&link), "ViaP桌面");

        crate::utils::set_shell_folder_attributes(&link, 0).ok();
        fs::remove_dir(&link).expect("删除链接失败");
        cleanup(&root, &[&target, &target.join("desktop.ini")]);
    }

    /// 目标没有本地化名称时不应改动父目录 desktop.ini
    #[test]
    fn skips_registration_without_localized_name() {
        let root = unique_root("skip");
        let target = root.join("migrated");
        let link = root.join("Desktop");
        fs::create_dir_all(&target).expect("创建目标目录失败");
        junction::create(&target, &link).expect("创建目录联接失败");

        assert!(!register_localized_link_name(&link).expect("检查失败"));
        assert!(!root.join("desktop.ini").exists(), "不应凭空创建父目录 desktop.ini");

        fs::remove_dir(&link).expect("删除链接失败");
        cleanup(&root, &[&target]);
    }
}
