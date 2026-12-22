// 用户文件夹显示名属性修复
//
// 资源管理器显示「桌面」「下载」等本地化名称依赖目录根部的 desktop.ini，
// 且目录自身必须带只读属性（Windows 10/11 实测只读即可，隐藏/系统位随源目录保留）。
// 旧版本跨盘迁移用 create_dir_all 建目标目录、用 junction 建原路径链接，
// 两处都没有保留/同步该属性，导致迁移后显示成物理名 Desktop/Downloads。
// 这里在启动时对已知用户文件夹做幂等修复，覆盖已经迁移过的用户。

use std::path::{Path, PathBuf};

/// 只读属性位：desktop.ini 生效所需的目录属性
const FILE_ATTRIBUTE_READONLY: u32 = 0x1;

/// 幂等修复单个用户文件夹的显示名属性，返回是否做了修改。
///
/// - 普通目录（未迁移或已恢复）：根目录有 desktop.ini 时补只读属性
/// - 目录链接（迁移后）：目标根目录与链接自身都要带只读属性，
///   资源管理器枚举原路径时检查的是链接自身
pub(crate) fn repair_folder_display_attributes(path: &Path) -> Result<bool, String> {
    if !path.is_dir() {
        return Ok(false);
    }
    // path.join 会跟随链接：链接目标根部没有 desktop.ini 时无需处理
    if !path.join("desktop.ini").is_file() {
        return Ok(false);
    }

    if crate::utils::is_junction(path) {
        let Some(target) = crate::utils::get_junction_target(path) else {
            return Ok(false);
        };
        let target = PathBuf::from(target);
        if !target.is_dir() {
            return Ok(false);
        }
        // 目标根目录需要只读属性，目标位置才会读取 desktop.ini 显示本地化名称
        let mut changed = ensure_readonly(&target)?;
        // 可见的目录链接不会读取目标 desktop.ini，必须在父目录 desktop.ini
        // 登记本地化名称，原路径的显示名才能从 Desktop 恢复成「桌面」
        changed |= crate::migration::register_localized_link_name(path)?;
        return Ok(changed);
    }

    ensure_readonly(path)
}

/// 若路径缺少只读属性则补上，返回是否修改
fn ensure_readonly(path: &Path) -> Result<bool, String> {
    let current = crate::utils::shell_folder_attributes(path);
    if current & FILE_ATTRIBUTE_READONLY != 0 {
        return Ok(false);
    }
    crate::utils::set_shell_folder_attributes(path, current | FILE_ATTRIBUTE_READONLY)
        .map_err(|e| crate::localized_format!("设置目录只读属性失败 {}: {}",
            "Could not set the ReadOnly attribute on {}: {}", path.display(), e))?;
    Ok(true)
}

/// 启动时修复 Windows 已知用户文件夹的显示名属性，返回本次修复的目录数。
///
/// 每次启动执行且天然幂等：属性已正确时只做几次 stat，不再写盘；
/// 覆盖旧版本已经迁移过的目录，不需要用户重新迁移。
#[cfg(windows)]
pub(crate) fn repair_user_folder_display_attributes() -> u32 {
    let known_folders = [
        dirs::desktop_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
        dirs::picture_dir(),
        dirs::video_dir(),
    ];
    let mut repaired = 0;
    for folder in known_folders.into_iter().flatten() {
        match repair_folder_display_attributes(&folder) {
            Ok(true) => repaired += 1,
            Ok(false) => {}
            Err(e) => log_warn!("migration", "修复用户文件夹显示属性失败 {}: {}", folder.display(), e),
        }
    }
    repaired
}

/// 非 Windows 平台没有桌面目录属性，不做处理
#[cfg(not(windows))]
pub(crate) fn repair_user_folder_display_attributes() -> u32 {
    0
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;

    /// 每个测试使用独立的临时根目录，避免并行测试互相干扰
    fn unique_root(tag: &str) -> PathBuf {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-shell-attrs-{tag}-{suffix}"));
        fs::create_dir_all(&root).expect("创建测试根目录失败");
        root
    }

    fn write_desktop_ini(folder: &Path) {
        fs::write(
            folder.join("desktop.ini"),
            "[.ShellClassInfo]\nLocalizedResourceName=@%SystemRoot%\\system32\\shell32.dll,-21769\n",
        )
        .expect("写入 desktop.ini 失败");
    }

    /// 清掉测试目录上的只读/隐藏/系统属性后递归删除，避免清理失败
    fn cleanup(root: &Path, paths: &[&Path]) {
        let _ = crate::utils::set_shell_folder_attributes(root, 0);
        let root_ini = root.join("desktop.ini");
        if root_ini.is_file() {
            let _ = crate::utils::set_shell_folder_attributes(&root_ini, 0);
        }
        for path in paths {
            let _ = crate::utils::set_shell_folder_attributes(path, 0);
        }
        let _ = fs::remove_dir_all(root);
    }

    /// 普通目录（例如旧版本已恢复回原位的 Desktop）缺只读属性时补上，第二次调用无改动
    #[test]
    fn repairs_plain_folder_and_is_idempotent() {
        let root = unique_root("plain");
        let folder = root.join("Desktop");
        fs::create_dir_all(&folder).expect("创建目录失败");
        write_desktop_ini(&folder);

        assert!(repair_folder_display_attributes(&folder).expect("修复失败"));
        assert_ne!(crate::utils::shell_folder_attributes(&folder) & 0x1, 0);
        assert!(!repair_folder_display_attributes(&folder).expect("重复修复失败"), "第二次不应再修改");

        cleanup(&root, &[&folder]);
    }

    /// 迁移后的目录链接：目标根补只读属性，并在父目录 desktop.ini 登记本地化名称
    #[test]
    fn repairs_junction_target_and_parent_mapping() {
        let root = unique_root("junction");
        let target = root.join("migrated");
        let link = root.join("Desktop");
        fs::create_dir_all(&target).expect("创建目标目录失败");
        write_desktop_ini(&target);
        junction::create(&target, &link).expect("创建目录联接失败");

        assert!(repair_folder_display_attributes(&link).expect("修复失败"));
        assert_ne!(crate::utils::shell_folder_attributes(&target) & 0x1, 0, "目标根缺只读属性");
        let parent_ini = root.join("desktop.ini");
        assert!(parent_ini.is_file(), "父目录应生成 desktop.ini 名称映射");
        let text = super::super::desktop_ini::decode_ini_text(
            &fs::read(&parent_ini).expect("读取 desktop.ini 失败"),
        );
        assert!(
            text.contains("Desktop=@%SystemRoot%\\system32\\shell32.dll,-21769"),
            "父目录映射内容不正确: {text}"
        );
        assert_ne!(crate::utils::shell_folder_attributes(&root) & 0x1, 0, "父目录应带只读属性");
        assert!(!repair_folder_display_attributes(&link).expect("重复修复失败"), "第二次不应再修改");

        fs::remove_dir(&link).expect("删除链接失败");
        cleanup(&root, &[&target, &target.join("desktop.ini")]);
    }

    /// 没有 desktop.ini 的普通目录/链接不应被加上只读属性
    #[test]
    fn skips_folder_without_desktop_ini() {
        let root = unique_root("plain-no-ini");
        let folder = root.join("normal");
        fs::create_dir_all(&folder).expect("创建目录失败");
        assert!(!repair_folder_display_attributes(&folder).expect("检查失败"));
        assert_eq!(crate::utils::shell_folder_attributes(&folder), 0);

        let target = root.join("target");
        let link = root.join("link");
        fs::create_dir_all(&target).expect("创建目标目录失败");
        junction::create(&target, &link).expect("创建目录联接失败");
        assert!(!repair_folder_display_attributes(&link).expect("检查失败"));
        assert_eq!(crate::utils::shell_folder_attributes(&link), 0);
        assert_eq!(crate::utils::shell_folder_attributes(&target), 0);

        fs::remove_dir(&link).expect("删除链接失败");
        cleanup(&root, &[&folder, &target]);
    }
}
