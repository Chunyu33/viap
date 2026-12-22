// 目录清理子模块
// 强制删除目录（处理只读属性与部分文件被占用的情况）

use std::fs;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

pub(crate) fn remove_directory_robust(path: &Path) -> Result<(), std::io::Error> {
    match fs::remove_dir_all(path) {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() != std::io::ErrorKind::PermissionDenied => return Err(e),
        Err(_) => {}
    }

    // 因只读文件导致失败：遍历清除只读属性后逐个删除。
    // 尽量删除所有可删文件：单个文件被进程占用（如资源管理器加载的
    // shell extension DLL）不应阻止其余文件清理，残留目录只保留真正
    // 被占用的文件，便于用户稍后手动处理。
    let (first_file_error, first_dir_error) = remove_directory_contents(path);

    // 最终删除根目录；优先用文件失败信息（更具体，能指出被占用项）
    fs::remove_dir(path).map_err(|e| {
        if let Some((failed_file, file_err)) = first_file_error {
            std::io::Error::new(
                file_err.kind(),
                crate::localized_format!("文件删除失败（被占用：{}，原因：{}）；根目录删除失败：{}",
                        "Could not delete locked file {}: {}. Could not remove root folder: {}",
                    failed_file.display(), file_err, e
                ),
            )
        } else if let Some((failed_dir, dir_err)) = first_dir_error {
            std::io::Error::new(
                dir_err.kind(),
                crate::localized_format!("子目录删除失败（目录：{}，原因：{}）；根目录删除失败：{}",
                        "Could not remove subfolder {}: {}. Could not remove root folder: {}",
                    failed_dir.display(), dir_err, e
                ),
            )
        } else {
            e
        }
    })
}

/// 逐个删除目录内容（不删根目录），返回（首个文件失败, 首个目录失败）
///
/// 单独抽出便于单测覆盖：目录联接既不是 is_file() 也不是 is_dir()，
/// 必须按重解析点处理，否则备份目录会因为残留联接而删不掉。
pub(crate) fn remove_directory_contents(
    path: &Path,
) -> (Option<(PathBuf, std::io::Error)>, Option<(PathBuf, std::io::Error)>) {
    let mut first_file_error: Option<(PathBuf, std::io::Error)> = None;
    let mut first_dir_error: Option<(PathBuf, std::io::Error)> = None;

    for entry in WalkDir::new(path).contents_first(true).into_iter().filter_map(|e| e.ok()) {
        let entry_path = entry.path();
        // 清除只读/隐藏/系统属性，否则 remove_file / remove_dir 会失败；
        // 直接作用于路径自身，目录链接清的是链接而不是目标目录
        let _ = crate::utils::set_shell_folder_attributes(entry_path, 0);
        if crate::utils::is_junction(entry_path) {
            // 目录联接：remove_dir 只删链接本身，不会递归删除链接目标
            if let Err(e) = fs::remove_dir(entry_path) {
                if first_dir_error.is_none() {
                    first_dir_error = Some((entry_path.to_path_buf(), e));
                }
            }
        } else if entry_path.is_file() {
            // 文件被进程持有时删除失败：记录第一个失败，继续清理其余文件
            if let Err(e) = fs::remove_file(entry_path) {
                if first_file_error.is_none() {
                    first_file_error = Some((entry_path.to_path_buf(), e));
                }
            }
        } else if entry_path.is_dir() && entry_path != path {
            if let Err(e) = fs::remove_dir(entry_path) {
                // 记录第一个失败的子目录，用于最终错误消息诊断
                if first_dir_error.is_none() {
                    first_dir_error = Some((entry_path.to_path_buf(), e));
                }
            }
        }
    }

    (first_file_error, first_dir_error)
}

/// 收集重启后删除的路径顺序（后序遍历：子项先于父目录）
///
/// MoveFileEx 对目录的重启删除只在目录**已经为空**时才生效（非空目录的注册项会被
/// 系统静默跳过）。因此非空目录不能只登记根目录，必须把剩余文件和子目录按
/// 从深到浅的顺序全部登记，重启时才能逐层清空并最终删掉根目录。
///
/// 目录链接/符号链接只登记链接自身，绝不递归进入链接目标（否则会误删其他位置的数据）。
fn collect_reboot_removal_paths(path: &Path) -> Vec<PathBuf> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if !metadata.is_dir() || crate::utils::is_junction(path) || metadata.file_type().is_symlink() {
        return vec![path.to_path_buf()];
    }

    // WalkDir contents_first 产出后序序列：子文件/子目录总在其父目录之前，
    // 根目录排在最后；不跟随链接。
    let mut paths: Vec<PathBuf> = WalkDir::new(path)
        .contents_first(true)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path().to_path_buf())
        .collect();
    if !paths.iter().any(|item| item == path) {
        paths.push(path.to_path_buf());
    }
    paths
}

/// 将路径标记为重启时自动删除（MoveFileEx + MOVEFILE_DELAY_UNTIL_REBOOT）
///
/// 用于目录清理失败（文件被 explorer 等服务占用）的场景。
/// 文件直接登记即可；非空目录会逐项登记剩余内容（后序），确保重启时真正删干净。
/// 需要管理员权限（写入 Session Manager 的 PendingFileRenameOperations），
/// 任一项登记失败返回 false，调用方降级为用户手动删除提示。
#[cfg(windows)]
pub(crate) fn schedule_remove_on_reboot(path: &Path) -> bool {
    let targets = collect_reboot_removal_paths(path);
    if targets.is_empty() {
        return false;
    }
    let mut all_scheduled = true;
    for target in targets {
        // 只登记仍然存在的项：部分路径可能刚被卸载器/其他进程释放并删除
        if target.symlink_metadata().is_err() {
            continue;
        }
        // 与复制引擎一致：原生 API 需要扩展长度路径，否则深层路径超过 260 字符时静默失败
        let path_wide = crate::utils::to_extended_length_wide(&target);
        let scheduled = unsafe {
            // 目标为 NULL + MOVEFILE_DELAY_UNTIL_REBOOT：重启后删除该项
            windows::Win32::Storage::FileSystem::MoveFileExW(
                windows::core::PCWSTR(path_wide.as_ptr()),
                windows::core::PCWSTR(std::ptr::null()),
                windows::Win32::Storage::FileSystem::MOVEFILE_DELAY_UNTIL_REBOOT,
            )
            .is_ok()
        };
        if !scheduled {
            all_scheduled = false;
            log_warn!(
                "migration",
                "登记重启后删除失败（可能缺少管理员权限）: {}",
                target.display()
            );
        }
    }
    all_scheduled
}

/// 非 Windows 平台回退：无重启删除机制，返回 false
#[cfg(not(windows))]
pub(crate) fn schedule_remove_on_reboot(_path: &Path) -> bool {
    false
}

/// 清理源父目录下遗留的 Viap 迁移备份目录（.viap_migration_backup_*）
///
/// 迁移后备份清理失败（文件被占用）会遗留多余副本；还原成功后源目录已恢复，
/// 此时残留备份是多余数据，一并尝试清理。仍被占用的文件标记为重启后删除。
///
/// 安全保护（两级）：
/// 1. 跳过当前进程正在进行的迁移备份（备份名含创建进程 pid）；
/// 2. 删除前校验备份名中记录的源目录确实已经存在（真实目录或链接）——
///    源目录缺失说明这份备份可能是中断迁移留下的唯一数据副本，删除即数据丢失，
///    必须保留并留下日志让人工确认。
pub(crate) fn cleanup_leftover_backups(parent: &Path) {
    let current_pid = std::process::id();
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(".viap_migration_backup_") {
            continue;
        }
        let Some((source_name, owner_pid)) = parse_backup_entry_name(name) else {
            // 旧版本产生的备份名不含源目录名，无法判断对应源目录是否已还原。
            // 这类备份可能是中断迁移留下的唯一数据副本，一律保留，只提示位置。
            log_warn!(
                "migration",
                "跳过无法识别归属的历史备份目录（可能包含唯一数据副本，请人工确认后手动删除）: {}",
                entry.path().display()
            );
            continue;
        };
        // 跳过本进程正在进行的迁移备份，避免与并发迁移任务互相干扰
        if owner_pid == current_pid {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        // 删除前最后确认：对应源目录必须已经回来。is_junction 覆盖
        // “迁移成功但备份清理失败”的场景（源目录此刻是指向目标盘的链接）。
        let source_path = parent.join(source_name);
        if !source_path.exists() && !crate::utils::is_junction(&source_path) {
            log_warn!(
                "migration",
                "保留孤儿迁移备份（源目录 {} 不存在，备份可能是唯一数据副本）: {}",
                source_path.display(),
                path.display()
            );
            continue;
        }
        match remove_directory_robust(&path) {
            Ok(_) => {
                log_warn!("migration", "已清理历史残留备份: {}", path.display());
            }
            Err(e) => {
                log_warn!("migration", "清理残留备份失败 {}: {}", path.display(), e);
                // 被占用文件重启后自动删除，避免残留目录长期占用空间
                if schedule_remove_on_reboot(&path) {
                    log_warn!("migration", "已安排残留备份重启后删除: {}", path.display());
                }
            }
        }
    }
}

/// 解析备份目录名，返回（源目录名，创建者 pid）
///
/// 新格式：`.viap_migration_backup_<源目录名>_<pid>_<时间戳>_<序号>`。
/// 源目录名本身可能包含下划线甚至纯数字段，因此从右侧取三个纯数字段
/// （序号/时间戳/pid）作为元数据，其余部分整体作为源目录名。
/// 旧格式（无源目录名段）解析不出四段，返回 None，由调用方保守处理。
fn parse_backup_entry_name(name: &str) -> Option<(&str, u32)> {
    let rest = name.strip_prefix(".viap_migration_backup_")?;
    let (rest, attempt) = rest.rsplit_once('_')?;
    if attempt.parse::<u64>().is_err() {
        return None;
    }
    let (rest, timestamp) = rest.rsplit_once('_')?;
    if timestamp.parse::<u64>().is_err() {
        return None;
    }
    let (source_name, pid) = rest.rsplit_once('_')?;
    let pid = pid.parse::<u32>().ok()?;
    if source_name.is_empty() {
        return None;
    }
    Some((source_name, pid))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// 备份目录里含目录联接时，降级删除路径也必须能清干净
    /// （联接既不是 is_file() 也不是 is_dir()，早前会被整个跳过）
    #[test]
    fn contents_removal_handles_directory_links() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-cleanup-{suffix}"));
        let backup = root.join("backup");
        let external = root.join("external");
        std::fs::create_dir_all(backup.join("nested")).expect("创建备份目录失败");
        std::fs::create_dir_all(&external).expect("创建外部目录失败");
        std::fs::write(backup.join("nested").join("a.bin"), b"a").expect("写入文件失败");
        std::fs::write(external.join("keep.bin"), b"keep").expect("写入外部文件失败");
        junction::create(&external, &backup.join("inner-link")).expect("创建目录联接失败");

        let (file_error, dir_error) = remove_directory_contents(&backup);
        assert!(dir_error.is_none(), "目录联接必须能被删除: {:?}", dir_error.map(|(p, e)| (p, e.to_string())));
        assert!(file_error.is_none());

        remove_directory_robust(&backup).expect("删除备份目录失败");
        assert!(!crate::utils::is_junction(&backup.join("inner-link")));
        // 联接指向的外部数据不能被误删
        assert!(external.join("keep.bin").is_file());

        std::fs::remove_dir_all(&root).ok();
    }

    /// 备份名解析：源目录名含下划线/纯数字段时仍能正确拆出元数据（P0-2）
    #[test]
    fn backup_entry_name_parses_source_name_with_underscores() {
        // 源目录名含下划线与纯数字段，必须整体保留，不能按 '_' 简单分段
        let (source, pid) =
            parse_backup_entry_name(".viap_migration_backup_app_data_2024_99502_1730000000000_0")
                .expect("应能解析新格式备份名");
        assert_eq!(source, "app_data_2024");
        assert_eq!(pid, 99502);

        // 旧格式（无源目录名段）：解析失败，调用方必须保守跳过而不是删除
        assert!(parse_backup_entry_name(".viap_migration_backup_99502_1730000000000_0").is_none());
        // 字段残缺或非数字：同样视为无法识别归属
        assert!(parse_backup_entry_name(".viap_migration_backup_app").is_none());
        assert!(
            parse_backup_entry_name(".viap_migration_backup_app_x_y_0").is_none(),
            "pid 段非数字时必须拒绝"
        );
    }

    /// 重启删除目录必须后序展开全部子项（父目录在子项之后，根目录最后），
    /// 且不能递归登记目录链接指向的外部目标
    #[test]
    fn reboot_removal_expands_children_before_parents_and_skips_link_targets() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-reboot-order-{suffix}"));
        let tree = root.join("tree");
        let external = root.join("external");
        std::fs::create_dir_all(tree.join("sub")).expect("创建测试目录失败");
        std::fs::create_dir_all(&external).expect("创建外部目录失败");
        std::fs::write(tree.join("a.bin"), b"a").expect("写入文件失败");
        std::fs::write(tree.join("sub").join("b.bin"), b"b").expect("写入文件失败");
        std::fs::write(external.join("keep.bin"), b"keep").expect("写入外部文件失败");
        junction::create(&external, &tree.join("link")).expect("创建目录联接失败");

        let ordered = collect_reboot_removal_paths(&tree);
        let position = |path: &Path| {
            ordered
                .iter()
                .position(|item| item == path)
                .unwrap_or_else(|| panic!("缺少待删除路径: {}", path.display()))
        };
        assert_eq!(ordered.last().map(PathBuf::as_path), Some(tree.as_path()), "根目录必须最后删除");
        assert!(position(&tree.join("sub").join("b.bin")) < position(&tree.join("sub")), "子文件必须先于子目录");
        assert!(position(&tree.join("sub")) < position(&tree), "子目录必须先于根目录");
        assert!(position(&tree.join("a.bin")) < position(&tree));
        assert!(
            !ordered.iter().any(|path| path.starts_with(&external)),
            "不能登记目录链接指向的外部目标"
        );

        // 目录链接本身只登记链接路径，不展开目标
        let link_only = collect_reboot_removal_paths(&tree.join("link"));
        assert_eq!(link_only, vec![tree.join("link")]);

        std::fs::remove_dir(tree.join("link")).ok();
        std::fs::remove_dir_all(&root).ok();
    }
}