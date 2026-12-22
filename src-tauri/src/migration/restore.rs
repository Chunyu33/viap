// 目录恢复子模块
// 将已迁移目录从目标位置恢复到原路径（还原流程）

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::migration::cleanup::{cleanup_leftover_backups, remove_directory_robust};
use crate::migration::copy_engine::{build_copy_plan, copy_dir};
use crate::migration::links::rollback_restore_link;
use crate::migration::{emit_progress, format_bytes};

pub(crate) struct RestoreDirectoryResult {
    /// 已恢复到原路径的字节数，用于成功提示或后续日志。
    pub(crate) restored_size: u64,
    /// 目标副本清理失败时不影响数据完整性，但需要提示调用方。
    pub(crate) cleanup_warning: Option<String>,
}

pub(crate) fn restore_directory_with_progress(
    original_path: &Path,
    target_path: &Path,
    task_id: &str,
    app_handle: &tauri::AppHandle,
    // 仅应用恢复需要补沙箱读取权限；用户文件夹恢复时传 false，避免权限扩散
    apply_app_container_acl: bool,
) -> Result<RestoreDirectoryResult, String> {
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let reporter = |step: &str, percent: f64, message: &str, copied: u64, total: u64| {
        emit_progress(app_handle, task_id, percent, step, message, copied, total);
    };
    let restore_plan = build_copy_plan(target_path, original_path, &cancel_flag, &reporter)?;
    let total_size = restore_plan.total_size;

    let original_parent = original_path
        .parent()
        .ok_or(crate::i18n::text("无法获取原路径的父目录", "Could not determine the parent of the original path"))?;
    crate::utils::check_disk_space_for_restore(original_parent, total_size)?;

    emit_progress(app_handle, task_id, 9.0, "linking", crate::i18n::text("正在移除原目录链接...", "Removing the directory link..."), 0, total_size);
    if crate::utils::is_junction(original_path) {
        // 用户文件夹迁移后的链接带只读属性，统一走会先清属性的删除入口
        crate::migration::remove_directory_link(original_path)?;
    } else if original_path.exists() {
        return Err(crate::localized_format!("原路径 {} 已存在且不是目录链接，拒绝恢复以保护数据。",
                "Original path {} already exists as an ordinary folder. Restore stopped to protect its contents.",
            original_path.display()
        ));
    }

    // Junction 已删、原目录还没建成功：必须回滚重建链接，否则记录仍是 active
    // 而原路径悬空，应用立即可用性被破坏，后续 ghost 清理还会把记录标成失效清掉。
    // rollback_restore_link 在原路径缺失时会重建指向目标盘的链接，数据立即可用。
    if let Err(e) = fs::create_dir_all(original_path) {
        let rollback = rollback_restore_link(original_path, target_path);
        return Err(crate::localized_format!("创建原路径目录失败 {}: {}\n{}",
                "Could not create the original folder {}: {}\n{}",
            original_path.display(),
            e,
            rollback
        ));
    }

    if let Err(e) = copy_dir(restore_plan, &cancel_flag, &reporter) {
        let rollback = rollback_restore_link(original_path, target_path);
        return Err(crate::localized_format!("恢复复制失败：{}\n{}",
            "Could not copy files during restore: {}\n{}", e, rollback));
    }

    emit_progress(app_handle, task_id, 90.0, "verifying", crate::i18n::text("正在校验恢复完整性...", "Verifying restored files..."), total_size, total_size);
    let restored_size = crate::utils::get_dir_size_safe(original_path);
    let tolerance = (total_size as f64 * 0.01) as u64 + 1024 * 1024;
    if (restored_size as i64 - total_size as i64).abs() > tolerance as i64 {
        let rollback = rollback_restore_link(original_path, target_path);
        return Err(crate::localized_format!("恢复完整性校验失败：预期 {}，实际 {}。\n{}",
                "Restored files failed verification. Expected {}, found {}.\n{}",
            format_bytes(total_size),
            format_bytes(restored_size),
            rollback
        ));
    }

    // 恢复同样走文件复制：若原安装位置本来就在非系统盘（首次安装就没进 C 盘），
    // 复制出来的目录同样缺 ALL APPLICATION PACKAGES，需要一并补。
    // 失败只记录，不阻断恢复 —— 数据已经完整写回，回滚代价更大。
    if apply_app_container_acl {
        if let Err(e) = crate::migration::ensure_app_container_access(original_path) {
            log_warn!("migration", "恢复后目录权限补全失败 {}: {}", original_path.display(), e);
        }
    }

    emit_progress(app_handle, task_id, 96.0, "linking", crate::i18n::text("正在清理目标副本...", "Cleaning up the destination copy..."), restored_size, total_size);
    let cleanup_warning = if target_path.exists() {
        remove_directory_robust(target_path)
            .err()
            .map(|e| crate::localized_format!("恢复已完成，但目标副本清理失败：{}",
                "Restore finished, but the destination copy could not be removed: {}", e))
    } else {
        None
    };

    // 还原成功后原路径已是真实目录，会读取自己根部的 desktop.ini；
    // 清理迁移时登记在父目录 desktop.ini 的本地化名称映射
    if let Err(e) = crate::migration::unregister_localized_link_name(original_path) {
        log_warn!("migration", "清理父目录本地化名称映射失败 {}: {}", original_path.display(), e);
    }

    // 还原成功后清理历史残留备份（迁移时备份清理失败遗留的多余副本），
    // 仍被占用的文件标记为重启后自动删除
    if let Some(parent) = original_path.parent() {
        cleanup_leftover_backups(parent);
    }

    emit_progress(app_handle, task_id, 100.0, "done", crate::i18n::text("恢复完成", "Restore complete"), restored_size, total_size);
    Ok(RestoreDirectoryResult { restored_size, cleanup_warning })
}
