// 迁移历史记录持久化模块
//
// 持久化方案：JSON 文件存储，位于 %APPDATA%/viap/migration_history.json
// 选择 JSON 而非 SQLite 的原因：
// 1. 轻量级 — 无需额外依赖
// 2. 可读性 — 用户可直接查看/编辑
// 3. 简单可靠 — 迁移历史是低频写入场景，JSON 足够

use std::path::{Path, PathBuf};
use std::fs;
use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use std::collections::HashSet;

use crate::models::*;
use crate::utils;
use super::data_dir::ensure_data_dir;

/// 获取历史记录文件路径
pub fn get_history_file_path() -> PathBuf {
    utils::history_file_path(&ensure_data_dir())
}

/// 从 JSON 文件加载历史记录
pub fn load_history() -> HistoryStorage {
    let path = get_history_file_path();

    if !path.exists() {
        return HistoryStorage { version: 1, records: Vec::new() };
    }

    let mut file = match fs::File::open(&path) {
        Ok(f) => f,
        Err(_) => return HistoryStorage { version: 1, records: Vec::new() },
    };

    let mut contents = String::new();
    if file.read_to_string(&mut contents).is_err() {
        return HistoryStorage { version: 1, records: Vec::new() };
    }

    serde_json::from_str(&contents).unwrap_or(HistoryStorage { version: 1, records: Vec::new() })
}

/// 原子写入历史记录
///
/// 策略：先写临时文件 → sync 刷盘 → 备份旧文件 → rename 覆盖
/// 确保写入过程中崩溃不会损坏原有数据
pub fn save_history(storage: &HistoryStorage) -> Result<(), String> {
    save_history_inner(storage, true)
}

/// 写入历史但不刷新自动备份
///
/// 删除单条记录时使用：镜像保持原样，用户仍可通过「从备份导入」找回这条记录，
/// 因此"同时删除备份里的记录"才能作为一个默认关闭的选项存在。
fn save_history_without_mirror(storage: &HistoryStorage) -> Result<(), String> {
    save_history_inner(storage, false)
}

fn save_history_inner(storage: &HistoryStorage, update_mirror: bool) -> Result<(), String> {
    let path = get_history_file_path();
    let temp_path = path.with_extension("json.tmp");
    let backup_path = path.with_extension("json.bak");

    let json = serde_json::to_string_pretty(storage)
        .map_err(|e| crate::localized_format!("序列化历史记录失败: {}",
            "Could not serialize history: {}", e))?;

    // 1. 写入临时文件并刷盘
    let mut file = fs::File::create(&temp_path)
        .map_err(|e| crate::localized_format!("创建临时文件失败: {}",
            "Could not create temporary file: {}", e))?;
    file.write_all(json.as_bytes())
        .map_err(|e| crate::localized_format!("写入临时文件失败: {}",
            "Could not write temporary file: {}", e))?;
    file.sync_all()
        .map_err(|e| crate::localized_format!("同步临时文件失败: {}",
            "Could not sync temporary file: {}", e))?;

    // 2. 备份旧文件（失败不阻塞）
    if path.exists() {
        let _ = fs::copy(&path, &backup_path);
    }

    // 3. 原子替换
    fs::rename(&temp_path, &path)
        .map_err(|e| crate::localized_format!("重命名历史文件失败: {}",
            "Could not rename history file: {}", e))?;

    // 4. 镜像兜底：数据目录被误删时仍能从镜像恢复迁移记录（失败不阻塞主流程）
    if update_mirror {
        crate::storage::mirror::mirror_history(storage);
    }

    Ok(())
}

/// 判断目录是否为空，只用于安全清理“卸载后留下的空目录”。
///
/// 这里禁止跟随 Junction，避免把目标目录误当成普通空目录并扩大清理范围。
pub(crate) fn is_empty_directory(path: &Path) -> Result<bool, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|e| crate::localized_format!("读取目录状态失败 {}: {}",
            "Could not read folder status for {}: {}", path.display(), e))?;
    if !metadata.file_type().is_dir() || utils::is_junction(path) {
        return Ok(false);
    }

    let mut entries = fs::read_dir(path)
        .map_err(|e| crate::localized_format!("读取目录内容失败 {}: {}",
            "Could not read contents of {}: {}", path.display(), e))?;
    match entries.next() {
        None => Ok(true),
        Some(Ok(_)) => Ok(false),
        Some(Err(e)) => Err(crate::localized_format!("读取目录条目失败 {}: {}",
            "Could not read folder entry in {}: {}", path.display(), e)),
    }
}

/// 清理已经没有可恢复数据的活动记录。
///
/// 仅处理原路径已不存在、目标路径不存在或为空的场景；目标目录含任何条目时拒绝操作，
/// 防止用户点击“恢复”时误删仍然可以恢复的数据。
pub(crate) fn mark_record_without_recoverable_data(
    history_id: &str,
    reason: &str,
) -> Result<Option<MigrationResult>, String> {
    let mut storage = load_history();
    let record_index = match storage
        .records
        .iter()
        .position(|record| record.id == history_id && record.status == "active")
    {
        Some(index) => index,
        None => return Ok(None),
    };

    let record = storage.records[record_index].clone();
    let original_path = Path::new(&record.original_path);
    if original_path.exists() || utils::is_junction(original_path) {
        return Ok(None);
    }

    let target_path = Path::new(&record.target_path);
    if target_path.exists() && !is_empty_directory(target_path)? {
        return Ok(None);
    }
    if target_path.exists() {
        // 目标可能是迁移过来的用户文件夹根目录，带只读属性时 remove_dir 会被拒绝
        let _ = utils::set_shell_folder_attributes(target_path, 0);
        fs::remove_dir(target_path)
            .map_err(|e| crate::localized_format!("删除空目标目录失败 {}: {}",
                "Could not remove empty destination folder {}: {}", target_path.display(), e))?;
    }

    storage.records[record_index].status = "ghost_cleaned".to_string();
    save_history(&storage)?;
    if record.record_type == MigrationRecordType::App {
        crate::storage::migrated_app_metadata::remove_migrated_app(&record.original_path);
    }

    Ok(Some(MigrationResult {
        success: false,
        message: crate::localized_format!("RECORD_CLEANED_NO_DATA:{}\n\n{}\n\n未创建原安装目录，迁移记录已更新为已清理。",
                "RECORD_CLEANED_NO_DATA:{}\n\n{}\n\nThe original installation folder was not created. The migration record was marked as cleaned up.",
            record.app_name, reason
        ),
        new_path: None,
    }))
}

/// 添加一条迁移记录，返回记录 ID
pub fn add_migration_record(
    app_name: &str,
    original_path: &str,
    target_path: &str,
    size: u64,
    record_type: MigrationRecordType,
) -> Result<String, String> {
    let mut storage = load_history();

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    let id = format!("mig_{}", timestamp);

    storage.records.push(MigrationRecord {
        id: id.clone(),
        app_name: app_name.to_string(),
        original_path: original_path.to_string(),
        target_path: target_path.to_string(),
        size,
        migrated_at: timestamp,
        status: "active".to_string(),
        record_type,
    });

    save_history(&storage)?;
    Ok(id)
}

/// 批量追加「链接识别」重建的迁移记录，返回（新增数, 跳过数）
///
/// 单次加载 → 批量追加 → 单次落盘，避免逐条保存时后写入的快照覆盖先写入的记录。
/// 跳过条件：已存在同原路径（大小写不敏感）的活跃记录，保证重复导入幂等。
pub fn add_recovered_records(entries: &[RecoveredLinkImport]) -> Result<(u32, u32), String> {
    let mut storage = load_history();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    let mut added = 0u32;
    let mut skipped = 0u32;

    for (index, entry) in entries.iter().enumerate() {
        let duplicated = storage.records.iter().any(|record| {
            record.status == "active" && record.original_path.eq_ignore_ascii_case(&entry.original_path)
        });
        if duplicated {
            skipped += 1;
            continue;
        }

        // 用联接创建时间作为记录时间戳；ID 追加 _r 后缀区分于真实迁移产生的 mig_<ts>，
        // 避免与同一毫秒内的真实记录撞 ID；重复重建同一路径时再加序号兜底，保证 ID 唯一
        let timestamp = if entry.migrated_at > 0 { entry.migrated_at } else { now };
        let mut id = format!("mig_{}_r{}", timestamp, index);
        let mut salt = 0u32;
        while storage.records.iter().any(|record| record.id == id) {
            salt += 1;
            id = format!("mig_{}_r{}_{}", timestamp, index, salt);
        }

        storage.records.push(MigrationRecord {
            id,
            app_name: entry.app_name.clone(),
            original_path: entry.original_path.clone(),
            target_path: entry.target_path.clone(),
            size: entry.size,
            migrated_at: timestamp,
            status: "active".to_string(),
            record_type: entry.record_type.clone(),
        });
        added += 1;
    }

    if added > 0 {
        save_history(&storage)?;
    }
    Ok((added, skipped))
}

/// 补全体积为 0 的活跃记录大小，返回本次待处理的记录数
///
/// 重建出来的记录无法从联接本身得知真实体积，只能重新遍历目标目录；遍历可能较慢，
/// 因此放到后台线程逐条计算并推送事件，界面先按 0 展示、算完即刷新。
#[tauri::command]
pub fn start_recovered_size_scan(app_handle: tauri::AppHandle) -> Result<u32, String> {
    use tauri::Emitter;

    let pending: Vec<MigrationRecord> = load_history()
        .records
        .into_iter()
        .filter(|record| record.status == "active" && record.size == 0)
        .collect();

    if pending.is_empty() {
        return Ok(0);
    }
    let queued = pending.len() as u32;

    std::thread::spawn(move || {
        for record in pending {
            // 以联接当前指向的位置为准：记录里的 target_path 只作兜底
            let data_path = utils::get_junction_target(Path::new(&record.original_path))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(&record.target_path));

            let size = utils::get_dir_size_safe(&data_path);
            // 目标不可读或为空时保持原值，避免把「读取失败」写成 0 体积以外的错误数据
            if size == 0 {
                continue;
            }

            match update_record_size(&record.id, size) {
                Ok(()) => {
                    let _ = app_handle.emit(
                        "migration-record-size",
                        MigrationRecordSizeEvent { record_id: record.id.clone(), size },
                    );
                }
                Err(error) => log_warn!("history", "补全迁移记录大小失败 {}: {}", record.id, error),
            }
        }
    });

    Ok(queued)
}

/// 更新单条记录体积并落盘
fn update_record_size(id: &str, size: u64) -> Result<(), String> {
    let mut storage = load_history();
    let record = storage
        .records
        .iter_mut()
        .find(|record| record.id == id)
        .ok_or_else(|| crate::localized_format!("未找到 ID 为 {} 的迁移记录",
            "No migration record with ID {}", id))?;
    record.size = size;
    save_history(&storage)
}

/// 更新迁移记录状态（按 original_path 大小写不敏感匹配）
pub fn update_migration_record_status(original_path: &str, new_status: &str) -> Result<(), String> {
    let mut storage = load_history();

    let found = storage.records.iter_mut().any(|record| {
        if record.original_path.eq_ignore_ascii_case(original_path) && record.status == "active" {
            record.status = new_status.to_string();
            true
        } else {
            false
        }
    });

    if !found {
        return Err(crate::localized_format!("未找到路径 {} 的迁移记录",
            "No migration record for path {}", original_path));
    }

    save_history(&storage)
}

/// 卸载联动：将指定路径的迁移记录标记为已卸载，同时清理兜底元数据
/// 在 force_remove_application / uninstall_application 成功后调用
pub fn delete_migration_record_by_path(original_path: &str) {
    // 调取当前记录
    let mut storage = load_history();

    // 标记匹配的活跃记录为 uninstalled
    let mut updated = false;
    for record in storage.records.iter_mut() {
        if record.original_path.eq_ignore_ascii_case(original_path) && record.status == "active" {
            record.status = "uninstalled".to_string();
            updated = true;
        }
    }

    if updated {
        if let Err(e) = save_history(&storage) {
            eprintln!("[viap][history] 卸载后更新迁移记录失败: {}", e);
        }
    }

    // 同步清理兜底元数据
    crate::storage::migrated_app_metadata::remove_migrated_app(original_path);
}

/// 清理单条损坏的迁移记录（broken_lost）
/// 适用于用户通过外部途径（非 Viap）卸载了应用后，历史记录仍残留的场景
/// 执行内容：删除残留 Junction → 删除空目标目录 → 标记记录为 ghost_cleaned
#[tauri::command]
pub fn cleanup_broken_record(history_id: String) -> Result<MigrationResult, String> {
    let mut storage = load_history();

    let record_index = storage
        .records
        .iter()
        .position(|r| r.id == history_id && r.status == "active")
        .ok_or(crate::i18n::text("未找到该迁移记录", "Migration record not found"))?;

    let record = storage.records[record_index].clone();
    let original = std::path::Path::new(&record.original_path);
    let target = std::path::Path::new(&record.target_path);

    // 目标目录含文件时仍可能是唯一可恢复的数据副本，清理记录前必须拒绝删除。
    if target.exists() && !is_empty_directory(target)? {
        return Ok(MigrationResult {
            success: false,
            message: crate::localized_format!("目标目录仍包含数据，已拒绝自动删除：{}\n\n请先恢复数据，确认无误后再清理迁移记录。",
                    "The destination still contains data: {}\n\nRestore the data and verify it before cleaning up the migration record.",
                record.target_path
            ),
            new_path: Some(record.target_path),
        });
    }

    // 删除 Junction（若仍存在）—— remove_dir 只删 Junction 本身，不跟踪目标；
    // 走带清属性入口，兼容继承只读属性的用户文件夹链接
    if crate::utils::is_junction(original) {
        let _ = crate::migration::remove_directory_link(original);
    }

    // 目标目录此时只能是空目录，删除不会触及任何数据文件。
    // 迁移过去的用户文件夹根目录可能带只读属性，删除前先清掉
    if target.exists() {
        let _ = crate::utils::set_shell_folder_attributes(target, 0);
        let _ = std::fs::remove_dir(target);
    }

    // 标记记录为 ghost_cleaned
    storage.records[record_index].status = "ghost_cleaned".to_string();
    save_history(&storage)?;

    // 同步清理兜底元数据
    crate::storage::migrated_app_metadata::remove_migrated_app(&record.original_path);

    Ok(MigrationResult {
        success: true,
        message: crate::localized_format!("已清理「{}」的迁移记录",
            "Removed migration record for “{}”", record.app_name),
        new_path: None,
    })
}

// ============================================================================
// 查询命令
// ============================================================================

/// 按记录 ID 更新状态
pub fn update_record_status_by_id(id: &str, new_status: &str) -> Result<(), String> {
    let mut storage = load_history();
    let found = storage.records.iter_mut().any(|r| {
        if r.id == id {
            r.status = new_status.to_string();
            true
        } else {
            false
        }
    });
    if !found {
        return Err(crate::localized_format!("未找到 ID 为 {} 的记录",
            "No record with ID {}", id));
    }
    save_history(&storage)
}

/// 获取活跃的迁移记录
#[tauri::command]
pub fn get_migration_history() -> Result<Vec<MigrationRecord>, String> {
    let storage = load_history();
    Ok(storage.records.into_iter().filter(|r| r.status == "active").collect())
}

/// 获取所有已迁移应用的原始路径列表
#[tauri::command]
pub fn get_migrated_paths() -> Result<Vec<String>, String> {
    let storage = load_history();
    Ok(storage.records.iter()
        .filter(|r| r.status == "active")
        .map(|r| r.original_path.clone())
        .collect())
}

/// 检查迁移记录的链接健康状态
#[tauri::command]
pub fn check_link_status(record_id: String) -> Result<LinkStatusResult, String> {
    let storage = load_history();

    let record = match storage.records.iter().find(|r| r.id == record_id && r.status == "active") {
        Some(r) => r,
        None => return Ok(LinkStatusResult {
            healthy: false, target_exists: false, is_junction: false,
            target_empty: false, original_exists: false,
            error: Some(crate::i18n::text("未找到该迁移记录", "Migration record not found").to_string()),
        }),
    };

    let original_path = Path::new(&record.original_path);
    let target_path = Path::new(&record.target_path);
    let is_junc = utils::is_junction(original_path);
    let target_exists = target_path.exists();
    let target_empty = target_exists && is_empty_directory(target_path).unwrap_or(false);
    let original_exists = original_path.exists() || is_junc;

    Ok(LinkStatusResult {
        healthy: is_junc && target_exists,
        target_exists, is_junction: is_junc, target_empty, original_exists, error: None,
    })
}

// ============================================================================
// 幽灵链接管理
// ============================================================================

/// 预览无效记录（只读扫描，不执行删除）
///
/// 统一检测三类损坏：
/// - target_missing：新盘目标路径已不存在，数据丢失
/// - junction_broken：原路径存在但不是 Junction，链接已断裂
/// - original_missing：原路径 Junction 已被手动删除，记录孤立
#[tauri::command]
pub fn preview_ghost_links() -> Result<GhostLinkPreview, String> {
    let storage = load_history();
    let mut entries = Vec::new();
    let mut total_size: u64 = 0;

    for record in &storage.records {
        if record.status != "active" { continue; }

        let original_path = Path::new(&record.original_path);
        let target_path = Path::new(&record.target_path);

        let target_missing = !target_path.exists();
        let junction_broken = original_path.exists() && !utils::is_junction(original_path);
        let original_missing = !original_path.exists() && !utils::is_junction(original_path);

        if target_missing || junction_broken || original_missing {
            let damage_type = if target_missing {
                "target_missing"
            } else if junction_broken {
                "junction_broken"
            } else {
                "original_missing"
            };

            entries.push(GhostLinkEntry {
                record_id: record.id.clone(),
                app_name: record.app_name.clone(),
                original_path: record.original_path.clone(),
                target_path: record.target_path.clone(),
                size: record.size,
                damage_type: damage_type.to_string(),
            });
            total_size += record.size;
        }
    }

    Ok(GhostLinkPreview { entries, total_size })
}

/// 清理无效记录
///
/// 覆盖三类损坏的清理：
/// - Junction 正常删除，非 Junction 普通目录拒绝删除（保护用户数据）并报错
/// - 原路径已消失的直接更新状态即可
#[tauri::command]
pub fn clean_ghost_links() -> Result<CleanupResult, String> {
    let mut storage = load_history();
    let mut cleaned_count = 0u32;
    let mut cleaned_size: u64 = 0;
    let mut errors: Vec<String> = Vec::new();

    for record in storage.records.iter_mut() {
        if record.status != "active" { continue; }

        let original_path = Path::new(&record.original_path);
        let target_path = Path::new(&record.target_path);

        // 目标盘暂时不在（移动硬盘未连接/盘符变化）≠ 数据丢失：
        // 此时 target_path.exists() 恒为假，按“目标缺失”清理会删掉 Junction，
        // 盘接回后数据虽在盘上但应用侧已无任何入口。盘不在场时跳过并提示。
        let target_drive_present = target_path
            .to_string_lossy()
            .chars()
            .next()
            .map(|drive| {
                if drive == '\\' {
                    true // UNC 路径没有盘符，按在场处理
                } else {
                    Path::new(&format!("{}:\\", drive.to_ascii_uppercase())).exists()
                }
            })
            .unwrap_or(true);
        if !target_drive_present {
            errors.push(crate::localized_format!("{} 的目标盘当前未连接，本次跳过清理：{}",
                    "The destination drive for {} is disconnected. Skipped cleanup: {}",
                record.app_name, record.target_path
            ));
            continue;
        }

        let target_missing = !target_path.exists();
        let junction_broken = original_path.exists() && !utils::is_junction(original_path);
        let original_missing = !original_path.exists() && !utils::is_junction(original_path);

        if !target_missing && !junction_broken && !original_missing {
            continue; // 健康记录，跳过
        }

        // 清理原路径（如果还存在）
        if original_path.exists() {
            if utils::is_junction(original_path) {
                // Junction → 正常删除（先清只读等属性，用户文件夹链接可能继承只读）
                if let Err(e) = crate::migration::remove_directory_link(original_path) {
                    errors.push(e);
                    continue;
                }
            } else {
                // 非 Junction 的普通目录 → 拒绝删除以保护数据，但仍清理记录
                // 场景：restore_app 已把数据移回但 Junction 实际是普通目录、或用户手动移回数据
                errors.push(crate::localized_format!("{} 的原路径 {} 是普通目录（非 Junction），已保留该目录并清理无效记录，请手动确认。\n\
                     提示：若需重新迁移到 {}，应用已支持覆盖残留目录",
                        "The original path for {} is now an ordinary folder: {}. Its contents were kept and the stale record was removed. Check the folder before making changes.\nTo migrate it to {} again, review any existing destination folder before overwriting it.",
                    record.app_name, record.original_path, record.target_path
                ));
                // 继续执行下方 status 更新，不 continue 阻塞
            }
        }
        // original_path 不存在 → 无需清理，直接更新状态

        record.status = "ghost_cleaned".to_string();
        cleaned_count += 1;
        cleaned_size += record.size;

        if record.record_type == MigrationRecordType::App {
            crate::storage::migrated_app_metadata::remove_migrated_app(&record.original_path);
        }
    }

    if cleaned_count > 0 || !errors.is_empty() {
        save_history(&storage)?;
    }

    Ok(CleanupResult { cleaned_count, cleaned_size, errors })
}

/// 重新迁移因应用更新而失效的迁移记录
///
/// 场景：应用在线更新时递归删除了 Junction 目标内容并在原位置重建了真实目录
/// （新版本），迁移记录因此检测为链接失效。此时原路径目录是完整的新版本数据，
/// 重新迁移到目标路径即可重建链接，数据不丢失。
///
/// 目标目录非空时需用户显式确认（force_overwrite=true），避免误删目标里的数据。
#[tauri::command]
pub async fn remigrate_ghost_link(
    history_id: String,
    force_overwrite: Option<bool>,
    state: tauri::State<'_, MigrationState>,
    app_handle: tauri::AppHandle,
) -> Result<MigrationResult, String> {
    use std::sync::atomic::Ordering;

    let force = force_overwrite.unwrap_or(false);

    let record = load_history()
        .records
        .iter()
        .find(|r| r.id == history_id && r.status == "active")
        .ok_or_else(|| crate::localized_format!("迁移记录不存在或已失效: {}",
            "Migration record is missing or invalid: {}", history_id))?
        .clone();

    let original_path = Path::new(&record.original_path);
    let target_path = Path::new(&record.target_path);

    // 校验：原路径必须是真实目录（应用更新后的新版本），不能是 Junction
    if !original_path.is_dir() {
        return Err(crate::localized_format!("原路径不存在，无法重新迁移：{}",
            "Original path does not exist. Cannot migrate again: {}", record.original_path));
    }
    if utils::is_junction(original_path) {
        return Err(crate::i18n::text("原路径仍是有效的目录链接，无需重新迁移。", "The original path is still a working directory link. No migration needed.").to_string());
    }

    // 目标目录非空且未确认 → 要求确认，避免误删目标里可能的数据
    let target_non_empty = target_path.exists()
        && std::fs::read_dir(target_path)
            .map(|mut it| it.next().is_some())
            .unwrap_or(false);
    if target_non_empty && !force {
        return Ok(MigrationResult {
            success: false,
            message: format!("TARGET_NOT_EMPTY_CONFIRM:{}", record.target_path),
            new_path: None,
        });
    }

    let target_parent = target_path
        .parent()
        .ok_or_else(|| crate::localized_format!("目标路径缺少父目录: {}",
            "Destination path has no parent folder: {}", record.target_path))?;
    if !target_parent.exists() {
        return Err(crate::localized_format!("目标盘目录不存在: {}",
            "Destination drive folder does not exist: {}", target_parent.display()));
    }

    // 先清掉旧兜底元数据：migrate_app 成功后内部会按 original_path 重新写入，
    // 若在 migrate_app 之后再清理反而会误删刚写入的新条目
    if record.record_type == MigrationRecordType::App {
        crate::storage::migrated_app_metadata::remove_migrated_app(&record.original_path);
    }

    state.cancel_flag.store(false, Ordering::SeqCst);
    // 与其他迁移/恢复入口共用同一把操作锁：重新迁移会删旧记录、写新记录，
    // 与恢复/其他迁移交叉执行会互相踩踏历史与迁移中断日志
    let _lock = match utils::try_acquire_operation_lock() {
        Ok(guard) => guard,
        Err(msg) => return Ok(MigrationResult {
            success: false, message: msg, new_path: None,
        }),
    };
    let cancel_flag = state.cancel_flag.clone();
    let source = record.original_path.clone();
    let target_parent_str = target_parent.to_string_lossy().to_string();
    let app_name = record.app_name.clone();
    let record_type = record.record_type;

    // 复用迁移引擎：force_overwrite 覆盖目标残留（空目录或用户已确认的目录）；
    // user_confirmed_warning=true 因为同一路径迁移时已确认过危险等级
    let result = tauri::async_runtime::spawn_blocking(move || {
        // 锁守卫移入阻塞线程，持有到迁移结束
        let _lock = _lock;
        crate::migration::migrate_app(
            app_name,
            source,
            target_parent_str,
            &cancel_flag,
            &app_handle,
            record_type,
            true,
            true,
        )
    })
    .await
    .map_err(|e| crate::localized_format!("重新迁移线程异常: {}",
        "Worker failed while migrating again: {}", e))??;

    if result.success {
        // migrate_app 已新建一条迁移记录并写盘；必须重新加载最新状态再删除
        // 旧的失效记录。不能复用 migrate_app 之前加载的快照，否则 save_history
        // 会用旧快照覆盖磁盘，把 migrate_app 刚写入的新记录冲掉。
        let mut storage = load_history();
        if let Some(idx) = storage.records.iter().position(|r| r.id == history_id) {
            storage.records.remove(idx);
        }
        save_history(&storage)?;

        // 与 lib.rs 的 migrate_app 命令一致：失效应用列表缓存，
        // 让应用管理模块刷新出「已迁移」状态
        if let Some(ref new_path) = result.new_path {
            crate::app_manager::cache::on_app_migrated(&record.original_path, new_path);
        }
    }

    Ok(result)
}

// ============================================================================
// 统计信息
// ============================================================================

/// 获取迁移统计信息
#[tauri::command]
pub fn get_migration_stats() -> Result<MigrationStats, String> {
    let storage = load_history();

    let mut total_migrated: u64 = 0;
    let mut active_count: u32 = 0;
    let mut restored_count: u32 = 0;
    let mut app_count: u32 = 0;
    let mut folder_count: u32 = 0;

    for record in &storage.records {
        match record.status.as_str() {
            "active" => {
                active_count += 1;
                total_migrated += record.size;
                if record.record_type == MigrationRecordType::LargeFolder {
                    folder_count += 1;
                } else {
                    app_count += 1;
                }
            }
            "restored" => { restored_count += 1; }
            _ => {}
        }
    }

    Ok(MigrationStats {
        total_space_saved: total_migrated,
        active_migrations: active_count,
        restored_count,
        app_migrations: app_count,
        folder_migrations: folder_count,
    })
}

// ============================================================================
// 记录删除
// ============================================================================

/// 删除单条迁移记录（只删记录，不动磁盘上的任何文件）
///
/// - `remove_backup`：是否同时把该记录从自动备份中删除。
///   默认 false —— 备份是误删记录后最后的恢复手段，保留它才能"删错了再导回来"。
///   注意删除记录时**不刷新镜像**，否则备份会跟着一起少掉这条记录，选项就失去意义。
#[tauri::command]
pub fn delete_migration_record(
    history_id: String,
    remove_backup: Option<bool>,
) -> Result<MigrationResult, String> {
    let mut storage = load_history();
    let index = storage
        .records
        .iter()
        .position(|record| record.id == history_id)
        .ok_or_else(|| crate::i18n::text("未找到该迁移记录", "Migration record not found").to_string())?;

    let record = storage.records.remove(index);
    save_history_without_mirror(&storage)?;

    // App 类型的兜底元数据同步移除，否则应用列表仍会按"已迁移"显示
    if record.record_type == MigrationRecordType::App {
        crate::storage::migrated_app_metadata::remove_migrated_app(&record.original_path);
    }

    let mut backup_note = crate::i18n::text("自动备份中仍保留这条记录，可通过「恢复迁移记录 → 从备份导入」找回。", "The automatic backup still contains this record. Recover it using Recover records → Import backup.");
    if remove_backup.unwrap_or(false) {
        crate::storage::mirror::remove_record_from_mirror(&history_id)?;
        if record.record_type == MigrationRecordType::App {
            crate::storage::mirror::remove_migrated_app_from_mirror(&record.original_path)?;
        }
        backup_note = crate::i18n::text("已同时从自动备份中删除该记录。", "The record was also deleted from the automatic backup.");
    }

    crate::app_manager::cache::invalidate();

    Ok(MigrationResult {
        success: true,
        message: crate::localized_format!("已删除「{}」的迁移记录。\n\n原路径与目标位置的文件都没有改动；{}",
                "Deleted the migration record for “{}”.\n\nFiles at the original and destination paths were preserved. {}",
            record.app_name, backup_note
        ),
        new_path: None,
    })
}

// ============================================================================
// 导入导出
// ============================================================================

/// 导出迁移历史记录到指定路径
#[tauri::command]
pub fn export_history(dest_path: String) -> Result<(), String> {
    let src = get_history_file_path();
    if !src.exists() {
        return Err(crate::i18n::text("历史记录文件不存在，请先执行迁移操作", "History file does not exist. Migrate an item first.").to_string());
    }
    fs::copy(&src, &dest_path).map_err(|e| crate::localized_format!("导出失败: {}",
        "Export failed: {}", e))?;
    Ok(())
}

/// 从指定路径导入并合并迁移历史记录（按 id 去重）
#[tauri::command]
pub fn import_history(src_path: String) -> Result<u32, String> {
    let import_path = Path::new(&src_path);
    if !import_path.exists() { return Err(crate::i18n::text("导入文件不存在", "Import file does not exist").to_string()); }

    let contents = fs::read_to_string(import_path)
        .map_err(|e| crate::localized_format!("读取导入文件失败: {}",
            "Could not read import file: {}", e))?;

    let imported: HistoryStorage = serde_json::from_str(&contents)
        .map_err(|e| crate::localized_format!("导入文件格式无效: {}",
            "Invalid import file format: {}", e))?;

    let mut current = load_history();
    let existing_ids: HashSet<String> = current.records.iter().map(|r| r.id.clone()).collect();

    let mut added: u32 = 0;
    for record in imported.records {
        if !existing_ids.contains(&record.id) {
            current.records.push(record);
            added += 1;
        }
    }

    if added > 0 { save_history(&current)?; }
    Ok(added)
}

// ============================================================================
// 应用还原
// ============================================================================

/// 恢复已迁移应用到原始位置
///
/// # 恢复流程
/// 0. 获取全局恢复锁（防止并发）
/// 1. 查找迁移记录
/// 2. 验证状态（目标存在、原路径为 Junction 或不存在）
/// 3. 空间检查（必须在删除 Junction 前执行）
/// 4. 删除 Junction（确认是 Reparse Point 才删除）
/// 5. 移动文件回原位置（失败时回滚重建 Junction）
/// 6. 更新记录状态
#[tauri::command]
pub async fn restore_app(history_id: String, app_handle: tauri::AppHandle) -> Result<MigrationResult, String> {
    #[cfg(windows)]
    {
        // GB 级目录复制不能跑在主线程上：非 async 的同步 command 在主线程执行，
        // 恢复期间整个 IPC 被阻塞，界面假死且无法取消。改为阻塞线程池执行，
        // 与 migrate_app / restore_large_folder 同模式。
        return tauri::async_runtime::spawn_blocking(move || {
            restore_app_windows(history_id, app_handle)
        })
        .await
        .map_err(|e| crate::localized_format!("恢复线程异常: {}",
            "Restore worker failed: {}", e))?;
    }

    #[cfg(not(windows))]
    {
        let _ = (history_id, app_handle);
        Ok(MigrationResult {
            success: false,
            message: crate::i18n::text("恢复功能仅支持 Windows 系统", "Restore is available only on Windows").to_string(),
            new_path: None,
        })
    }
}

/// 恢复流程主体：在阻塞线程池中执行，内部持有全局操作锁
#[cfg(windows)]
fn restore_app_windows(history_id: String, app_handle: tauri::AppHandle) -> Result<MigrationResult, String> {
    #[cfg(windows)]
    {
        // 步骤 0: 尝试获取操作锁，防止并发迁移/恢复任务互相干扰
        let _guard = match utils::try_acquire_operation_lock() {
            Ok(guard) => guard,
            Err(msg) => return Ok(MigrationResult {
                success: false, message: msg, new_path: None,
            }),
        };

        // 步骤 1: 查找记录
        let storage = load_history();

        let record_index = match storage.records.iter().position(|r| r.id == history_id && r.status == "active") {
            Some(i) => i,
            None => return Ok(MigrationResult {
                success: false,
                message: crate::i18n::text("未找到该迁移记录或已被恢复", "Migration record not found or already restored").to_string(),
                new_path: None,
            }),
        };

        let record = storage.records[record_index].clone();

        // 应用已被外部卸载后，原路径可能消失，目标目录也可能只剩空壳。
        // 此时不能创建空的原安装目录冒充恢复成功，先由后端更新记录并明确提示用户。
        if !Path::new(&record.original_path).exists()
            && !utils::is_junction(Path::new(&record.original_path))
            && (!Path::new(&record.target_path).exists()
                || is_empty_directory(Path::new(&record.target_path))?)
        {
            if let Some(result) = mark_record_without_recoverable_data(
                &history_id,
                crate::i18n::text("原安装目录已不存在，目标目录为空或已被卸载清理。", "The original installation folder is missing and the destination is empty or was removed during uninstall."),
            )? {
                return Ok(result);
            }
        }

        // 若记录类型为 LargeFolder，分发给大文件夹恢复逻辑
        // 统一入口使所有恢复操作都能正确更新 history 记录状态
        if record.record_type == MigrationRecordType::LargeFolder {
            drop(storage);
            return crate::folder_manager::restore_large_folder_by_history(
                history_id,
                record,
                app_handle,
            );
        }

        let original_path = Path::new(&record.original_path);
        let target_path = Path::new(&record.target_path);

        // 步骤 2: 验证状态
        if !target_path.exists() {
            return Ok(MigrationResult {
                success: false,
                message: crate::localized_format!("目标路径不存在: {}，可能已被手动删除",
                    "Destination does not exist: {}. It may have been deleted manually.", record.target_path),
                new_path: None,
            });
        }

        // 用 utils::is_junction 替代 symlink_metadata().is_symlink()
        // Windows Junction（目录联接）在 Rust 标准库中 is_symlink() 返回 false，
        // 而 symlink_dir 在未开启开发者模式时实际创建的是 Junction，导致无法恢复
        let is_junction = utils::is_junction(original_path);

        // 原路径存在但不是 Reparse Point → 真正的普通目录，拒绝恢复保护用户数据
        if original_path.exists() && !is_junction {
            // 原路径是普通目录，说明之前的恢复操作中断了（复制回原位部分成功）
            // 根据 target 是否还存在给出不同提示
            let target_still_exists = target_path.exists()
                && std::fs::read_dir(&target_path)
                    .map(|mut d| d.next().is_some())
                    .unwrap_or(false);

            let message = if target_still_exists {
                crate::localized_format!("上次恢复未完成：原路径 {} 是普通目录，目标 {} 仍有数据。请先备份两个目录。\n\n比较 {} 与 {}，将缺少的文件复制回原目录。验证恢复数据之前请保留 {}。请保留已恢复的原目录 {}，之后可在迁移记录中删除失效记录。",
                        "A previous restore did not finish. The original path {} is now an ordinary folder.\n\nThe destination {} still contains data. Back up both folders before reconciling them.\n\nCompare the contents of {} with {} and copy any missing files back to the original folder. Keep {} until you have verified the restored files. Keep the restored folder at {}. You can then remove the stale record from Migration History.",
                    record.original_path,
                    record.target_path,
                    record.target_path,
                    record.original_path,
                    record.target_path,
                    record.original_path,
                )
            } else {
                crate::localized_format!("原路径 {} 是普通目录（不是迁移创建的链接），且目标位置 {} 已无数据。\n\n\
                     数据可能已在原路径恢复完毕（上次恢复部分成功）。\n\
                     请检查 {} 目录内容是否完整，若完整则无需恢复。\n\
                     若内容不完整，请手动从备份恢复。",
                        "The original path {} is an ordinary folder and the destination {} has no data.\n\nA previous restore may have already returned your files. Check {} for completeness. If anything is missing, recover it from a backup.",
                    record.original_path,
                    record.target_path,
                    record.original_path,
                )
            };

            return Ok(MigrationResult {
                success: false,
                message,
                new_path: None,
            });
        }

        crate::migration::emit_progress(
            &app_handle,
            &record.original_path,
            0.0,
            "checking",
            crate::i18n::text("正在检查恢复条件...", "Checking restore requirements..."),
            0,
            record.size,
        );

        // 步骤 3.5: 进程占用检测（必须在删除 Junction 之前）
        // 应用运行中会导致复制/清理失败，提前拒绝可以避免进入恢复半程状态
        // 提前检测并拒绝，不动任何文件，是最安全的策略
        {
            let mut sys = sysinfo::System::new_all();
            sys.refresh_all();
            // Junction 透明：进程 exe 路径实际指向 target，但 os 层面以 original_path 上报
            // 同时检测 original_path 和 target_path 前缀，覆盖两种上报方式。
            // 前缀比较必须带路径分隔符边界，否则 C:\apps\foo 会误匹配 C:\apps\foobar\game.exe
            let original_prefix = format!(
                "{}\\",
                record.original_path.trim_end_matches('\\').to_lowercase().replace('/', "\\")
            );
            let target_prefix = format!(
                "{}\\",
                record.target_path.trim_end_matches('\\').to_lowercase().replace('/', "\\")
            );
            let running: Vec<String> = sys.processes().values()
                .filter_map(|p| {
                    p.exe().and_then(|exe| {
                        let exe_lower = exe.to_string_lossy().to_lowercase();
                        if exe_lower.starts_with(&original_prefix)
                            || exe_lower.starts_with(&target_prefix)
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
                    message: crate::localized_format!("检测到以下程序正在运行，请关闭后重试：\n{}\n\n\
                         恢复前必须关闭应用，否则文件移动可能失败并导致数据损坏。",
                            "The following processes are running. Close them and try again:\n{}\n\nClose the app before restoring to avoid failed moves or corrupted data.",
                        running.join(crate::i18n::text("、", ", "))
                    ),
                    new_path: None,
                });
            }
        }

        let restore_result = crate::migration::restore_directory_with_progress(
            original_path,
            target_path,
            &record.original_path,
            &app_handle,
            // 应用恢复后要能重新在沙箱里启动，补一次读取权限
            true,
        )?;

        // 步骤 6: 更新记录
        // 恢复复制可能耗时数分钟，期间历史文件可能已被后台体积扫描等其他写入者更新；
        // 用开始时加载的旧快照整体写回会冲掉那些更新，必须按 id 重新加载后再改
        update_record_status_by_id(&record.id, "restored")?;

        // 同步移除兜底元数据，避免恢复后仍显示为"已迁移"
        crate::storage::migrated_app_metadata::remove_migrated_app(&record.original_path);

        let mut message = crate::localized_format!("恢复成功！应用 {} 已从 {} 恢复到 {}（{}）",
                "Restored {} from {} to {} ({})",
            record.app_name,
            record.target_path,
            record.original_path,
            crate::migration::format_bytes(restore_result.restored_size)
        );
        if let Some(warning) = restore_result.cleanup_warning {
            message.push_str(&format!("\n\n{}", warning));
        }

        Ok(MigrationResult {
            success: true,
            message,
            new_path: Some(record.original_path),
        })
    }

    #[cfg(not(windows))]
    {
        Ok(MigrationResult {
            success: false,
            message: crate::i18n::text("恢复功能仅支持 Windows 系统", "Restore is available only on Windows").to_string(),
            new_path: None,
        })
    }
}

// ============================================================================
// 工具命令
// ============================================================================

/// 在文件资源管理器中打开数据目录
#[tauri::command]
pub fn open_data_dir() -> Result<(), String> {
    let data_dir = ensure_data_dir();
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(data_dir.to_string_lossy().as_ref())
            .spawn()
            .map_err(|e| crate::localized_format!("无法打开资源管理器: {}",
                "Could not open Explorer: {}", e))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new("open")
            .arg(data_dir.to_string_lossy().as_ref())
            .spawn()
            .map_err(|e| crate::localized_format!("无法打开文件管理器: {}",
                "Could not open file manager: {}", e))?;
    }
    Ok(())
}

/// 在资源管理器中打开指定文件夹
#[tauri::command]
pub fn open_folder(path: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        let path_obj = Path::new(&path);
        if !path_obj.exists() {
            return Err(crate::localized_format!("路径不存在: {}",
                "Path does not exist: {}", path));
        }

        let result = if path_obj.is_dir() {
            std::process::Command::new("explorer").arg(&path).spawn()
        } else {
            std::process::Command::new("explorer")
                .arg("/select,").arg(&path).spawn()
        };

        result.map(|_| ()).map_err(|e| crate::localized_format!("打开文件夹失败: {}",
            "Could not open folder: {}", e))
    }

    #[cfg(not(windows))]
    { Err(crate::i18n::text("此功能仅支持 Windows 系统", "This feature is available only on Windows").to_string()) }
}
