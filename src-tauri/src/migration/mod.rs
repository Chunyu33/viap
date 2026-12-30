// 应用迁移模块（顶层）
// 负责应用目录迁移、空间校验、进度上报、回滚与历史写入。
// 该能力同时被 folder_manager（大文件夹迁移/恢复）与 storage/history（应用还原）复用，
// 因此作为独立顶层模块，不归属 app_manager。

// 权限修复仅 Windows 有意义（icacls + NTFS ACL），非 Windows 走下方空实现
#[cfg(windows)]
mod acl;
mod cleanup;
mod copy_engine;
mod danger_rules;
mod links;
mod occupancy;
mod restore;
mod shell_attrs;
#[cfg(windows)]
mod desktop_ini;

pub(crate) use restore::restore_directory_with_progress;
pub(crate) use shell_attrs::repair_user_folder_display_attributes;
// 目录链接的本地化显示名登记在 Windows 下有效，其余平台为空实现
#[cfg(windows)]
pub(crate) use desktop_ini::{register_localized_link_name, unregister_localized_link_name};
#[cfg(not(windows))]
pub(crate) fn register_localized_link_name(_link: &Path) -> Result<bool, String> {
    Ok(false)
}
#[cfg(not(windows))]
pub(crate) fn unregister_localized_link_name(_folder: &Path) -> Result<bool, String> {
    Ok(false)
}
// 权限修复实现放在 acl 子模块；非 Windows 的等价函数定义在下方
#[cfg(windows)]
pub(crate) use acl::{ensure_app_container_access, repair_migrated_app_permissions};

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use sysinfo::Disks;
use tauri::Emitter;

use crate::models::{MigrationRecordType, MigrationResult};
use crate::utils;

/// 迁移目录访问权限批量修复的结果（供启动时的一次性修复使用）
#[derive(Clone, Debug, Default, Serialize)]
pub struct AclRepairReport {
    /// 本次成功补齐权限的目录数
    pub repaired: u32,
    /// 修复失败的目录数；失败不阻断使用，下次启动会重试
    pub failed: u32,
    /// 此前已修复过而跳过
    pub skipped: bool,
}

/// 非 Windows 下没有 ACL 概念，权限修复直接视为成功。
#[cfg(not(windows))]
pub(crate) fn ensure_app_container_access(_dir: &Path) -> Result<(), String> {
    Ok(())
}

/// 非 Windows 下不做批量修复。
#[cfg(not(windows))]
pub(crate) fn repair_migrated_app_permissions() -> AclRepairReport {
    AclRepairReport { skipped: true, ..Default::default() }
}

// 子模块能力导入（父模块经 use 引入，保持 migrate_app 调用处简洁）
pub(crate) use cleanup::{remove_directory_robust, schedule_remove_on_reboot};
use copy_engine::{build_copy_plan, copy_dir};
use danger_rules::{check_dangerous_path, DangerLevel};
use links::{
    create_directory_link, create_migration_backup_path, preflight_directory_link,
    restore_source_from_backup, verify_directory_link,
};
pub(crate) use links::remove_directory_link;
use occupancy::check_file_locks;

/// 迁移进度事件（发送到前端）
#[derive(Clone, Serialize)]
pub struct MigrationProgressEvent {
    /// 任务标识（源路径），前端用于区分批量迁移中各任务的进度
    pub task_id: String,
    /// 当前进度百分比 0.0 ~ 100.0
    pub percent: f64,
    /// 当前步骤: counting | copying | verifying | linking | done
    pub step: String,
    /// 描述消息
    pub message: String,
    /// 已复制字节数
    pub copied_size: u64,
    /// 总字节数
    pub total_size: u64,
}

/// 获取指定磁盘的可用空间
/// 使用最长前缀匹配，避免多挂载点场景（如 WSL/Subst 虚拟盘）回退到错误磁盘。
/// sysinfo 匹配不到时（部分可移动设备/虚拟卷）用 GetDiskFreeSpaceExW 直接查询；
/// 两者都拿不到才返回 None，调用方据此跳过预检而不是误报“空间不足”。
fn get_available_space(path: &Path) -> Option<u64> {
    let disks = Disks::new_with_refreshed_list();
    let path_str = path.to_string_lossy().to_uppercase();

    let from_sysinfo = disks.list()
        .iter()
        .filter_map(|disk| {
            let mount = disk.mount_point().to_string_lossy().to_uppercase();
            let mount_clean = mount.trim_end_matches('\\');
            // 必须匹配完整路径分隔边界，避免 C: 误匹配 CD: 或 C:\Mount\Disk2
            let is_match = path_str == mount_clean
                || (path_str.starts_with(mount_clean)
                    && path_str.as_bytes().get(mount_clean.len()) == Some(&b'\\'));
            if is_match {
                Some((mount_clean.len(), disk.available_space()))
            } else {
                None
            }
        })
        .max_by_key(|(len, _)| *len) // 选最长（最具体）的挂载点匹配
        .map(|(_, space)| space);
    if from_sysinfo.is_some() {
        return from_sysinfo;
    }
    get_available_space_win32(path)
}

/// Win32 直接查询可用空间：sysinfo 的磁盘列表对部分可移动设备/虚拟卷覆盖不全
#[cfg(windows)]
fn get_available_space_win32(path: &Path) -> Option<u64> {
    let path_wide = crate::utils::to_extended_length_wide(path);
    let mut free_to_caller: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut free_total: u64 = 0;
    let result = unsafe {
        windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            windows::core::PCWSTR(path_wide.as_ptr()),
            Some(&mut free_to_caller),
            Some(&mut total_bytes),
            Some(&mut free_total),
        )
    };
    if result.is_ok() {
        Some(free_to_caller)
    } else {
        None
    }
}

/// 非 Windows 平台回退：无 Win32 查询，视为查不到（调用方跳过预检）
#[cfg(not(windows))]
fn get_available_space_win32(_path: &Path) -> Option<u64> {
    None
}

/// 发送进度事件到前端
pub(crate) fn emit_progress(
    app_handle: &tauri::AppHandle,
    task_id: &str,
    percent: f64,
    step: &str,
    message: &str,
    copied_size: u64,
    total_size: u64,
) {
    let _ = app_handle.emit("migration-progress", MigrationProgressEvent {
        task_id: task_id.to_string(),
        percent,
        step: step.to_string(),
        message: message.to_string(),
        copied_size,
        total_size,
    });
}

/// 格式化字节数用于进度文案，避免前端重复实现同一套展示逻辑。
pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * KB;
    const GB: f64 = 1024.0 * MB;
    let size = bytes as f64;

    if size >= GB {
        format!("{:.2} GB", size / GB)
    } else if size >= MB {
        format!("{:.1} MB", size / MB)
    } else if size >= KB {
        format!("{:.1} KB", size / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// 检测目录根层是否包含自动更新组件（Squirrel / electron-updater 等）
///
/// 这类应用更新时会递归删除安装目录并重建（递归删除会顺带清空 Junction
/// 目标内容），导致迁移链接失效。命中后迁移成功消息附加提示，引导用户在
/// 更新后执行「重新迁移」修复。
fn detect_updater(source: &Path) -> bool {
    // 更新器特征文件（固定位于安装根目录，精确文件名避免误判）
    const UPDATER_FILES: &[&str] = &[
        "Update.exe",     // Squirrel（Electron 应用）
        "Squirrel.exe",   // Squirrel 安装器
        "app-update.yml", // electron-updater 配置
        "updater.exe",    // 通用更新器
    ];
    std::fs::read_dir(source)
        .map(|entries| {
            entries.flatten().any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .map(|name| UPDATER_FILES.iter().any(|u| name.eq_ignore_ascii_case(u)))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// 迁移前的源路径冲突类型
pub(crate) enum SourceConflict {
    /// 源路径已经是目录链接，附带它当前指向的位置
    AlreadyLink(String),
}

impl SourceConflict {
    /// 用户可见的拒绝消息；`source` 只用于提示原文路径
    fn into_message(self, source: &str) -> String {
        match self {
            // 前缀协议：前端据此给出中文引导，避免用户看到裸错误
            SourceConflict::AlreadyLink(existing_target) => crate::localized_format!("SOURCE_IS_LINK:{existing_target}\n\n\
                 路径 {source} 已经是指向 {existing_target} 的目录链接，说明它此前已经迁移过。\n\n\
                 再次迁移会把目标盘的数据重复复制一份到新位置，旧副本仍留在原处占用空间。\n\
                 如需改变位置，请先在「迁移记录」中还原该项目，然后再重新迁移。",
                    "SOURCE_IS_LINK:{existing_target}\n\n{source} already links to {existing_target} and was previously migrated.\n\nMoving it again would duplicate the destination data and leave the old copy using disk space.\nRestore the item in Migration History before moving it again.",
                existing_target = existing_target,
                source = source,
            ),
        }
    }
}

/// 检测源路径是否与迁移操作冲突（当前只有"已经是链接"一种）
///
/// 单独抽出以便单测：判断只依赖文件系统状态，不需要 Tauri 运行时。
pub(crate) fn detect_source_conflict(source: &Path) -> Option<SourceConflict> {
    if !crate::utils::is_junction(source) {
        return None;
    }
    let existing_target = crate::utils::get_junction_target(source)
        .unwrap_or_else(|| crate::i18n::text("未知位置", "unknown location").to_string());
    Some(SourceConflict::AlreadyLink(existing_target))
}

/// 构造迁移成功消息，按需附加更新器提示与备份清理警告
fn migration_success_message(
    source: &str,
    target: &str,
    has_updater: bool,
    warning: Option<&str>,
) -> String {
    let mut msg = crate::localized_format!("迁移成功！应用已从 {} 迁移到 {}",
        "Migrated the app from {} to {}", source, target);
    if let Some(w) = warning {
        msg.push_str(&format!("\n\n⚠️ {}", w));
    }
    if has_updater {
        msg.push_str(
            crate::i18n::text("\n\n⚠️ 检测到该应用含自动更新组件，更新时会重建安装目录导致链接失效，\n\
             更新后请在迁移历史中对失效记录执行「重新迁移」修复。", "\n\n⚠️ This app has an updater that may replace its installation folder and break the link. If that happens, choose Migrate again in Migration History to repair it."),
        );
    }
    msg
}

/// 核心迁移命令
/// 将应用从源路径迁移到目标路径，并创建目录链接（同卷 Junction / 跨卷软链接）
pub fn migrate_app(
    app_name: String,
    source: String,
    target_parent: String,
    cancel_flag: &Arc<AtomicBool>,
    app_handle: &tauri::AppHandle,
    record_type: MigrationRecordType,
    force_overwrite: bool,
    user_confirmed_warning: bool,
) -> Result<MigrationResult, String> {
    #[cfg(windows)]
    {
        let source_path = Path::new(&source);
        let target_parent_path = Path::new(&target_parent);

        // 步骤 0: 基础验证
        if !source_path.exists() {
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("源路径不存在: {}",
                    "Source path does not exist: {}", source),
                new_path: None,
            });
        }

        if !source_path.is_dir() {
            return Ok(MigrationResult {
                success: false,
                message: crate::i18n::text("源路径必须是一个目录", "The source path must be a folder").to_string(),
                new_path: None,
            });
        }

        // 步骤 0.2: 源路径不能已经是目录链接
        // 否则 WalkDir 会读穿链接，把旧目标的数据再复制一份到新目标，旧副本原地残留
        // （同一份数据占两份空间），并写入第二条同路径的迁移记录
        if let Some(conflict) = detect_source_conflict(source_path) {
            return Ok(MigrationResult {
                success: false,
                message: conflict.into_message(&source),
                new_path: None,
            });
        }

        // 步骤 0.1: 危险路径分级检测
        // 前端也会做同规则检测，后端作为防绕过兜底防线
        if let Some((level, danger_msg)) = check_dangerous_path(&source) {
            match level {
                DangerLevel::Blocked => {
                    // 绝对拦截，不允许任何绕过
                    return Ok(MigrationResult {
                        success: false,
                        message: danger_msg,
                        new_path: None,
                    });
                }
                DangerLevel::Warning => {
                    // 要求前端显式传 user_confirmed_warning 才放行
                    if !user_confirmed_warning {
                        return Ok(MigrationResult {
                            success: false,
                            message: format!("REQUIRES_WARNING_CONFIRM:{}", danger_msg),
                            new_path: None,
                        });
                    }
                    // 用户已确认，记录日志后继续执行
                    log_warn!("migration", "高风险迁移（用户已确认）: {} — {}", source, danger_msg);
                }
            }
        }

        if !target_parent_path.exists() {
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("目标路径不存在: {}",
                    "Destination path does not exist: {}", target_parent),
                new_path: None,
            });
        }

        let folder_name = source_path
            .file_name()
            .ok_or(crate::i18n::text("无法获取源文件夹名称", "Could not determine the source folder name"))?
            .to_string_lossy()
            .to_string();

        let target_path = target_parent_path.join(&folder_name);
        let target_path_str = target_path.to_string_lossy().to_string();

        // 防止 target 与 source 相同或 target 是 source 的子目录（会导致 WalkDir
        // 无限递归写满磁盘，或把源目录本身当成残留覆盖删除）。
        // Windows 路径不区分大小写，而 Path::starts_with 是大小写敏感的组件比较：
        // 源路径来自注册表（可能小写盘符）、目标父目录来自选择器（规范大小写）时，
        // 两者实际是同一目录却绕过守卫，用户确认覆盖后会删掉源目录本身。
        // 比较前统一小写并去掉尾部分隔符，杜绝大小写与分隔符差异绕过。
        let source_key = crate::folder_manager::normalize_path_for_compare(&source);
        let target_key = crate::folder_manager::normalize_path_for_compare(&target_path_str);
        if target_key == source_key || target_key.starts_with(&format!("{}\\", source_key)) {
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("目标路径不能与源路径相同或是其子目录。\n源路径：{}\n目标路径：{}",
                        "The destination cannot be the source folder or one of its subfolders.\nSource: {}\nDestination: {}",
                    source, target_path_str
                ),
                new_path: None,
            });
        }

        if target_path.exists() {
            if !force_overwrite {
                // 这里返回内部控制协议，不直接作为用户提示展示：
                // source 是普通目录且 target 也存在时，既可能是失败残留，也可能是用户手动创建的同名目录。
                // 前端会用 TARGET_EXISTS_RETRY 弹出中文覆盖确认，确认后才允许 force_overwrite 清理目标。
                let can_retry_with_user_confirmation = source_path.is_dir()
                    && !crate::utils::is_junction(source_path)
                    && target_path.is_dir();

                let msg = if can_retry_with_user_confirmation {
                    format!("TARGET_EXISTS_RETRY:{}", target_path_str)
                } else {
                    format!("TARGET_EXISTS:{}", target_path_str)
                };

                return Ok(MigrationResult {
                    success: false,
                    message: msg,
                    new_path: None,
                });
            }

            // force_overwrite 安全检查：源路径是否为指向目标路径的 Junction
            // 场景：迁移成功但恢复失败，源路径仍是 Junction 指向目标盘数据
            // 此时删除目标 = 删除唯一数据副本，源 Junction 变成悬空链接
            let source_is_junction_to_target = crate::utils::is_junction(source_path) && {
                crate::utils::get_junction_target(source_path)
                    .map(|t| {
                        t.to_lowercase().trim_end_matches('\\').to_string()
                        == target_path_str.to_lowercase().trim_end_matches('\\').to_string()
                    })
                    .unwrap_or(false)
            };

            if source_is_junction_to_target {
                return Ok(MigrationResult {
                    success: false,
                    message: format!("JUNCTION_LOOP:{}", target_path_str),
                    new_path: None,
                });
            }

            // 最后防线：无论前面的守卫被何种别名形态绕过，清理对象都不能是源目录本身。
            // 覆盖删除针对的是上次迁移留下的残留目录；源目录与目标是同一路径时
            // （大小写/分隔符差异的别名形态）删除目标等于删除源数据。
            if crate::folder_manager::normalize_path_for_compare(&target_path_str)
                == crate::folder_manager::normalize_path_for_compare(&source)
            {
                return Ok(MigrationResult {
                    success: false,
                    message: crate::localized_format!("目标路径与源路径相同，拒绝覆盖以保护源数据。\n路径：{}",
                            "The source and destination are identical. Refusing to overwrite the source.\nPath: {}",
                        target_path_str
                    ),
                    new_path: None,
                });
            }

            // 关闭回收站时，覆盖非空目标目录等于永久删除里面的已有数据。
            // 典型场景：重装系统后把新的用户文件夹再次迁到旧数据目录。
            // 这里直接拒绝，要求用户先备份或换目录，前端确认框也会在此之前拦住。
            let use_recycle_bin = crate::storage::user_settings::load_current_settings().use_recycle_bin;
            if !use_recycle_bin
                && !crate::storage::history::is_empty_directory(&target_path).unwrap_or(false)
            {
                return Ok(MigrationResult {
                    success: false,
                    message: crate::localized_format!(
                        "目标目录不是空的，且设置中已关闭「删除文件移入回收站」。\n为避免永久删除已有数据，已停止覆盖。\n\n请更换迁移目录，或先手动备份/清空该目录后重试。\n目录：{}",
                        "The destination folder is not empty, and “Move deleted files to the Recycle Bin” is turned off.\nOverwriting would permanently delete existing data, so it was stopped.\n\nChoose another destination, or back up or clear that folder manually and try again.\nFolder: {}",
                        target_path_str
                    ),
                    new_path: None,
                });
            }

            // 安全：源路径非 Junction 或指向不同目标，可以清理目标残留。
            // 默认走回收站（可在设置中关闭）：覆盖决策一旦是误判，用户还能捞回来
            log_warn!("migration", "force_overwrite: 清理残留目标目录 {}", target_path_str);
            if use_recycle_bin {
                if let Err(error) = trash::delete(&target_path) {
                    return Ok(MigrationResult {
                        success: false,
                        message: crate::localized_format!("无法把残留目录移入回收站：{}\n\n\
                             目录：{}\n原因：{}\n\n\
                             可手动删除该目录后重试，或在设置中关闭「删除文件移入回收站」以允许直接删除。",
                                "Could not move the existing folder to the Recycle Bin: {}\n\nFolder: {}\nReason: {}\n\nReview its contents before deleting it manually and retrying, or turn off “Move deleted files to the Recycle Bin” in Settings to allow permanent deletion.",
                            target_path_str, target_path_str, error
                        ),
                        new_path: None,
                    });
                }
            } else {
                // 残留目标目录可能带只读属性（之前迁移过的用户文件夹），
                // 统一走会清属性的删除入口
                remove_directory_robust(&target_path)
                    .map_err(|e| crate::localized_format!("无法删除残留目录: {}。请手动删除后重试。原因: {}",
                            "Could not remove the existing folder {}. Review it before deleting it manually and retrying. Reason: {}",
                        target_path_str, e
                    ))?;
            }
        }

        // 步骤 0.5: 智能文件占用检测
        // 两种检测互补，都执行：
        //   1. 含 exe（应用目录）→ 进程 exe 路径前缀匹配
        //      拦截正在运行的应用本体（exe 被 Windows 内存映射时独占锁探测检测不到）
        //   2. 所有目录 → 文件独占锁探测
        //      拦截被 explorer/系统服务加载的 DLL（shell extension 等）与被写锁
        //      持有的数据文件——这类文件虽不阻塞复制（读共享），但会导致迁移后
        //      备份目录清理失败，必须在迁移前发现
        emit_progress(app_handle, &source, 0.0, "checking", crate::i18n::text("正在检测文件占用...", "Checking for locked files..."), 0, 0);

        // 及时响应取消（大目录 WalkDir 可能耗时较长）
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(crate::i18n::text("用户取消了迁移", "Migration canceled by user").to_string());
        }

        // 步骤 1: 先构建复制计划，一次遍历同时拿到文件清单、总大小和"是否含 exe"
        // 后续的进程预检、文件占用预检、空间检查全部复用这份计划，
        // 避免以前那样对同一棵树反复遍历（大目录冷缓存下等于把数据读三遍）
        let reporter = |step: &str, percent: f64, message: &str, copied: u64, total: u64| {
            emit_progress(app_handle, &source, percent, step, message, copied, total);
        };
        let copy_plan = match build_copy_plan(source_path, &target_path, cancel_flag, &reporter) {
            Ok(plan) => plan,
            Err(e) => {
                let _ = remove_directory_robust(&target_path);
                return Ok(MigrationResult {
                    success: false,
                    message: e,
                    new_path: None,
                });
            }
        };
        let source_size = copy_plan.total_size;
        // 深度 5 内存在 exe 说明是应用目录，需要额外做进程占用预检
        let has_exe_in_source = copy_plan.has_executable;
        // 同盘迁移走 rename 快路径：既不需要额外空间，也不需要逐文件占用预检
        let same_drive = {
            let source_drive = source.chars().next().map(|c| c.to_ascii_uppercase());
            let target_drive = target_path_str.chars().next().map(|c| c.to_ascii_uppercase());
            source_drive.is_some() && source_drive == target_drive
        };

        // 检测自动更新组件：应用更新会重建安装目录导致链接失效，
        // 命中后成功消息附加「重新迁移」引导提示
        let has_updater = detect_updater(source_path);

        if has_exe_in_source {
            // 应用目录：用进程 exe 路径前缀匹配
            // 拦截正在运行的应用本体（exe 被内存映射时独占锁探测检测不到）
            let mut sys = sysinfo::System::new_all();
            sys.refresh_all();
            // 前缀比较必须带路径分隔符边界：不带的话 C:\apps\foo 会误匹配
            // C:\apps\foobar\game.exe，把无关的正在运行的程序当成占用
            let source_prefix = format!(
                "{}\\",
                source.trim_end_matches('\\').to_lowercase().replace('/', "\\")
            );
            let running: Vec<String> = sys
                .processes()
                .values()
                .filter_map(|p| {
                    p.exe().and_then(|exe| {
                        if exe
                            .to_string_lossy()
                            .to_lowercase()
                            .starts_with(&source_prefix)
                        {
                            Some(p.name().to_string_lossy().to_string())
                        } else {
                            None
                        }
                    })
                })
                .collect();

            if !running.is_empty() {
                return Ok(MigrationResult {
                    success: false,
                    message: crate::localized_format!("检测到以下程序正在运行，请关闭后重试：\n{}",
                            "The following processes are running. Close them and try again:\n{}",
                        running.join(crate::i18n::text("、", ", "))
                    ),
                    new_path: None,
                });
            }
        }

        // 无论是否含 exe，都做文件独占锁探测：
        // 应用目录里可能含被 explorer/系统服务加载的 DLL（如 OneDrive 的
        // FileSyncShell64.dll 是 shell extension，explorer 启动即加载，进程
        // exe 前缀匹配检测不到）。这类文件不阻塞复制（读共享），但会导致
        // 迁移后的备份目录清理失败，必须在迁移前拦截。
        // 同盘迁移走 rename：不打开任何文件，因此逐文件独占预检没有意义
        // （rename 被占用阻塞时会由 rename 自身报错，提示同样明确）。
        // 跨盘复制才需要提前发现"复制到一半才失败"的情况。
        let cross_drive_copy = !same_drive;
        let locked_files = if cross_drive_copy
            && !crate::storage::user_settings::load_current_settings().skip_lock_check
        {
            check_file_locks(&copy_plan, cancel_flag, &reporter)
        } else {
            Vec::new()
        };
        // 锁探测被取消时其返回值为占位"检测已取消"，此处优先按取消处理，
        // 避免把取消误报成"文件被占用"
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(crate::i18n::text("用户取消了迁移", "Migration canceled by user").to_string());
        }
        if !locked_files.is_empty() {
            // 含 exe 时占用源多为被加载的 DLL，提示注销/重启；否则提示关闭程序
            let hint = if has_exe_in_source {
                crate::i18n::text("被占用的文件通常是 .dll 等被资源管理器或系统服务加载的组件，\n\
                 请注销当前用户或重启系统后重试。", "The locked files may be DLLs loaded by Explorer or system services.\nSign out or restart Windows and try again.")
            } else {
                crate::i18n::text("请关闭正在使用这些文件的程序（如浏览器、游戏、编辑器等）后重试。", "Close the apps using these files, such as browsers, games, or editors, then try again.")
            };
            // 独占打开报错码 5（ACL 拒绝）与真占用（32）在这里无法区分，
            // 文案必须同时给出权限修复路径，避免用户白关一轮程序
            let hint = crate::localized_format!("{}\n若关闭程序后仍提示相同文件，则可能是权限不足而非占用：\n请以管理员身份运行本程序后重试。",
                    "{}\nIf the same files are still listed after closing the apps, check permissions and try running Viap as administrator.",
                hint
            );
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("目录中有文件被占用或无访问权限，无法迁移。\n\n\
                     涉及的文件：\n{}\n\n{}",
                        "Some files are locked or inaccessible. Migration cannot continue.\n\nAffected files:\n{}\n\n{}",
                    locked_files
                        .iter()
                        .map(|f| format!("  • {}", f))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    hint
                ),
                new_path: None,
            });
        }

        // 步骤 0.5.1：及时响应取消（sysinfo 刷新可能较慢）
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(crate::i18n::text("用户取消了迁移", "Migration canceled by user").to_string());
        }

        // 步骤 1.5: 空间检查（复用计划里的总大小）
        // 同盘是 rename：数据不复制、不占额外空间，因此不能因为"剩余空间不足"而拒绝
        if !same_drive {
            // 1.2× 源大小 + 100MB 最小预留，避免目标盘被填满
            let required_space = (source_size as f64 * 1.2) as u64 + 100 * 1024 * 1024;

            match get_available_space(target_parent_path) {
                Some(available_space) if available_space < required_space => {
                    return Ok(MigrationResult {
                        success: false,
                        message: crate::localized_format!("目标磁盘空间不足。需要: {:.2} GB，可用: {:.2} GB",
                                "Insufficient destination space. Required: {:.2} GB. Available: {:.2} GB.",
                            required_space as f64 / 1024.0 / 1024.0 / 1024.0,
                            available_space as f64 / 1024.0 / 1024.0 / 1024.0
                        ),
                        new_path: None,
                    });
                }
                // 查不到可用空间时不拦截：误报“空间不足”会挡住本可完成的迁移，
                // 复制中途真满盘时 map_copy_error 会给出明确的 112 错误提示
                None => {
                    log_warn!("migration", "无法确定目标盘可用空间，跳过空间预检: {}", target_parent_path.display());
                }
                Some(_) => {}
            }
        }

        // 步骤 1.1：及时响应取消（get_dir_size_safe 对大目录可能耗时较长）
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(crate::i18n::text("用户取消了迁移", "Migration canceled by user").to_string());
        }

        // 步骤 2：同盘迁移走 rename 快路径（原子操作，毫秒级，零数据风险）
        if same_drive {
            emit_progress(app_handle, &source, 50.0, "copying",
                crate::i18n::text("同盘迁移，正在移动目录...", "Moving folder on the same drive..."), source_size, source_size);

            // 崩溃保险：rename 前先记一笔。rename 原子，但 rename 后、链接建好前
            // 崩溃会让原路径消失；journal 保证下次启动能提示数据位置。
            // 备份路径只是占位（同盘快路径没有备份目录，该路径从未创建），
            // 恢复逻辑会走“原路径与备份都不存在 → 提示数据可能在目标位置”分支。
            let rename_backup_placeholder = target_parent_path.join(format!(
                ".viap_migration_backup_norename_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            ));
            crate::storage::pending_migration::record_pending_migration(
                source_path,
                &target_path,
                &rename_backup_placeholder,
            );

            let rename_succeeded = if let Err(e) = fs::rename(source_path, &target_path) {
                // os error 17 = ERROR_NOT_SAME_DEVICE，跨盘 rename 的预期失败，回退到复制模式
                let is_cross_device = e.raw_os_error() == Some(17);
                if is_cross_device {
                    log_warn!("migration", "同盘 rename 跨设备失败，回退到复制模式: {}", e);
                    false
                } else {
                    // 其他错误（目标已存在、权限不足等）不能静默回退，直接报错
                    return Ok(MigrationResult {
                        success: false,
                        message: crate::localized_format!("移动目录失败（错误码 {}）：{}\n\
                             如目标路径已存在残留目录，请手动删除后重试。",
                                "Could not move folder (error {}): {}\nCheck for an existing destination folder before retrying.",
                            e.raw_os_error().unwrap_or(0), e
                        ),
                        new_path: None,
                    });
                }
            } else {
                true
            };

            if rename_succeeded {
                emit_progress(app_handle, &source, 93.0, "linking",
                    crate::i18n::text("正在创建目录链接...", "Creating directory link..."), source_size, source_size);

                match create_directory_link(&target_path, source_path) {
                    Ok(_) => {
                        // 原路径现在是指向目标盘的目录链接，资源管理器不会读取
                        // 链接目标里的 desktop.ini；把本地化名称登记到父目录
                        // desktop.ini，原位置才能继续显示「桌面/下载」
                        if let Err(e) = register_localized_link_name(source_path) {
                            log_warn!("migration", "登记目录链接本地化名称失败 {}: {}", source, e);
                        }
                        let is_app = matches!(record_type, MigrationRecordType::App);
                        // 链接已建好，切换完成，清掉崩溃保险日志
                        crate::storage::pending_migration::clear_pending_migration();
                        // 记录写入失败重试一次：记录缺失会让这次迁移在界面上“消失”、
                        // 无法从迁移记录恢复，必须让用户知道并给出补救路径
                        let record_warning = save_migration_record_with_retry(
                            &app_name, &source, &target_path_str, source_size, record_type,
                        );
                        if is_app {
                            crate::storage::migrated_app_metadata::add_migrated_app(
                                &app_name, &source, &target_path_str,
                            );
                        }
                        emit_progress(app_handle, &source, 100.0, "done",
                            crate::i18n::text("迁移完成", "Migration complete"), source_size, source_size);
                        return Ok(MigrationResult {
                            success: true,
                            message: migration_success_message(&source, &target_path_str, has_updater, record_warning.as_deref()),
                            new_path: Some(target_path_str),
                        });
                    }
                    Err(symlink_err) => {
                        let rollback = fs::rename(&target_path, source_path);
                        match rollback {
                            Ok(_) => {
                                // 回滚成功，数据回到原位置，清掉崩溃保险日志
                                crate::storage::pending_migration::clear_pending_migration();
                                return Ok(MigrationResult {
                                    success: false,
                                    message: crate::localized_format!("{}\n\n您的数据已完整恢复到：{}",
                                            "{}\n\nYour data was restored to: {}",
                                        symlink_err, source
                                    ),
                                    new_path: None,
                                });
                            }
                            Err(rename_back_err) => {
                                // 保留 journal：数据完整在 target，下次启动会提示数据位置；
                                // 此处清掉会让“源缺失+数据在目标”失去唯一线索
                                orbit_log!("ERROR", "migration",
                                    "同盘快路径：链接创建失败且 rename 回滚失败。link_err={}, rename_err={}, data_at={}",
                                    symlink_err, rename_back_err, target_path_str
                                );
                                return Ok(MigrationResult {
                                    success: false,
                                    message: crate::localized_format!("SYMLINK_FAILED_DATA_AT_TARGET:{target}\n\
                                         创建目录链接失败，自动回滚也未成功。\n\n\
                                         ⚠️ 您的数据完整保存在新位置：{target}\n\n\
                                         请手动执行：mklink /J \"{source}\" \"{target}\"\n\n\
                                         链接失败原因：{symlink_err}",
                                            "SYMLINK_FAILED_DATA_AT_TARGET:{target}\nLink creation and automatic rollback failed.\n\nYour data is still at: {target}\n\nTo recreate the junction manually, run: mklink /J \"{source}\" \"{target}\"\n\nLink error: {symlink_err}",
                                        target = target_path_str,
                                        source = source,
                                        symlink_err = symlink_err,
                                    ),
                                    new_path: Some(target_path_str),
                                });
                            }
                        }
                    }
                }
            }
            // 仅跨盘错误走到这里，继续执行下方的全量复制流程。
            // 同盘快路径的 journal 记录随之作废（源目录仍在，复制流程在切换前
            // 会重新记录自己的 journal），先清掉避免残留误导下次启动的恢复逻辑。
            crate::storage::pending_migration::clear_pending_migration();
        }

        // 步骤 2: 复制文件（带进度上报和取消支持）
        // 先创建目标目录的父目录结构
        fs::create_dir_all(&target_path)
            .map_err(|e| crate::localized_format!("创建目标目录失败: {}",
                "Could not create destination folder: {}", e))?;

        let (total_size, skipped_size) = match copy_dir(copy_plan, cancel_flag, &reporter) {
            Ok((total, skipped)) => (total, skipped),
            Err(e) => {
                // 取消或复制错误：清理已创建的目标目录，避免残留半成品
                let _ = remove_directory_robust(&target_path);
                // 细化错误消息：拒绝访问通常意味着文件被内核映射或系统进程独占
                let user_message = if e.contains("拒绝访问") || e.contains("Access is denied")
                    || e.contains("os error 5") || e.contains("permission denied")
                {
                    crate::localized_format!("复制失败：部分文件被 Windows 系统内核映射，无法在运行时复制。\n\n\
                         常见原因：开发工具（Visual Studio、JetBrains 等）的编译器、\
                         语言服务进程（MSBuild、VBCSCompiler、ServiceHub 等）仍在后台运行。\n\n\
                         解决方案：\n\
                         1. 完全退出所有 IDE 实例（包括系统托盘图标）\n\
                         2. 打开任务管理器，结束所有 MSBuild、VBCSCompiler、\
                         ServiceHub、dotnet 相关进程\n\
                         3. 等待 10 秒后重试\n\n\
                         原始错误：{}",
                            "Windows could not copy files mapped by running processes.\n\nDevelopment tools may still be running compilers or language services in the background.\n\nClose all IDE windows and tray processes. In Task Manager, check for MSBuild, VBCSCompiler, ServiceHub, and dotnet processes associated with your projects. Wait ten seconds, then try again.\n\nOriginal error: {}", e
                    )
                } else {
                    e
                };
                return Ok(MigrationResult {
                    success: false,
                    message: user_message,
                    new_path: None,
                });
            }
        };

        // 步骤 2.1: 空目录安全检查
        // source_size > 0 说明预扫描时目录有内容，但 WalkDir 遍历结果为空，
        // 意味着遍历过程遇到了大面积的权限拒绝或重解析点异常（WalkDir 静默跳过）。
        // 若此时继续，校验通过 → 源目录被删除 → 空链接被创建 → 数据丢失。
        if source_size > 0 && total_size == 0 {
            let _ = remove_directory_robust(&target_path);
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("目录遍历失败：源目录 {} 预扫描有 {} 字节内容，但遍历时未发现任何可复制文件。\n\
                     这通常是因为目录权限限制或文件系统特殊属性导致的。\n\
                     建议：以管理员身份运行本程序后重试。",
                        "No files could be copied from {}, although the initial scan found {} bytes.\nPermissions or special file-system attributes may prevent access. Try running Viap as administrator.",
                    source,
                    source_size
                ),
                new_path: None,
            });
        }

        // 步骤 3: 完整性校验
        // 使用实际复制量（去除跳过文件）作为预期基准，避免权限拒绝文件导致误报
        emit_progress(app_handle, &source, 90.0, "verifying", crate::i18n::text("正在校验文件完整性...", "Verifying file integrity..."), source_size, source_size);

        let target_size = utils::get_dir_size_safe(&target_path);
        let expected_target = total_size.saturating_sub(skipped_size);
        // 容差 = 跳过体积 + 1MB 元数据浮动，但不超过源大小的 5%
        // 避免大面积权限拒绝（如 DRM 保护文件）时容差过宽导致漏检
        let max_tolerance = (total_size as f64 * 0.05) as u64 + 1024 * 1024;
        let tolerance = skipped_size.min(max_tolerance) + 1024 * 1024;

        if (target_size as i64 - expected_target as i64).abs() > tolerance as i64 {
            let _ = remove_directory_robust(&target_path);
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("文件完整性校验失败。预期: {} 字节，实际: {} 字节，跳过: {} 字节",
                        "File verification failed. Expected {} bytes, found {} bytes, skipped {} bytes.",
                    expected_target, target_size, skipped_size
                ),
                new_path: None,
            });
        }

        // 步骤 3.5：补齐沙箱进程所需的目录权限
        // 跨盘复制只继承目标父目录的 ACL，而非系统盘根目录没有
        // ALL APPLICATION PACKAGES 这条 ACE，Electron/Chromium 应用迁过去后
        // 沙箱子进程读不到安装目录里的 DLL，表现为双击无反应。
        // 只对应用迁移补：用户文件夹（桌面/文档/下载）补上等于让所有
        // AppContainer 应用都能读，那是权限扩散，必须避免。
        // 失败不中止迁移 —— 数据已经复制完成，源目录尚未删除，此刻回滚代价远大于收益。
        let acl_warning = if matches!(record_type, MigrationRecordType::App) {
            ensure_app_container_access(&target_path).err().map(|e| {
                crate::localized_format!("目标目录权限补全失败，Electron 类应用可能无法启动。\n\
                     如遇到应用双击没反应，请为 {} 手动添加\
                     「ALL APPLICATION PACKAGES」的读取权限。\n\
                     失败原因：{}",
                        "Could not grant all destination permissions. Electron apps may fail to start.\nIf an app fails to open, grant ALL APPLICATION PACKAGES read access to {}.\nReason: {}",
                    target_path.display(),
                    e
                )
            })
        } else {
            None
        };

        // 步骤 4：原子切换源目录
        // 不能直接 remove_dir_all：目录删除不是事务操作，遇到 uTools 等被占用文件时，
        // Windows 可能已经删掉部分文件才返回失败。先改名为同父目录临时备份，失败时
        // 源目录仍保持完整；链接确认成功后才清理备份，整个切换过程不会暴露半目录。
        emit_progress(app_handle, &source, 93.0, "linking", crate::i18n::text("正在创建目录链接...", "Creating directory link..."), source_size, source_size);

        if let Err(e) = preflight_directory_link(&target_path, source_path) {
            // 预检失败时源目录仍在，只清理本次创建的目标副本。
            let _ = remove_directory_robust(&target_path);
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("创建目录链接预检失败，迁移中止。\n\
                     已自动清理目标副本，原数据完好无损。\n\n\
                     失败原因：{}\n\n\
                     建议：以管理员身份运行本程序后重试。",
                        "Link preflight failed. Migration stopped.\nThe destination copy was cleaned up and the original data is intact.\n\nReason: {}\n\nTry running Viap as administrator.",
                    e
                ),
                new_path: None,
            });
        }

        let backup_path = match create_migration_backup_path(source_path) {
            Ok(path) => path,
            Err(e) => {
                let _ = remove_directory_robust(&target_path);
                return Ok(MigrationResult {
                    success: false,
                    message: crate::localized_format!("迁移中止：无法准备安全切换。\n\n{}\n\n原数据仍完整保留。",
                            "Migration stopped before the folder switch.\n\n{}\n\nYour original data is intact.",
                        e
                    ),
                    new_path: None,
                });
            }
        };

        // 崩溃兜底：改名之前先记一笔，下次启动时若原路径缺失可据此还原
        crate::storage::pending_migration::record_pending_migration(
            source_path,
            &target_path,
            &backup_path,
        );

        if let Err(e) = fs::rename(source_path, &backup_path) {
            // 改名失败通常是目录仍被程序占用；此时源目录从未被删除，目标副本可安全清理。
            let _ = remove_directory_robust(&target_path);
            crate::storage::pending_migration::clear_pending_migration();
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("迁移中止：原目录仍被其他程序占用，未删除任何源文件。\n\
                     已自动清理目标副本，原数据完好无损。\n\n\
                     失败路径：{}\n\
                     失败原因：{}\n\n\
                     常见解决方案：\n\
                     • 文件被程序占用 → 关闭相关程序（浏览器、游戏、编辑器等）后重试\n\
                     • 权限不足 → 以管理员身份运行本程序后重试\n\
                     • 只读保护 → 以管理员身份运行后程序会自动解除只读属性",
                        "The original folder is still in use. Migration stopped before removing any source files. The destination copy was cleaned up.\n\nPath: {}\nReason: {}\n\nClose apps using the files and try again. For permission or read-only errors, run Viap as administrator and retry.",
                    source, e
                ),
                new_path: None,
            });
        }

        // 步骤 5：创建并确认目录链接（Junction 或软链接）
        match create_directory_link(&target_path, source_path) {
            Ok(_) => {
                if let Err(verify_error) = verify_directory_link(source_path, &target_path) {
                    let restore_result = restore_source_from_backup(source_path, &backup_path, &target_path);
                    let restore_message = match restore_result {
                        Ok(()) => {
                            let _ = remove_directory_robust(&target_path);
                            crate::storage::pending_migration::clear_pending_migration();
                            crate::localized_format!("原数据已完整恢复到：{}",
                                "Original data restored to: {}", source)
                        }
                        Err(restore_error) => crate::localized_format!("自动恢复未完成。原数据备份仍保留在：{}；恢复原因：{}",
                                "Automatic restore did not finish. Original backup kept at: {}. Reason: {}",
                            backup_path.display(),
                            restore_error
                        ),
                    };
                    return Ok(MigrationResult {
                        success: false,
                        message: crate::localized_format!("目录链接确认失败，迁移已中止。\n\n{}\n\n{}",
                                "Could not verify the directory link. Migration stopped.\n\n{}\n\n{}",
                            verify_error, restore_message
                        ),
                        new_path: Some(target_path_str.clone()),
                    });
                }

                // 目录链接本身不会采用目标 desktop.ini 的本地化名称，
                // 需要在父目录 desktop.ini 登记映射，原位置才继续显示中文名
                if let Err(e) = register_localized_link_name(source_path) {
                    log_warn!("migration", "登记目录链接本地化名称失败 {}: {}", source, e);
                }

                // 链接已经确认指向完整目标，之后清理临时备份不会影响实际运行数据。
                // 清理失败（多为 explorer/服务加载的 DLL 被占用）时迁移仍成功：
                // 先尝试标记重启后自动删除（需管理员权限），再给出分级提示。
                let cleanup_warning = remove_directory_robust(&backup_path)
                    .err()
                    .map(|e| {
                        if schedule_remove_on_reboot(&backup_path) {
                            crate::localized_format!("临时备份目录清理失败（文件被占用），已安排在下次重启时自动删除。\n\
                                 残留目录：{}。",
                                    "The temporary backup is in use and is scheduled for deletion at the next restart.\nFolder: {}",
                                backup_path.display()
                            )
                        } else {
                            crate::localized_format!("临时备份目录清理失败，仍保留在：{}。\n\
                                 原因：{}。\n\
                                 该目录已被扫描过滤，不会被识别为新应用；\n\
                                 其中被占用的文件通常在注销或重启系统后释放，届时可手动删除此目录。",
                                    "Could not clean up the temporary backup at {}.\nReason: {}\nIt is excluded from app scans. After signing out or restarting Windows, check the backup before deleting it manually.",
                                backup_path.display(),
                                e
                            )
                        }
                    });

                // 步骤 6: 写入迁移历史（失败自动重试一次，仍失败时并入用户提示）
                let is_app = matches!(record_type, MigrationRecordType::App);
                let record_warning = save_migration_record_with_retry(
                    &app_name, &source, &target_path_str, source_size, record_type,
                );
                // 写入兜底元数据：仅对应用类型记录，确保扫描器遗漏时仍能识别
                if is_app {
                    crate::storage::migrated_app_metadata::add_migrated_app(
                        &app_name, &source, &target_path_str,
                    );
                }

                // 链接与历史都已就绪，切换完成，清掉崩溃兜底日志
                crate::storage::pending_migration::clear_pending_migration();

                emit_progress(app_handle, &source, 100.0, "done", crate::i18n::text("迁移完成", "Migration complete"), source_size, source_size);

                // 备份清理、权限补全、记录写入失败的警告合并成一段，
                // 避免成功文案里出现多个独立告警块
                let mut warnings: Vec<String> = Vec::new();
                if let Some(warning) = record_warning {
                    warnings.push(warning);
                }
                if let Some(warning) = cleanup_warning {
                    warnings.push(warning);
                }
                if let Some(warning) = acl_warning {
                    warnings.push(warning);
                }
                let extra_warning = if warnings.is_empty() {
                    None
                } else {
                    Some(warnings.join("\n\n"))
                };

                let success_msg = migration_success_message(
                    &source,
                    &target_path_str,
                    has_updater,
                    extra_warning.as_deref(),
                );

                Ok(MigrationResult {
                    success: true,
                    message: success_msg,
                    new_path: Some(target_path_str),
                })
            }
            Err(symlink_err) => {
                // 链接创建失败时，源目录仍在临时备份中；先恢复原目录，再清理目标副本。
                // 恢复成功才清除中断日志；恢复失败时必须保留 journal，下次启动的
                // 自动还原会继续尝试——此时清日志会让备份目录变成无人认领的孤儿，
                // 之后同父目录的任何一次恢复都可能把它当残留备份删掉（数据丢失）。
                match restore_source_from_backup(source_path, &backup_path, &target_path) {
                    Ok(()) => {
                        crate::storage::pending_migration::clear_pending_migration();
                        let _ = remove_directory_robust(&target_path);
                        Ok(MigrationResult {
                            success: false,
                            message: crate::localized_format!("{}\n\n您的数据已完整恢复到：{}",
                                    "{}\n\nYour data was restored to: {}",
                                symlink_err, source
                            ),
                            new_path: None,
                        })
                    }
                    Err(restore_err) => {
                        // 恢复失败时保留目标副本和备份目录，两个副本都不再自动删除，避免数据损失。
                        orbit_log!(
                            "ERROR", "migration",
                            "链接失败且源目录恢复失败。link_err={}, restore_err={}, data_at={}, backup_at={}",
                            symlink_err, restore_err, target_path_str, backup_path.display()
                        );
                        Ok(MigrationResult {
                            success: false,
                            message: crate::localized_format!("SYMLINK_FAILED_DATA_AT_TARGET:{target}\n\
                                 创建目录链接失败，自动恢复也未完成。\n\n\
                                 ⚠️ 数据副本仍完整保存在：{target}\n\
                                 原目录备份仍保留在：{backup}\n\n\
                                 请勿删除上述任一目录；关闭占用程序后重启本程序，
                                 会自动继续尝试把备份还原回原路径。\n\n\
                                 链接失败原因：{symlink_err}\n\
                                 恢复失败原因：{restore_err}",
                                    "SYMLINK_FAILED_DATA_AT_TARGET:{target}\nLink creation and automatic restore did not finish.\n\nYour data copy is at: {target}\nThe original backup is at: {backup}\n\nKeep both folders. Close apps using these files and restart Viap to retry restoring the backup to its original path.\n\nLink error: {symlink_err}\nRestore error: {restore_err}",
                                target = target_path_str,
                                backup = backup_path.display(),
                                symlink_err = symlink_err,
                                restore_err = restore_err,
                            ),
                            new_path: Some(target_path_str.clone()),
                        })
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        Ok(MigrationResult {
            success: false,
            message: crate::i18n::text("迁移功能仅支持 Windows 系统", "Migration is available only on Windows").to_string(),
            new_path: None,
        })
    }
}

/// 写入迁移记录，失败自动重试一次；仍失败时返回给用户看的提示文案。
///
/// 记录是恢复入口的凭据（App 恢复按记录查找），静默丢记录会让
/// “迁移成功”的提示与实际状态脱节，必须让用户知道并给出补救路径。
fn save_migration_record_with_retry(
    app_name: &str,
    source: &str,
    target: &str,
    size: u64,
    record_type: MigrationRecordType,
) -> Option<String> {
    if crate::storage::history::add_migration_record(app_name, source, target, size, record_type.clone()).is_ok() {
        return None;
    }
    // 单次失败可能是临时 IO 抖动（杀毒扫描、云同步占用配置文件），重试一次
    if crate::storage::history::add_migration_record(app_name, source, target, size, record_type).is_ok() {
        return None;
    }
    log_warn!("migration", "保存迁移记录失败(重试后仍失败): {} -> {}", source, target);
    Some(crate::localized_format!("迁移记录写入失败，迁移历史中将看不到这次迁移。\n\
         如需还原，请使用迁移记录页的「链接识别重建」修复。",
            "Could not save this migration to history.\nTo restore it later, use Recover records in Migration History to scan for directory links."
    ))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// 已经是目录链接的源路径必须被识别为冲突，避免把数据重复复制一份
    #[test]
    fn detects_source_that_is_already_a_link() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间应有效")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("viap-source-conflict-{suffix}"));
        let real_dir = root.join("real");
        let link_dir = root.join("linked");
        std::fs::create_dir_all(&real_dir).expect("创建真实目录失败");
        junction::create(&real_dir, &link_dir).expect("创建目录联接失败");

        // 普通目录：不冲突
        assert!(detect_source_conflict(&real_dir).is_none());

        // 目录链接：识别为冲突，并给出当前指向
        match detect_source_conflict(&link_dir) {
            Some(SourceConflict::AlreadyLink(target)) => {
                assert_eq!(
                    target.trim_end_matches('\\').to_lowercase(),
                    real_dir.to_string_lossy().trim_end_matches('\\').to_lowercase()
                );
            }
            None => panic!("目录链接应当被识别为源路径冲突"),
        }

        std::fs::remove_dir(&link_dir).ok();
        std::fs::remove_dir_all(&root).ok();
    }
}