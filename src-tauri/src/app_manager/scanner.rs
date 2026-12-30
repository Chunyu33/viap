// 应用扫描模块 — AppScanner 架构
//
// 三级检索模型（Tier 1 → 2 → 3）：
//   Tier 1: 深度注册表解析（命中率 ~85%，<200ms）
//   Tier 2: LNK 快捷方式解析（命中率 ~10%，<300ms）
//   Tier 3: 受限文件系统扫描（命中率 ~5%，<500ms）
//
// 噪声消减：PE 元数据校验 + Shannon 熵值检测 + 硬黑名单 + 系统组件过滤
// 性能：rayon 并行化 + 延迟大小计算 + MTime 增量缓存 + 提前终止

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Serialize;
use tauri::Emitter;

use crate::models::{InstalledApp, ProcessLockResult};
use crate::app_manager::disk_scan_policy::DiskScanPolicy;
use rayon::prelude::*;
use sysinfo::System;

// ============================================================================
// 常量
// ============================================================================

/// 注册表扫描结果缓存 TTL（秒）
const REGISTRY_CACHE_TTL_SECS: u64 = 30;
/// 熵值阈值：Shannon 熵 >= 此值视为随机文件名
const ENTROPY_THRESHOLD: f64 = 3.5;
/// 手动全量扫描的应用数阈值，达到后跳过低收益的文件系统扫描
const EARLY_EXIT_APP_COUNT: usize = 1000;
/// 评分阈值
const SCORE_THRESHOLD: f32 = 0.35;

/// 平台启动器 exe：其快捷方式只是启动游戏的入口，目标目录是客户端而非游戏本体
#[cfg(windows)]
const PLATFORM_LAUNCHER_EXES: &[&str] = &["steam.exe"];

lazy_static::lazy_static! {
    /// 缓存的下载目录路径
    static ref DOWNLOADS_DIR_LOWER: Option<String> =
        dirs::download_dir().map(|p| p.to_string_lossy().to_lowercase());
}

#[cfg(windows)]
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
#[cfg(windows)]
use winreg::RegKey;
#[cfg(windows)]
use winreg::HKEY;

// ============================================================================
// 流式扫描事件类型
// ============================================================================

/// 流式扫描进度事件 payload
/// 事件名：`scan-progress`
#[derive(Debug, Clone, Serialize)]
pub struct ScanProgressEvent {
    /// 当前阶段："snapshot" | "tier1" | "tier2" | "tier3" | "icons" | "sizes" | "sizes_done" | "done"
    pub phase: String,
    /// 本批新增应用列表（增量，不含历史已推送的）
    pub apps: Vec<InstalledApp>,
    /// 图标批次更新：仅 phase="icons" 时有值
    pub icon_updates: Vec<IconUpdate>,
    /// 大小批次更新：仅 phase="sizes" 时有值
    pub size_updates: Vec<SizeUpdate>,
    /// 当前累计应用总数（含本批）
    pub total_count: usize,
    /// 是否为最终完成事件
    pub is_final: bool,
}

/// 单个图标更新
#[derive(Debug, Clone, Serialize)]
pub struct IconUpdate {
    pub install_location: String,
    pub icon_base64: String,
    pub icon_url: String,
}

/// 单个应用大小更新
#[derive(Debug, Clone, Serialize)]
pub struct SizeUpdate {
    pub install_location: String,
    /// 目录大小，单位 KB
    pub size_kb: u64,
}

/// 扫描性能指标事件 payload
/// 事件名：`scan-performance`，前端 debug 面板临时展示各阶段耗时。
#[derive(Debug, Clone, Serialize)]
pub struct ScanPerformanceEvent {
    pub phase: String,
    pub elapsed_ms: u128,
    pub total_count: usize,
}

/// 启动扫描提示，前端用它向用户解释为何需要手动刷新。
#[derive(Debug, Clone, Serialize)]
pub struct ScanNoticeEvent {
    pub code: String,
    pub message: String,
}

// ============================================================================
// AppScanner 结构体
// ============================================================================

/// 应用扫描器——封装三级检索模型、缓存与增量扫描能力
pub struct AppScanner {
    /// 上次全量扫描完成时间
    last_full_scan: std::sync::Mutex<Option<Instant>>,
    /// 注册表扫描结果缓存（30s TTL）
    registry_cache: std::sync::Mutex<Option<(Instant, Vec<InstalledApp>)>>,
}

impl AppScanner {
    pub fn new() -> Self {
        Self {
            last_full_scan: std::sync::Mutex::new(None),
            registry_cache: std::sync::Mutex::new(None),
        }
    }

    /// 全量扫描：Tier 1 → Tier 2 → Tier 3
    pub fn scan_all(&self) -> Result<Vec<InstalledApp>, String> {
        let total_start = Instant::now();

        // Tier 1：深度注册表解析
        let t1_start = Instant::now();
        let mut apps = self.scan_registry_deep()?;
        let t1_ms = t1_start.elapsed().as_millis();
        orbit_log!("INFO", "scanner", "Tier1 注册表扫描完成: {} 个应用, {}ms", apps.len(), t1_ms);

        // Tier 2：LNK 快捷方式解析（始终执行——准确度极高、耗时极短）
        let existing_paths: HashSet<String> = apps
            .iter()
            .map(|a| normalize_path(&a.install_location))
            .collect();

        let t2_start = Instant::now();
        let lnk_apps = self.scan_lnk_shortcuts(&existing_paths);
        let t2_ms = t2_start.elapsed().as_millis();
        orbit_log!("INFO", "scanner", "Tier2 LNK扫描完成: {} 个应用, {}ms", lnk_apps.len(), t2_ms);

        let mut existing_paths: HashSet<String> = existing_paths
            .into_iter()
            .chain(lnk_apps.iter().map(|a| normalize_path(&a.install_location)))
            .collect();
        // 迁移后安装路径变为目录联接，将联接目标物理路径也加入已知集合
        // 避免 Tier3 在目标盘重新发现同一应用导致重复条目
        let symlink_targets: Vec<String> = existing_paths
            .iter()
            .filter_map(|p| {
                let path = Path::new(p);
                if path.is_symlink() {
                    std::fs::read_link(path).ok()
                        .map(|t| normalize_path(&t.to_string_lossy()))
                } else {
                    None
                }
            })
            .collect();
        for target in symlink_targets {
            existing_paths.insert(target);
        }
        apps.extend(lnk_apps);

        // 提前终止：注册表覆盖足够多应用时仅跳过 Tier 3 文件系统扫描
        if apps.len() >= EARLY_EXIT_APP_COUNT {
            orbit_log!("INFO", "scanner", "应用数 >= {}，跳过 Tier3 文件系统扫描", EARLY_EXIT_APP_COUNT);
            apps.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
            self.extract_icons_parallel(&mut apps);
            // 并行计算目录大小
            apps.par_iter_mut().for_each(|app| {
                let dir = std::path::Path::new(&app.install_location);
                if dir.exists() {
                    app.estimated_size = app_dir_size_kb(dir);
                }
            });
            // 写入缓存
            if let Ok(mut cache) = self.registry_cache.lock() {
                *cache = Some((Instant::now(), apps.clone()));
            }
            *self.last_full_scan.lock().unwrap() = Some(Instant::now());
            orbit_log!("INFO", "scanner", "全量扫描完成(提前终止): {}ms", total_start.elapsed().as_millis());
            return Ok(apps);
        }

        // Tier 3：受限文件系统扫描
        let t3_start = Instant::now();
        let fs_apps = self.scan_filesystem_constrained(
            &existing_paths,
            &DiskScanPolicy::for_scan(false),
        );
        let t3_ms = t3_start.elapsed().as_millis();
        orbit_log!("INFO", "scanner", "Tier3 文件系统扫描完成: {} 个应用, {}ms", fs_apps.len(), t3_ms);
        apps.extend(fs_apps);

        // 后处理：去重、排序、图标、缓存
        dedup_subdirectory_apps(&mut apps);
        apps.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
        self.extract_icons_parallel(&mut apps);
        // 并行计算目录大小，避免前端通过 100+ 次 IPC 逐个获取
        apps.par_iter_mut().for_each(|app| {
            let dir = std::path::Path::new(&app.install_location);
            if dir.exists() {
                app.estimated_size = app_dir_size_kb(dir);
            }
        });

        // 写入缓存
        if let Ok(mut cache) = self.registry_cache.lock() {
            *cache = Some((Instant::now(), apps.clone()));
        }
        *self.last_full_scan.lock().unwrap() = Some(Instant::now());

        orbit_log!("INFO", "scanner", "全量扫描完成: {} 个应用, 总耗时 {}ms", apps.len(), total_start.elapsed().as_millis());
        Ok(apps)
    }

    /// 流式全量扫描：每个 Tier 完成后立即通过 Tauri 事件推送，不等待全部完成
    ///
    /// 事件名：`scan-progress`，payload：`ScanProgressEvent`
    ///
    /// 流程：
    /// 1. Tier 1 注册表扫描完成 → emit phase="tier1"，apps=注册表应用列表
    /// 2. Tier 2 LNK 扫描完成  → emit phase="tier2"，apps=LNK 新增应用（去重后）
    /// 3. Tier 3 文件系统扫描完成（若未提前终止）→ emit phase="tier3"，apps=FS 新增应用
    /// 4. 图标提取（全部应用，分批，每批 20 个）→ 每批 emit phase="icons"
    /// 5. 完成 → emit phase="done"，is_final=true
    ///
    /// 同时将最终结果写入内存缓存（通过 cache 模块的全局 APP_CACHE）
    pub fn scan_all_streaming(&self, app_handle: &tauri::AppHandle, use_snapshot: bool) -> Result<Vec<InstalledApp>, String> {
        let total_start = Instant::now();
        let mut all_apps: Vec<InstalledApp> = Vec::new();

        if use_snapshot {
            if let Some(snapshot_apps) = crate::app_manager::snapshot::load_snapshot() {
                let _ = app_handle.emit("scan-progress", ScanProgressEvent {
                    phase: "snapshot".to_string(),
                    apps: snapshot_apps.clone(),
                    icon_updates: vec![],
                    size_updates: vec![],
                    total_count: snapshot_apps.len(),
                    is_final: false,
                });
                let _ = app_handle.emit("scan-performance", ScanPerformanceEvent {
                    phase: "snapshot".to_string(),
                    elapsed_ms: total_start.elapsed().as_millis(),
                    total_count: snapshot_apps.len(),
                });
            }
        }

        // ── Tier 1：注册表 ──────────────────────────────────────────────
        let t1_apps = self.scan_registry_deep()?;
        orbit_log!("INFO", "scanner", "Tier1 完成: {} 个, {}ms", t1_apps.len(), total_start.elapsed().as_millis());

        let _ = app_handle.emit("scan-progress", ScanProgressEvent {
            phase: "tier1".to_string(),
            apps: t1_apps.clone(),
            icon_updates: vec![],
            size_updates: vec![],
            total_count: t1_apps.len(),
            is_final: false,
        });
        let _ = app_handle.emit("scan-performance", ScanPerformanceEvent {
            phase: "tier1".to_string(),
            elapsed_ms: total_start.elapsed().as_millis(),
            total_count: t1_apps.len(),
        });

        all_apps.extend(t1_apps);

        // ── Tier 2：LNK 快捷方式 ────────────────────────────────────────
        let mut existing_paths: HashSet<String> = all_apps
            .iter()
            .map(|a| normalize_path(&a.install_location))
            .collect();

        // 解析 symlink 目标，防止 Tier3 在目标盘重复发现
        let symlink_targets: Vec<String> = existing_paths
            .iter()
            .filter_map(|p| {
                let path = std::path::Path::new(p);
                if path.is_symlink() {
                    std::fs::read_link(path).ok()
                        .map(|t| normalize_path(&t.to_string_lossy()))
                } else { None }
            })
            .collect();
        for t in symlink_targets { existing_paths.insert(t); }

        let t2_apps = self.scan_lnk_shortcuts(&existing_paths);
        orbit_log!("INFO", "scanner", "Tier2 完成: {} 个新应用", t2_apps.len());

        let _ = app_handle.emit("scan-progress", ScanProgressEvent {
            phase: "tier2".to_string(),
            apps: t2_apps.clone(),
            icon_updates: vec![],
            size_updates: vec![],
            total_count: all_apps.len() + t2_apps.len(),
            is_final: false,
        });
        let _ = app_handle.emit("scan-performance", ScanPerformanceEvent {
            phase: "tier2".to_string(),
            elapsed_ms: total_start.elapsed().as_millis(),
            total_count: all_apps.len() + t2_apps.len(),
        });

        for app in &t2_apps {
            existing_paths.insert(normalize_path(&app.install_location));
        }
        all_apps.extend(t2_apps);

        // ── Tier 3：文件系统扫描 ──────────────────────────────────────
        // 仅在应用数量已足够时跳过 Tier3，磁盘介质差异由 DiskScanPolicy 单独处理。
        let disk_scan_policy = DiskScanPolicy::for_scan(use_snapshot);
        let skip_tier3 = all_apps.len() >= EARLY_EXIT_APP_COUNT;
        if !skip_tier3 && disk_scan_policy.has_deferred_mounts() {
            let deferred_mounts = disk_scan_policy.deferred_mount_labels().join(crate::i18n::text("、", ", "));
            let _ = app_handle.emit("scan-notice", ScanNoticeEvent {
                code: "NON_SYSTEM_DRIVES_SCAN_DEFERRED".to_string(),
                message: crate::localized_format!("机械硬盘冷启动跳过：已暂时跳过 {} 的深度扫描。当前首页先显示注册表、快捷方式和常见软件目录；如需完整识别这些盘中的应用，请点击首页刷新按钮手动刷新。",
                        "Skipped the initial deep scan of {} to reduce hard drive startup time. Apps from the registry, shortcuts, and common installation folders are shown. Use Refresh on the Apps page to scan these drives fully.",
                    deferred_mounts
                ),
            });
        }
        if !skip_tier3 {
            let t3_apps = self.scan_filesystem_constrained(&existing_paths, &disk_scan_policy);
            orbit_log!("INFO", "scanner", "Tier3 完成: {} 个新应用", t3_apps.len());

            let _ = app_handle.emit("scan-progress", ScanProgressEvent {
                phase: "tier3".to_string(),
                apps: t3_apps.clone(),
                icon_updates: vec![],
            size_updates: vec![],
                total_count: all_apps.len() + t3_apps.len(),
                is_final: false,
            });
            let _ = app_handle.emit("scan-performance", ScanPerformanceEvent {
                phase: "tier3".to_string(),
                elapsed_ms: total_start.elapsed().as_millis(),
                total_count: all_apps.len() + t3_apps.len(),
            });

            all_apps.extend(t3_apps);
        } else {
            orbit_log!("INFO", "scanner", "跳过 Tier3（应用数 {} >= {}）", all_apps.len(), EARLY_EXIT_APP_COUNT);
            let _ = app_handle.emit("scan-progress", ScanProgressEvent {
                phase: "tier3".to_string(),
                apps: vec![],
                icon_updates: vec![],
            size_updates: vec![],
                total_count: all_apps.len(),
                is_final: false,
            });
            let _ = app_handle.emit("scan-performance", ScanPerformanceEvent {
                phase: "tier3_skipped".to_string(),
                elapsed_ms: total_start.elapsed().as_millis(),
                total_count: all_apps.len(),
            });
        }

        // 后处理（去重、排序）——在图标提取前完成
        dedup_subdirectory_apps(&mut all_apps);
        all_apps.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));

        // 兜底补全：扫描器遗漏的已迁移绿色/便携软件（无注册表条目）
        // get_or_scan() 有此步骤，scan_all_streaming() 也必须对称执行，
        // 否则这些应用在初始加载时缺失，仅在手动刷新后才出现
        {
            let existing: HashSet<String> = all_apps
                .iter()
                .map(|a| a.install_location.to_lowercase())
                .collect();
            let failsafe = crate::storage::migrated_app_metadata::generate_failsafe_apps(&existing);
            all_apps.extend(failsafe);
        }
        // 兜底应用可能导致排序变化，重新排序
        all_apps.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
        crate::app_manager::snapshot::attach_icon_urls(&mut all_apps);

        // ── 写入内存缓存（图标通过后续后台线程补充）─────────────────
        if let Ok(mut cache) = self.registry_cache.lock() {
            *cache = Some((Instant::now(), all_apps.clone()));
        }
        *self.last_full_scan.lock().unwrap() = Some(Instant::now());

        // ── 完成事件：立即发出，不等待图标提取 ────────────────────────
        // 冷启动/休眠唤醒时 ExtractIconExW 每次耗费 10-50ms，100+ 个应
        // 用串行提取可将 done 推迟 2s。改为先发 done 让前端 300ms 内看到
        // 列表，图标和大小在后台线程异步填入。
        let _ = app_handle.emit("scan-progress", ScanProgressEvent {
            phase: "done".to_string(),
            apps: vec![],
            icon_updates: vec![],
            size_updates: vec![],
            total_count: all_apps.len(),
            is_final: true,
        });
        let _ = app_handle.emit("scan-performance", ScanPerformanceEvent {
            phase: "done".to_string(),
            elapsed_ms: total_start.elapsed().as_millis(),
            total_count: all_apps.len(),
        });

        // ── 图标后台线程：done 之后 rayon 并行提取，不阻塞列表 ────────
        let apps_for_icons = all_apps.clone();
        let handle_for_icons = app_handle.clone();
        std::thread::spawn(move || {
            let icon_batch_size = 20;
            let total = apps_for_icons.len();
            for chunk in apps_for_icons.chunks(icon_batch_size) {
                // rayon 并行提取本批图标，冷启动利用多核加速 3-4 倍
                let updates: Vec<IconUpdate> = chunk
                    .par_iter()
                    .filter_map(|app| {
                        // 后台线程只负责预热磁盘/内存缓存；前端通过 icon_url 懒加载真实 PNG，
                        // 避免把几十个 Base64 图标通过 IPC 一次次推送给 WebView。
                        // display_icon 提取失败时回退到安装目录候选（ico / 主程序 exe）
                        let (_, icon_path) = resolve_app_icon(app);
                        if icon_path.is_empty() { return None; }
                        let icon_url = crate::app_manager::snapshot::icon_url_for_path(&icon_path);
                        if icon_url.is_empty() { return None; }
                        Some(IconUpdate {
                            install_location: app.install_location.clone(),
                            icon_base64: String::new(),
                            icon_url,
                        })
                    })
                    .collect();
                if !updates.is_empty() {
                    let _ = handle_for_icons.emit("scan-progress", ScanProgressEvent {
                        phase: "icons".to_string(),
                        apps: vec![],
                        icon_updates: updates,
                        size_updates: vec![],
                        total_count: total,
                        is_final: false,
                    });
                }
                // 与大小线程错开磁盘 IO
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let _ = handle_for_icons.emit("scan-performance", ScanPerformanceEvent {
                phase: "icons_done".to_string(),
                elapsed_ms: total_start.elapsed().as_millis(),
                total_count: total,
            });
        });

        // ── 大小后台线程（冷启动自适应批次）───────────────────────────
        // 冷启动磁盘 IO 慢，缩小并发批次并延长间隔，避免 IO 队列堆积
        // Phase 1: 速发缓存值（SWR 策略） → Phase 2: 后台重算真实大小
        let apps_for_sizes = all_apps.clone();
        let handle_for_sizes = app_handle.clone();
        std::thread::spawn(move || {
            let cold = system_uptime_secs() < 120;
            let batch_size = if cold { 4 } else { 8 };
            let sleep_ms = if cold { 150 } else { 50 };

            let mut ordered = apps_for_sizes;
            ordered.sort_by_key(|a| {
                if a.install_location.to_uppercase().starts_with("C:") { 1u8 } else { 0u8 }
            });
            let total = ordered.len();

            // ── Phase 1: 速发缓存值，让前端秒显大小 ──────────────────
            {
                if let Ok(mut cache) = crate::storage::size_cache::SIZE_CACHE.lock() {
                    let cached: Vec<SizeUpdate> = ordered
                        .iter()
                        .filter_map(|app| {
                            // 平台客户端根目录不沿用旧缓存：旧版本缓存的是整个游戏库大小，
                            // 等 Phase 2 按排除游戏库后的口径重算并覆盖
                            if !app.install_location.is_empty()
                                && is_platform_client_root(std::path::Path::new(&app.install_location))
                            {
                                return None;
                            }
                            cache.get(&app.install_location).map(|bytes| SizeUpdate {
                                install_location: app.install_location.clone(),
                                size_kb: bytes / 1024,
                            })
                        })
                        .collect();
                    if !cached.is_empty() {
                        let _ = handle_for_sizes.emit("scan-progress", ScanProgressEvent {
                            phase: "sizes".to_string(),
                            apps: vec![],
                            icon_updates: vec![],
                            size_updates: cached,
                            total_count: total,
                            is_final: false,
                        });
                    }
                }
            }

            // ── Phase 2: 后台重算真实大小，有变化则更新缓存 ──────────
            for chunk in ordered.chunks(batch_size) {
                let updates: Vec<SizeUpdate> = chunk
                    .par_iter()
                    .map(|app| {
                        let dir = std::path::Path::new(&app.install_location);
                        let size_kb = if dir.exists() {
                            app_dir_size_kb(dir)
                        } else {
                            0
                        };
                        SizeUpdate { install_location: app.install_location.clone(), size_kb }
                    })
                    .collect();
                if !updates.is_empty() {
                    // 回写缓存（emit 前引用 updates，避免 clone）
                    if let Ok(mut cache) = crate::storage::size_cache::SIZE_CACHE.lock() {
                        for u in &updates {
                            if u.size_kb > 0 {
                                cache.set(&u.install_location, u.size_kb * 1024);
                            }
                        }
                    }
                    let _ = handle_for_sizes.emit("scan-progress", ScanProgressEvent {
                        phase: "sizes".to_string(),
                        apps: vec![],
                        icon_updates: vec![],
                        size_updates: updates,
                        total_count: total,
                        is_final: false,
                    });
                }
                std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
            }
            // 一次性刷盘（不在批量中频繁 IO）
            if let Ok(mut cache) = crate::storage::size_cache::SIZE_CACHE.lock() {
                cache.flush();
            }
            let _ = handle_for_sizes.emit("scan-progress", ScanProgressEvent {
                phase: "sizes_done".to_string(),
                apps: vec![],
                icon_updates: vec![],
                size_updates: vec![],
                total_count: total,
                is_final: false,
            });
            let _ = handle_for_sizes.emit("scan-performance", ScanPerformanceEvent {
                phase: "sizes_done".to_string(),
                elapsed_ms: total_start.elapsed().as_millis(),
                total_count: total,
            });
        });

        crate::app_manager::snapshot::save_snapshot(&all_apps);
        orbit_log!("INFO", "scanner", "流式扫描完成: {} 个应用, 总耗时 {}ms", all_apps.len(), total_start.elapsed().as_millis());
        Ok(all_apps)
    }

    /// 增量扫描：仅重新扫描注册表（若 TTL 过期），保留 Tier2/3 缓存
    #[allow(dead_code)]
    pub fn scan_incremental(&self) -> Result<Vec<InstalledApp>, String> {
        // 命中缓存则直接返回
        if let Ok(cache) = self.registry_cache.lock() {
            if let Some((timestamp, cached)) = cache.as_ref() {
                if timestamp.elapsed().as_secs() < REGISTRY_CACHE_TTL_SECS {
                    return Ok(cached.clone());
                }
            }
        }
        self.scan_all()
    }

    /// Tier 1：深度注册表解析
    #[cfg(windows)]
    fn scan_registry_deep(&self) -> Result<Vec<InstalledApp>, String> {
        let mut apps: Vec<InstalledApp> = Vec::new();

        let registry_paths: [(HKEY, &str, &str); 4] = [
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", "HKLM"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall", "HKLM"),
            (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", "HKCU"),
            (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall", "HKCU"),
        ];

        // 并行读取 4 个注册表路径
        let results: Vec<Vec<InstalledApp>> = registry_paths
            .par_iter()
            .filter_map(|(hkey, base_path, hive_name)| {
                self.scan_registry_path(*hkey, base_path, hive_name).ok()
            })
            .collect();

        for mut result in results {
            apps.append(&mut result);
        }

        // 按"名称+路径"去重
        let mut seen: HashSet<(String, String)> = HashSet::new();
        apps.retain(|app| {
            seen.insert((app.display_name.clone(), normalize_path(&app.install_location)))
        });

        Ok(apps)
    }

    /// 扫描单个注册表路径
    /// 先收集子键名（避免 winreg 句柄跨线程竞争），再用 rayon 并行解析
    #[cfg(windows)]
    fn scan_registry_path(&self, hkey: HKEY, base_path: &str, hive_name: &str) -> Result<Vec<InstalledApp>, String> {
        let uninstall_key = RegKey::predef(hkey)
            .open_subkey(base_path)
            .map_err(|e| crate::localized_format!("打开注册表路径失败 {}: {}",
                "Could not open registry path {}: {}", base_path, e))?;

        // 先收集所有子键名（顺序 IO，冷启动时注册表句柄打开比热启动慢 2-3 倍）
        let sub_key_names: Vec<String> = uninstall_key.enum_keys().flatten().collect();

        // 并行解析每个子键：CPU 密集的字段校验、PE 检测、熵值计算
        // 每个 rayon 线程独立打开子键（RegKey 不跨线程传递），无竞争
        let base_path_owned = base_path.to_string();
        let apps: Vec<InstalledApp> = sub_key_names
            .par_iter()
            .filter_map(|subkey_name| {
                let full_path = format!("{}\\{}", base_path_owned, subkey_name);
                let subkey = RegKey::predef(hkey).open_subkey(&full_path).ok()?;

                let display_name: String = subkey.get_value("DisplayName").unwrap_or_default();
                if display_name.is_empty() { return None; }
                if is_system_component(&display_name) { return None; }

                let install_location = match resolve_install_location_from_registry(&subkey) {
                    ResolvedInstallLocation::Verified(loc) => loc,
                    // 位置不可信（典型：工具把绿色单文件所在合集目录登记为安装位置）。
                    // 应用保留展示：卸载仍走注册表记录，但不统计体积、不提供迁移。
                    ResolvedInstallLocation::Unverified => String::new(),
                    ResolvedInstallLocation::NotFound => return None,
                };

                // 位置未知的条目跳过目录级过滤：空路径会被容器/盘符根判定误命中
                if !install_location.is_empty() {
                    // 双重保险：防止 resolve_install_location_from_registry 边缘情况（如注册表
                    // InstallLocation 填了容器目录且 format 差异导致 is_container_directory 漏网）
                    if is_container_directory(Path::new(&install_location)) {
                        return None;
                    }

                    let loc_lower = install_location.to_lowercase();
                    if loc_lower.contains("\\windowsapps\\")
                        || loc_lower.contains("\\program files\\windowsapps")
                        || loc_lower.contains("\\program files (x86)\\windowsapps")
                    { return None; }

                    let install_path = Path::new(&install_location);
                    if !install_path.exists() {
                        let is_symlink = install_path.symlink_metadata()
                            .map(|m| m.file_type().is_symlink())
                            .unwrap_or(false);
                        if !is_symlink { return None; }
                    }
                }

                let display_icon: String = subkey.get_value("DisplayIcon").unwrap_or_default();
                let publisher: String = subkey.get_value("Publisher").unwrap_or_default();
                let estimated_size: u64 =
                    subkey.get_value::<u32, _>("EstimatedSize").unwrap_or(0) as u64;

                let effective_icon = validate_display_icon(&display_icon);
                let install_location = install_location.trim_end_matches(['\\', '/']).to_string();
                let registry_path = format!("{}\\{}\\{}", hive_name, base_path_owned, subkey_name);
                let icon_path = if effective_icon.is_empty() {
                    String::new()
                } else {
                    effective_icon
                };

                Some(InstalledApp {
                    display_name,
                    install_location,
                    display_icon: icon_path,
                    estimated_size,
                    icon_base64: String::new(),
                    icon_url: String::new(),
                    registry_path,
                    publisher,
                })
            })
            .collect();

        Ok(apps)
    }

    /// Tier 2：LNK 快捷方式解析
    #[cfg(windows)]
    fn scan_lnk_shortcuts(&self, existing_paths: &HashSet<String>) -> Vec<InstalledApp> {
        let lnk_dirs = collect_lnk_search_dirs();
        let mut apps: Vec<InstalledApp> = Vec::new();
        let mut seen: HashSet<String> = existing_paths.clone();

        // 并行扫描各 LNK 目录（深度 5，覆盖 Programs\Tencent\WeChat\ 等嵌套）
        let results: Vec<Vec<InstalledApp>> = lnk_dirs
            .par_iter()
            .map(|dir| self.scan_lnk_dir(dir, 0, 5, &seen))
            .collect();

        for result in results {
            for app in result {
                let key = normalize_path(&app.install_location);
                if !seen.contains(&key) {
                    seen.insert(key);
                    apps.push(app);
                }
            }
        }

        apps
    }

    /// 递归扫描目录下的 .lnk 文件，深度上限 5
    /// 覆盖 Programs\Tencent\WeChat\WeChat.lnk 等深层嵌套快捷方式
    #[cfg(windows)]
    fn scan_lnk_dir(&self, dir: &Path, depth: usize, max_depth: usize, existing: &HashSet<String>) -> Vec<InstalledApp> {
        let mut apps: Vec<InstalledApp> = Vec::new();
        if depth > max_depth || !dir.exists() {
            return apps;
        }

        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return apps,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // 递归进入子目录（不限深度地探索 Start Menu 嵌套结构）
                apps.extend(self.scan_lnk_dir(&path, depth + 1, max_depth, existing));
                continue;
            }
            if path.extension().map(|e| e == "lnk").unwrap_or(false) {
                if let Some(app) = self.resolve_lnk_file(&path, existing) {
                    apps.push(app);
                }
            }
        }

        apps
    }

    /// 解析单个 .lnk 文件，提取目标 exe 路径和工作目录
    #[cfg(windows)]
    fn resolve_lnk_file(&self, lnk_path: &Path, existing: &HashSet<String>) -> Option<InstalledApp> {
        let target = parse_lnk_target(lnk_path)?;
        let target_path = Path::new(&target);

        // 只关注 .exe 目标
        if target_path.extension().map(|e| e != "exe").unwrap_or(true) {
            return None;
        }
        if !target_path.exists() {
            return None;
        }

        // 硬过滤：LNK 指向安装包/更新程序/卸载器 → 直接跳过
        let exe_name_lower = target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        if is_installer_like_exe(&exe_name_lower) {
            return None;
        }
        // 平台启动器的快捷方式（如 Steam 游戏的 .lnk 目标是 steam.exe）指向的是客户端而非游戏本体；
        // 游戏目录已由注册表项解析，这里放行会把客户端根目录再列一次
        if PLATFORM_LAUNCHER_EXES.contains(&exe_name_lower.as_str()) {
            return None;
        }

        // parent() 在某些 Windows API 场景下可能带尾部反斜杠，统一 trim 再重建
        let dir_path = target_path.parent()?.to_path_buf();
        let install_location = dir_path
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let dir_path = std::path::Path::new(&install_location).to_path_buf();

        // 去重：已知路径跳过
        if existing.contains(&normalize_path(&install_location)) {
            return None;
        }

        // 跳过系统目录中的 exe
        if is_system_path(&install_location) {
            return None;
        }
        // 跳过容器目录：exe 直接在 AppData/Local 等聚合目录下，父目录不是安装根
        if is_container_directory(&dir_path) {
            return None;
        }
        // 主动验证：目录必须是该 exe 的专属安装目录
        // 防止 Desktop\foo.exe、AppData\Local\bar.exe 等孤立 exe 把父目录误作安装根
        if !validate_install_dir(&dir_path, target_path) {
            orbit_log!("DEBUG", "scanner",
                "LNK 跳过孤立 exe（目录与 exe 无关联）: {:?}", target_path);
            return None;
        }

        let display_name = lnk_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                target_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string()
            });

        if display_name.is_empty() {
            return None;
        }

        Some(InstalledApp {
            display_name,
            install_location,
            display_icon: target_path.to_string_lossy().to_string(),
            estimated_size: 0,
            icon_base64: String::new(),
            icon_url: String::new(),
            registry_path: String::new(),
            publisher: String::new(),
        })
    }

    /// Tier 3：受限文件系统扫描
    #[cfg(windows)]
    fn scan_filesystem_constrained(
        &self,
        existing_paths: &HashSet<String>,
        disk_scan_policy: &DiskScanPolicy,
    ) -> Vec<InstalledApp> {
        let (pf_roots, lad_roots, other_roots, hp_roots) =
            collect_filesystem_roots(disk_scan_policy);
        let mut apps: Vec<InstalledApp> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        // Program Files 系：深度 2（标准安装位置）
        let pf_results: Vec<InstalledApp> = pf_roots
            .par_iter()
            .flat_map(|root| {
                let mut out = Vec::new();
                let mut s = HashSet::new();
                scan_directory_constrained(root, 0, 2, existing_paths, &mut s, &mut out, None);
                out
            })
            .collect();

        // LocalAppData / ProgramData 系：深度 2
        let lad_results: Vec<InstalledApp> = lad_roots
            .par_iter()
            .flat_map(|root| {
                let mut out = Vec::new();
                let mut s = HashSet::new();
                scan_directory_constrained(root, 0, 2, existing_paths, &mut s, &mut out, None);
                out
            })
            .collect();

        // 高优先级自定义目录（D:\software, E:\tools 等）：深度 3
        let hp_results: Vec<InstalledApp> = hp_roots
            .par_iter()
            .flat_map(|root| {
                let mut out = Vec::new();
                let mut s = HashSet::new();
                scan_directory_constrained(root, 0, 3, existing_paths, &mut s, &mut out, None);
                out
            })
            .collect();

        // 非系统盘根目录：深度 2（严格分级，依赖注册表 + LNK 覆盖 99% 场景）
        let other_results: Vec<InstalledApp> = other_roots
            .par_iter()
            .flat_map(|root| {
                let mut out = Vec::new();
                let mut s = HashSet::new();
                scan_directory_constrained(root, 0, 2, existing_paths, &mut s, &mut out, None);
                out
            })
            .collect();

        for app in pf_results
            .into_iter()
            .chain(lad_results)
            .chain(hp_results)
            .chain(other_results)
        {
            let key = normalize_path(&app.install_location);
            if !seen.contains(&key) && !existing_paths.contains(&key) {
                seen.insert(key.clone());
                apps.push(app);
            }
        }

        apps
    }

    /// 并行提取图标，主路径失败时从安装目录搜索候选兜底
    #[cfg(windows)]
    fn extract_icons_parallel(&self, apps: &mut [InstalledApp]) {
        apps.par_iter_mut().for_each(|app| {
            let (base64, icon_path) = resolve_app_icon(app);
            if base64.is_empty() {
                return;
            }
            app.icon_base64 = base64;
            // 记录实际提取成功的路径，快照与自定义协议复用
            if !icon_path.is_empty() {
                app.display_icon = icon_path;
            }
        });
    }

    #[cfg(not(windows))]
    fn scan_registry_deep(&self) -> Result<Vec<InstalledApp>, String> {
        Ok(Vec::new())
    }
    #[cfg(not(windows))]
    fn scan_lnk_shortcuts(&self, _existing: &HashSet<String>) -> Vec<InstalledApp> {
        Vec::new()
    }
    #[cfg(not(windows))]
    fn scan_filesystem_constrained(
        &self,
        _existing: &HashSet<String>,
        _disk_scan_policy: &DiskScanPolicy,
    ) -> Vec<InstalledApp> {
        Vec::new()
    }
    #[cfg(not(windows))]
    fn extract_icons_parallel(&self, _apps: &mut [InstalledApp]) {}
}

lazy_static::lazy_static! {
    /// 全局扫描器单例
    pub static ref SCANNER: AppScanner = AppScanner::new();
}

// ============================================================================
// 工具函数
// ============================================================================

/// 系统开机时长（秒），供大小扫描线程决定批次和间隔。
#[cfg(windows)]
fn system_uptime_secs() -> u64 {
    sysinfo::System::uptime()
}
#[cfg(not(windows))]
fn system_uptime_secs() -> u64 { u64::MAX }

/// 规范化路径：去除末尾分隔符、转小写
fn normalize_path(path: &str) -> String {
    let trimmed = path.trim().trim_matches('"');
    let without_tail = trimmed.trim_end_matches(['\\', '/']);
    without_tail.to_lowercase()
}

/// 从 `steam://uninstall/<id>` 里取 appid；不是 Steam 卸载命令时返回 None
#[cfg(windows)]
fn steam_app_id(uninstall_string: &str) -> Option<&str> {
    let marker = "steam://uninstall/";
    let start = uninstall_string.to_lowercase().find(marker)? + marker.len();
    let rest = &uninstall_string[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// Steam 库根目录：客户端自身 + libraryfolders.vdf 里登记的其他库（游戏可能装在别的盘）
#[cfg(windows)]
fn steam_library_roots(steam_root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![steam_root.to_path_buf()];
    let vdf_path = steam_root.join("steamapps").join("libraryfolders.vdf");
    let Ok(content) = std::fs::read_to_string(&vdf_path) else {
        return roots;
    };
    // VDF 里反斜杠写成 \\，取值后要还原；只认 "path" 行，不引入完整 VDF 解析
    for line in content.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("\"path\"") {
            continue;
        }
        let unescaped = trimmed
            .trim_start_matches("\"path\"")
            .trim()
            .trim_matches('"')
            .replace("\\\\", "\\");
        if unescaped.is_empty() {
            continue;
        }
        let already_listed = roots
            .iter()
            .any(|root| normalize_path(&root.to_string_lossy()) == normalize_path(&unescaped));
        if !already_listed {
            roots.push(PathBuf::from(unescaped));
        }
    }
    roots
}

/// 读某个库里 appmanifest_<id>.acf 的 installdir，拼出并校验真实游戏目录
#[cfg(windows)]
fn steam_game_dir_from_manifest(library: &Path, app_id: &str) -> Option<String> {
    let manifest = library
        .join("steamapps")
        .join(format!("appmanifest_{}.acf", app_id));
    let content = std::fs::read_to_string(manifest).ok()?;
    let install_dir = content.lines().find_map(|line| {
        let trimmed = line.trim();
        trimmed
            .starts_with("\"installdir\"")
            .then(|| {
                trimmed
                    .trim_start_matches("\"installdir\"")
                    .trim()
                    .trim_matches('"')
                    .to_string()
            })
    })?;
    if install_dir.is_empty() {
        return None;
    }
    let dir = library.join("steamapps").join("common").join(&install_dir);
    if !dir.is_dir() {
        return None;
    }
    Some(dir.to_string_lossy().trim_end_matches(['\\', '/']).to_string())
}

/// Steam 游戏的卸载项（"Steam App <id>"）InstallLocation 常为空，DisplayIcon / UninstallString
/// 又都指向客户端的 steam.exe。按通用回退链会把客户端根目录当成游戏目录：体积算成整个
/// 游戏库，迁移时会连库一起搬走。这里改按 appid 从 Steam 自己的清单定位真实目录。
#[cfg(windows)]
fn resolve_steam_game_location(uninstall_string: &str) -> Option<ResolvedInstallLocation> {
    let app_id = steam_app_id(uninstall_string)?;
    let steam_root = extract_dir_from_command_string(uninstall_string)?;
    for library in steam_library_roots(Path::new(&steam_root)) {
        if let Some(dir) = steam_game_dir_from_manifest(&library, app_id) {
            return Some(ResolvedInstallLocation::Verified(dir));
        }
    }
    orbit_log!("DEBUG", "scanner", "Steam 游戏清单缺失，位置视为未知: appid {}", app_id);
    // 清单缺失（库未挂载 / 条目残留）时也不能回退到客户端目录
    Some(ResolvedInstallLocation::Unverified)
}

/// 注册表安装位置的解析结果
#[cfg(windows)]
#[derive(Debug)]
enum ResolvedInstallLocation {
    /// 可信的安装目录
    Verified(String),
    /// 有登记但目录与文件对不上（典型：工具把绿色单文件所在的合集目录
    /// 填成了 InstallLocation）。应用保留展示，位置视为未知：不统计体积、
    /// 不提供迁移，卸载仍走注册表记录。
    Unverified,
    /// 完全无法定位安装位置
    NotFound,
}

/// 从注册表子键汇聚安装位置：InstallLocation → DisplayIcon → UninstallString
#[cfg(windows)]
fn resolve_install_location_from_registry(subkey: &RegKey) -> ResolvedInstallLocation {
    let mut saw_unverifiable = false;

    // 1) InstallLocation
    let raw: String = subkey.get_value("InstallLocation").unwrap_or_default();
    let loc = raw.trim().trim_matches('"').trim_end_matches(['\\', '/']).to_string();
    if !loc.is_empty() && !is_container_directory(Path::new(&loc)) {
        // 第三方卸载管理工具给绿色软件补登记时，常把 exe 所在的合集目录直接
        // 填进 InstallLocation。若 DisplayIcon/UninstallString 指向的文件就在
        // 该目录下，用它验证目录归属；对不上时不再信任这个字段，但应用
        // 保留展示（位置未知），由上层跳过体积统计与迁移。
        match first_existing_file_in_location(&loc, subkey) {
            Some(file_in_loc) => {
                if validate_install_dir(Path::new(&loc), &file_in_loc) {
                    return ResolvedInstallLocation::Verified(loc);
                }
                orbit_log!(
                    "DEBUG", "scanner",
                    "InstallLocation 与文件无归属关系，位置视为未知: {} (文件: {:?})",
                    loc, file_in_loc
                );
                saw_unverifiable = true;
            }
            None => return ResolvedInstallLocation::Verified(loc),
        }
    }

    // 2) Steam 游戏专项：InstallLocation 缺失时按 appid 定位真实目录，
    //    绝不让下面的通用回退把客户端根目录顶上来
    let uninstall_string: String = subkey.get_value("UninstallString").unwrap_or_default();
    if let Some(resolved) = resolve_steam_game_location(&uninstall_string) {
        return resolved;
    }

    // 3) DisplayIcon / 4) UninstallString 推导
    for key in ["DisplayIcon", "UninstallString"] {
        let value: String = subkey.get_value(key).unwrap_or_default();
        if value.is_empty() {
            continue;
        }
        match parse_install_location_from_string(&value) {
            Some((dir, Some(main_file))) => {
                // DisplayIcon 常指向 .ico，UninstallString 常指向 unins000.exe：
                // 它们不是主程序，不能直接拿去做归属验证，改从目录里找真实主程序
                let verification_file = if is_main_program_exe(&main_file) {
                    Some(main_file)
                } else {
                    find_main_program_in_dir(&dir)
                };
                match verification_file {
                    Some(file) => {
                        if validate_install_dir(&dir, &file) {
                            return ResolvedInstallLocation::Verified(
                                dir.to_string_lossy().trim_end_matches(['\\', '/']).to_string(),
                            );
                        }
                        orbit_log!(
                            "DEBUG", "scanner",
                            "{} 指向的文件与目录无归属关系，位置视为未知: {:?}",
                            key, file
                        );
                        saw_unverifiable = true;
                    }
                    // 目录里找不到主程序（例如只剩卸载器）：仅当 InstallLocation
                    // 尚未被怀疑时才按目录本身信任，避免给可疑目录翻案
                    None if !saw_unverifiable => {
                        return ResolvedInstallLocation::Verified(
                            dir.to_string_lossy().trim_end_matches(['\\', '/']).to_string(),
                        );
                    }
                    None => {
                        orbit_log!(
                            "DEBUG", "scanner",
                            "{} 指向的目录内找不到主程序，位置视为未知: {:?}",
                            key, dir
                        );
                        saw_unverifiable = true;
                    }
                }
            }
            // 主文件已不存在（卸载器被删除的场景），目录本身是唯一证据，按原口径信任
            Some((dir, None)) => {
                return ResolvedInstallLocation::Verified(
                    dir.to_string_lossy().trim_end_matches(['\\', '/']).to_string(),
                );
            }
            None => {}
        }
    }

    if saw_unverifiable {
        ResolvedInstallLocation::Unverified
    } else {
        ResolvedInstallLocation::NotFound
    }
}

/// 从 DisplayIcon / UninstallString 取第一个真实存在、且位于 `location` 之内的文件路径。
///
/// 没有指向该目录的文件证据时返回 None，调用方继续信任 InstallLocation——
/// 只有注册表声明与实际文件相互印证、且归属验证仍失败时才拒绝该目录。
#[cfg(windows)]
fn first_existing_file_in_location(location: &str, subkey: &RegKey) -> Option<PathBuf> {
    for key in ["DisplayIcon", "UninstallString"] {
        let raw: String = subkey.get_value(key).unwrap_or_default();
        if raw.is_empty() {
            continue;
        }
        // 带引号取引号内路径（UninstallString 常带参数后缀）；否则取逗号前的主路径
        let token = if raw.starts_with('"') {
            let rest = &raw[1..];
            let end = rest.find('"').map(|idx| &rest[..idx]).unwrap_or(rest);
            end.trim().to_string()
        } else {
            raw.split(',').next().unwrap_or("").trim().to_string()
        };
        if token.is_empty() {
            continue;
        }
        let path = Path::new(&token);
        if !path.is_file() {
            continue;
        }
        // 只接受真实主程序作为归属验证证据：DisplayIcon 常指向 .ico，
        // UninstallString 常指向 unins000.exe，它们不能代表主程序，跳过继续看下一个字段
        if !is_main_program_exe(path) {
            continue;
        }
        // 路径必须落在 InstallLocation 声明的目录内（前缀匹配 + 分隔符边界）
        let loc_prefix = format!("{}\\", normalize_path(location));
        if normalize_path(&token).starts_with(&loc_prefix) {
            return Some(path.to_path_buf());
        }
    }
    None
}

/// 校验 DisplayIcon 指向的文件是否存在，不存在则返回空
#[cfg(windows)]
fn validate_display_icon(display_icon: &str) -> String {
    if display_icon.is_empty() {
        return String::new();
    }
    let icon_file = display_icon
        .split(',')
        .next()
        .unwrap_or(display_icon)
        .trim()
        .trim_matches('"');
    if !icon_file.is_empty() && !Path::new(icon_file).exists() {
        orbit_log!(
            "DEBUG", "scanner",
            "DisplayIcon 缺失: {}, 保留应用但清空图标", icon_file
        );
        return String::new();
    }
    display_icon.to_string()
}

/// 提取应用图标，返回 (base64, 实际提取成功的图标路径)。
/// 优先用 display_icon；失败时从安装目录找候选（.ico → 主程序 exe → 一级子目录 exe）。
#[cfg(windows)]
fn resolve_app_icon(app: &InstalledApp) -> (String, String) {
    if !app.display_icon.is_empty() {
        let base64 = crate::system::icon::extract_icon_to_base64(&app.display_icon);
        if !base64.is_empty() {
            return (base64, app.display_icon.clone());
        }
    }
    for candidate in collect_fallback_icon_paths(&app.install_location) {
        let path = candidate.to_string_lossy().to_string();
        let base64 = crate::system::icon::extract_icon_to_base64(&path);
        if !base64.is_empty() {
            return (base64, path);
        }
    }
    (String::new(), String::new())
}

/// 收集安装目录里可提取图标的候选路径（按优先级）：
/// 1. 目录根的 .ico（应用常把图标资源直接放这里，如 CrossFire.ico）
/// 2. 目录根的主程序 exe（跳过安装器/更新器/卸载器，与目录名相关的优先）
/// 3. 一级子目录里的 exe（如 D:\app\bin\studio.exe）
#[cfg(windows)]
fn collect_fallback_icon_paths(install_location: &str) -> Vec<PathBuf> {
    let dir = Path::new(install_location);
    if !dir.is_dir() {
        return Vec::new();
    }
    // 容器目录不搜索，避免找到无关 exe 导致图标错误
    if is_container_directory(dir) {
        return Vec::new();
    }
    let mut ico_paths: Vec<PathBuf> = Vec::new();
    let mut main_exe_paths: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            match path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_lowercase()
                .as_str()
            {
                "ico" => ico_paths.push(path),
                // 卸载器/安装器/更新器的图标不能代表应用本身
                "exe" if is_main_program_exe(&path) => main_exe_paths.push(path),
                _ => {}
            }
        }
    }
    ico_paths.sort();
    // 与目录名相关的 exe 优先，与归属验证保持同一口径
    let dir_name = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");
    main_exe_paths.sort_by_key(|path| {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if exe_stems_are_related(dir_name, stem) { 0 } else { 1 }
    });
    let mut candidates = ico_paths;
    candidates.extend(main_exe_paths);

    // 一级子目录 exe 兜底
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut sub_paths: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let sub_dir = entry.path();
            if !sub_dir.is_dir() {
                continue;
            }
            if let Ok(sub_entries) = std::fs::read_dir(&sub_dir) {
                for sub_entry in sub_entries.flatten() {
                    let sub_path = sub_entry.path();
                    if sub_path.is_file()
                        && sub_path.extension().map(|e| e.eq_ignore_ascii_case("exe")).unwrap_or(false)
                        && is_main_program_exe(&sub_path)
                    {
                        sub_paths.push(sub_path);
                    }
                }
            }
        }
        sub_paths.sort();
        candidates.extend(sub_paths);
    }
    candidates
}

/// 从命令字符串中正则提取目录路径（兜底方案）
/// 处理 "C:\...\uninst.exe" /SILENT 等格式，即使 exe 已不存在也能提取目录
#[cfg(windows)]
fn extract_dir_from_command_string(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches('"');
    // 找第一个 X:\ 驱动器模式
    if let Some(drive_idx) = s.find(|c: char| c.is_ascii_alphabetic()) {
        let rest = &s[drive_idx..];
        if rest.len() < 3 || rest.as_bytes().get(1) != Some(&b':') || rest.as_bytes().get(2) != Some(&b'\\') {
            return None;
        }
        // 找路径结束：遇到 " 或空格后跟 / -
        let path_end = rest.find('"')
            .or_else(|| rest.find(" /"))
            .or_else(|| rest.find(" -"))
            .unwrap_or(rest.len());
        let path_str = &rest[..path_end].trim();
        let p = Path::new(path_str);
        // 获取父目录（若路径指向文件）或目录本身
        let dir = if p.is_file() || p.extension().is_some() {
            p.parent()?.to_path_buf()
        } else {
            p.to_path_buf()
        };
        let lower = dir.to_string_lossy().to_lowercase();
        if lower.contains("\\windows\\system32")
            || lower.contains("\\windows\\syswow64")
            || lower.contains("\\common files\\")
        {
            return None;
        }
        if dir.exists() {
            return Some(dir.to_string_lossy().trim_end_matches(['\\', '/']).to_string());
        }
    }
    None
}

/// 从 DisplayIcon / UninstallString 解析安装目录与主文件。
///
/// 返回 (目录, 用于归属验证的文件路径)。主文件可能已不存在（卸载器被删除的
/// 场景），此时第二个值为 None，目录本身是唯一证据；归属验证由调用方执行。
#[cfg(windows)]
fn parse_install_location_from_string(icon_or_uninstall: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    let raw = icon_or_uninstall.trim();
    if raw.is_empty() {
        return None;
    }
    let (before_comma, _) = raw.split_once(',').unwrap_or((raw, ""));
    let before_comma = before_comma.trim();

    let candidate = if before_comma.starts_with('"') {
        before_comma.trim_matches('"').to_string()
    } else {
        let tokens: Vec<&str> = before_comma.split_whitespace().collect();
        let mut found = None;
        for i in (1..=tokens.len()).rev() {
            let joined = tokens[..i].join(" ");
            if Path::new(&joined).exists() {
                found = Some(joined);
                break;
            }
        }
        found?
    };

    let p = Path::new(&candidate);
    if !p.exists() {
        // 正则兜底：exe 文件不存在时，尝试从命令字符串中提取目录
        // 如 "C:\App\unins000.exe" /SILENT → 提取 C:\App
        let dir = extract_dir_from_command_string(raw)?;
        return Some((PathBuf::from(dir), None));
    }
    let dir = if p.is_file() {
        p.parent()?.to_path_buf()
    } else {
        p.to_path_buf()
    };
    let lower = dir.to_string_lossy().to_lowercase();
    if lower.contains("\\windows\\system32")
        || lower.contains("\\windows\\syswow64")
        || lower.contains("\\common files\\")
    {
        return None;
    }
    // 容器目录不能作为安装根（如 exe 直接在 AppData\Local 下）
    if is_container_directory(&dir) {
        return None;
    }
    let main_file = if p.is_file() {
        Some(p.to_path_buf())
    } else {
        None
    };
    Some((dir, main_file))
}

/// 判断文件名是否像安装包/卸载器/更新器
#[cfg(windows)]
fn is_installer_like_exe(file_name_lower: &str) -> bool {
    // 基础黑名单：安装包/更新器/卸载器关键字
    // 中文卸载器（如「穿越火线卸载.exe」）不带英文 uninst，必须单独识别
    if file_name_lower.contains("setup")
        || file_name_lower.contains("install")
        || file_name_lower.contains("update")
        || file_name_lower.contains("upgrader")
        || file_name_lower.starts_with("unins")
        || file_name_lower.contains("uninst")
        || file_name_lower.contains("卸载")
    {
        return true;
    }
    
    // 识别带版本号的安装包 (如 PCQQ2021.exe, v1.2.3_full.exe)
    // 应用主程序通常不包含 4 位连续数字（年份）或过长的数字串
    let has_year_pattern = file_name_lower.chars()
        .collect::<Vec<_>>()
        .windows(4)
        .any(|w| w.iter().all(|c| c.is_ascii_digit()));

    // 数字.数字 版本号模式（如 aDrive-6.9.1.exe、app-2.0.3.exe）
    let has_dot_version = file_name_lower
        .chars()
        .collect::<Vec<_>>()
        .windows(3)
        .any(|w| w[0].is_ascii_digit() && w[1] == '.' && w[2].is_ascii_digit());

    // 常见的安装包特征后缀
    if file_name_lower.ends_with("_x64.exe")
        || file_name_lower.ends_with("_x86.exe")
        || file_name_lower.ends_with(".msi")
    {
        return true;
    }

    // 如果文件名包含年份且长度较长，极大概率是安装包而非主程序
    if has_year_pattern && file_name_lower.len() > 10 {
        return true;
    }

    // 数字.数字 版本号在文件名中（不是目录名），安装包特征
    if has_dot_version {
        return true;
    }

    false
}

/// 判断文件是否是卸载器。卸载器出现在目录根是「这是安装出来的应用目录」的强信号，
/// 聚合目录（安装包合集、绿色工具存放处）通常不会有卸载器。
#[cfg(windows)]
fn is_uninstaller_exe(file_name_lower: &str) -> bool {
    file_name_lower.starts_with("unins")
        || file_name_lower.contains("uninst")
        || file_name_lower.contains("卸载")
}

/// 判断文件是否是卸载器/更新器这类辅助程序。
/// 它们常出现在正常安装目录根下，但不是独立应用，不能作为聚合目录的证据。
/// 注意不要用整个 is_installer_like_exe：setup.exe 和带版本号的安装包恰恰是
/// 安装包合集目录的特征，必须继续算作无关程序。
#[cfg(windows)]
fn is_auxiliary_exe(file_name_lower: &str) -> bool {
    is_uninstaller_exe(file_name_lower)
        || file_name_lower.contains("update")
        || file_name_lower.contains("upgrader")
}

/// 判断文件是否可作为安装目录归属验证的主程序证据。
/// 图标（.ico）、库文件、安装包/卸载器都不能代表应用主程序，不能拿去和目录名做归属比对。
#[cfg(windows)]
fn is_main_program_exe(path: &Path) -> bool {
    let is_exe = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("exe"))
        .unwrap_or(false);
    if !is_exe {
        return false;
    }
    let name_lower = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_lowercase();
    !is_installer_like_exe(&name_lower)
}

/// 在目录根下查找可用于归属验证的主程序 exe（排除安装器/卸载器）。
/// 优先返回词干与目录名相关的 exe，否则返回第一个；目录不可读或无主程序时返回 None。
#[cfg(windows)]
fn find_main_program_in_dir(dir: &Path) -> Option<PathBuf> {
    let dir_name = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");
    let entries = std::fs::read_dir(dir).ok()?;
    let mut first_candidate: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !is_main_program_exe(&path) {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if !dir_name.is_empty() && exe_stems_are_related(dir_name, stem) {
            return Some(path);
        }
        if first_candidate.is_none() {
            first_candidate = Some(path);
        }
    }
    first_candidate
}

/// 判断 exe 文件名（不含扩展名）是否包含版本号模式
/// 如 "PCQQ2021"、"app_v1.2.3"、"setup_2024_x64"、"aDrive-6.9.1" 等
#[cfg(windows)]
fn has_version_pattern_in_stem(stem: &str) -> bool {
    let stem_lower = stem.to_lowercase();
    // 4 位连续数字（年份模式，如 2021、2024）
    let has_year = stem_lower
        .chars()
        .collect::<Vec<_>>()
        .windows(4)
        .any(|w| w.iter().all(|c| c.is_ascii_digit()));
    if has_year {
        return true;
    }
    // v 后跟数字版本号（v1、v1.2、v2.0.1）
    if let Some(v_pos) = stem_lower.find('v') {
        let after_v = &stem_lower[v_pos + 1..];
        if after_v.starts_with(|c: char| c.is_ascii_digit()) {
            return true;
        }
    }
    // 数字.数字 版本号模式（如 6.9.1、2.0、3.12.0）
    // 正常应用主程序极少在文件名中使用 X.Y 格式
    stem_lower
        .chars()
        .collect::<Vec<_>>()
        .windows(3)
        .any(|w| w[0].is_ascii_digit() && w[1] == '.' && w[2].is_ascii_digit())
}

/// 判断是否为开发/构建目录
#[cfg(windows)]
fn is_dev_directory(name: &str) -> bool {
    const DEV_DIRS: &[&str] = &[
        "node_modules", ".git", "target", "dist", "build",
        "__pycache__", ".venv", "venv", ".idea", ".vs",
        "vendor", "bower_components", ".cache", "obj",
        "debug", "release", "packages",
    ];
    let lower = name.to_lowercase();
    DEV_DIRS.iter().any(|d| &lower == d)
}

/// 判断是否为捆绑运行时目录
#[cfg(windows)]
fn is_bundled_runtime_dir(name: &str) -> bool {
    const RUNTIMES: &[&str] = &["jbr", "jre", "jdk", "rt", "gradle", "maven"];
    let lower = name.to_lowercase();
    RUNTIMES.iter().any(|r| &lower == r)
}

/// 综合判断应跳过的目录（开发目录、运行时、临时/下载目录）
#[cfg(windows)]
fn is_skippable_dir(name: &str) -> bool {
    // 常见临时与下载目录名——正常应用不会安装在这些目录下
    const TRANSIENT_DIRS: &[&str] = &[
        "download", "downloads", "temp", "tmp", "cache", "caches",
        "updater", "updates", "installation", "installers",
    ];
    let lower = name.to_lowercase();
    // Viap 自身的临时/备份目录（如 .viap_migration_backup_*、.viap_link_probe_*），
    // 是迁移过程的产物而非应用，即使残留也不能被识别为新应用
    if lower.starts_with(".viap") {
        return true;
    }
    if TRANSIENT_DIRS.iter().any(|d| &lower == d) {
        return true;
    }
    is_dev_directory(name) || is_bundled_runtime_dir(name)
}

/// 判断子目录名是否为应用的支撑目录
#[cfg(windows)]
fn is_supporting_subdir(name: &str) -> bool {
    const SUPPORT_DIRS: &[&str] = &[
        "resources", "locales", "platforms", "translations",
        "data", "lib", "bin", "plugins", "modules",
        "languages", "help", "docs", "assets", "static",
        "config", "tools", "runtime", "scripts",
    ];
    let lower = name.to_lowercase();
    SUPPORT_DIRS.iter().any(|d| &lower == d)
}

// ============================================================================
// 噪声消减
// ============================================================================

/// 系统组件 DisplayName 模式匹配
/// 过滤 Windows Update 补丁、安全更新、语言包等非用户应用
#[cfg(windows)]
fn is_system_component(display_name: &str) -> bool {
    // KB 补丁号
    if display_name.starts_with("KB") && display_name.len() > 2 {
        return display_name[2..].chars().all(|c| c.is_ascii_digit());
    }
    let lower = display_name.to_lowercase();
    lower.contains("update for")
        || lower.contains("security update")
        || lower.contains("hotfix")
        || lower.contains("language pack")
        || lower.contains("service pack")
        || lower.starts_with("microsoft .net")
        || lower.starts_with("microsoft visual c++")
        // UWP/MSIX 运行时框架包，InstallLocation 在 \WindowsApps\ 下，用户不可管理
        || lower.contains("deploymentagent")
        || lower.contains("darkmodecheck")
        || lower.starts_with("microsoft.windowsappruntime")
        || lower.starts_with("microsoft.ui.xaml")
        || lower.starts_with("microsoft.vclibs")
        || lower.starts_with("microsoft.net.native")
}

/// 计算字符串的 Shannon 熵（用于检测随机文件名）
fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut freq = [0u32; 256];
    let mut total = 0u32;
    for b in s.bytes() {
        freq[b as usize] += 1;
        total += 1;
    }
    let mut entropy = 0.0;
    for &count in freq.iter() {
        if count > 0 {
            let p = count as f64 / total as f64;
            entropy -= p * p.log2();
        }
    }
    entropy
}

/// 判断文件名是否为随机哈希（高熵）
fn is_random_filename(name: &str) -> bool {
    let stem = name
        .rfind('.')
        .map(|i| &name[..i])
        .unwrap_or(name);
    stem.len() >= 8 && shannon_entropy(stem) >= ENTROPY_THRESHOLD
}

/// 路径黑名单检查（扩展版）
#[cfg(windows)]
fn is_blacklisted_path(path: &Path) -> bool {
    // 基础黑名单
    const CORE_BLACKLIST: &[&str] = &[
        "windows",
        "$recycle.bin",
        "system volume information",
    ];
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let nl = name.to_lowercase();
        if CORE_BLACKLIST.iter().any(|b| &nl == b) {
            return true;
        }
    }
    let lower = path.to_string_lossy().to_lowercase();
    if lower.ends_with("\\windows.old") {
        return true;
    }

    // 扩展黑名单：已知非应用目录
    const EXTENDED_BLACKLIST: &[&str] = &[
        "\\windows\\temp",
        "\\windows\\winsxs",
        "\\windows\\servicing",
        "\\windows\\softwaredistribution",
        "\\programdata\\package cache",
        "\\program files\\common files",
        "\\program files (x86)\\common files",
        "\\program files\\dotnet",
        "\\program files (x86)\\dotnet",
        // UWP/MSIX 包目录，系统管控，不可迁移
        "\\program files\\windowsapps",
        "\\program files (x86)\\windowsapps",
        "\\windowsapps\\",
        // Windows 运行时框架（WinUI、VCLibs 等）
        "\\program files\\modifiablewindowsapps",
    ];
    if EXTENDED_BLACKLIST.iter().any(|p| lower.contains(p)) {
        return true;
    }

    // TEMP 目录
    if let Ok(temp) = std::env::var("TEMP") {
        if lower.starts_with(&normalize_path(&temp)) {
            return true;
        }
    }

    false
}

/// 判断路径是否属于系统目录（用于 LNK 解析过滤）
fn is_system_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.contains("\\windows\\system32")
        || lower.contains("\\windows\\syswow64")
        || lower.contains("\\windows\\systemapps")
        || lower.contains("\\program files\\windowsapps")
        || lower.contains("\\program files (x86)\\windowsapps")
}

/// 判断路径是否为系统"容器目录"——这类目录本身不是应用的安装根目录，
/// 只是存放多个应用/文件的聚合目录，不能作为 install_location
#[cfg(windows)]
fn is_container_directory(path: &Path) -> bool {
    // 注册表字段常带尾部反斜杠（如 C:\Users\xxx\AppData\Local\），
    // 统一 trim 后再匹配，避免 ends_with 因尾斜杠失效
    let lower = path.to_string_lossy().to_lowercase();
    let lower = lower.trim_end_matches(['\\', '/']).to_string();

    // 明确的容器目录：AppData 的子目录本身
    const CONTAINER_SUFFIXES: &[&str] = &[
        "\\appdata\\local",
        "\\appdata\\roaming",
        "\\appdata\\locallow",
        "\\appdata\\local\\programs", // Electron 应用聚合目录，不是单个应用的安装根
        "\\appdata",
        "\\desktop",                  // 桌面快捷方式放置处，不是安装目录
        "\\downloads",                // 下载目录
    ];
    for suffix in CONTAINER_SUFFIXES {
        if lower.ends_with(suffix) {
            return true;
        }
    }

    // 已知的系统级容器目录（完整路径匹配）
    const CONTAINER_PATHS: &[&str] = &[
        "\\programdata",
        "\\users\\public",
    ];
    for p in CONTAINER_PATHS {
        if lower.ends_with(p) {
            return true;
        }
    }

    // 驱动器根目录（如 C:\、D:\）
    if path.components().count() <= 1 {
        return true;
    }
    // lower 已 trim 过尾部斜杠，直接检测盘符格式 X:
    if lower.len() == 2 && lower.as_bytes()[1] == b':' {
        return true;
    }

    false
}

/// 判定两个 exe 是否同属一个套件时，词干至少要有这么长的公共部分，
/// 否则 a / go 这类短名会与大量无关文件误配
#[cfg(windows)]
const MIN_RELATED_STEM_CHARS: usize = 4;

/// 判断两个可执行文件词干是否属于同一套件。
///
/// 同一套件的可执行文件命名上通常有迹可循（Photoshop / PhotoshopHelper），
/// 而聚合目录里堆放的 exe 彼此毫无关系（geek / dism++x64 / everything）。
/// 这个差异正是区分「多 exe 套件」与「多个程序的存放处」的依据。
#[cfg(windows)]
fn exe_stems_are_related(left: &str, right: &str) -> bool {
    let left = left.trim().to_lowercase();
    let right = right.trim().to_lowercase();
    // 完全同名是强信号（VLC / vlc.exe），不受最小长度限制
    if left == right {
        return true;
    }
    // 过短的词干参与比较会大量误配，直接判为无关
    if left.chars().count() < MIN_RELATED_STEM_CHARS
        || right.chars().count() < MIN_RELATED_STEM_CHARS
    {
        return false;
    }
    if left.contains(&right) || right.contains(&left) {
        return true;
    }
    // 共享前缀：覆盖 photoshop / photoshophelper 这类互不包含但前缀一致的命名
    left.chars()
        .zip(right.chars())
        .take_while(|(left_char, right_char)| left_char == right_char)
        .count()
        >= MIN_RELATED_STEM_CHARS
}

/// 判断目录是否为「多应用聚合目录」。
///
/// 这类目录堆放着多个互不相关的程序——例如专门存放安装包的 `F:\软件安装包`，
/// 或者解压出来的合集目录。它不属于其中任何一个应用：把整个目录算作单个应用的
/// 大小时体积会严重虚高（实测有 30GB 的安装包目录被记到一个几 MB 的小工具头上），
/// 迁移时更会把无关文件一起搬走。
///
/// 判定方式：目录名与该 exe 无命名关联，且目录里有其他 exe，但没有任何一个与它
/// 相关。只要出现一条命名线索（目录名相关或存在同套件 exe），就仍按正常应用目录
/// 处理，避免误伤多 exe 套件。
#[cfg(windows)]
fn is_aggregate_directory(dir: &Path, exe_path: &Path) -> bool {
    let target_stem = exe_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    if target_stem.is_empty() {
        return false;
    }

    // 目录名与 exe 名相关时，目录很可能就是这个应用的安装根，无需继续判断。
    // 与 validate_install_dir 条件 1 保持同一口径：包含关系不限制长度，
    // 否则 QQNT / QQ.exe 这类短词干会被前置判断误杀
    let dir_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let dir_name_lower = dir_name.to_lowercase();
    let target_stem_lower = target_stem.to_lowercase();
    if !dir_name_lower.is_empty()
        && !target_stem_lower.is_empty()
        && (dir_name_lower.contains(&target_stem_lower)
            || target_stem_lower.contains(&dir_name_lower))
    {
        return false;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let target_key = normalize_path(&exe_path.to_string_lossy());
    let mut has_related_sibling = false;
    let mut has_unrelated_sibling = false;
    let mut has_uninstaller = false;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        // 自身不算「同目录的其他 exe」
        if normalize_path(&path.to_string_lossy()) == target_key {
            continue;
        }
        let is_exe = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("exe"))
            .unwrap_or(false);
        if !is_exe {
            continue;
        }
        // 卸载器/更新器不是独立应用，不能作为聚合目录的证据：
        // 正常安装目录根下常有 uninst.exe / unins000.exe / 中文卸载器，误算会把主程序目录判成聚合目录
        let sibling_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_lowercase();
        if is_uninstaller_exe(&sibling_name) {
            has_uninstaller = true;
            continue;
        }
        if is_auxiliary_exe(&sibling_name) {
            continue;
        }
        let sibling_stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("");
        if exe_stems_are_related(sibling_stem, target_stem) {
            has_related_sibling = true;
            break;
        }
        has_unrelated_sibling = true;
    }

    // 根目录存在卸载器，说明这是安装出来的应用目录，不是多个程序的存放处
    if has_uninstaller {
        return false;
    }
    // 目录里有其他 exe，却没有任何一个与目标相关 → 这里只是多个程序的存放处
    has_unrelated_sibling && !has_related_sibling
}

/// 验证 `dir` 是否是 `exe_path` 的合法安装目录。
///
/// 判定逻辑（满足任意一条即通过）：
/// 1. 目录名与 exe 文件名（去扩展名）存在包含关系（大小写不敏感）
/// 2. 目录下除该 exe 外还有其他 exe（多 exe 套件）
/// 3. 目录下有 dll 文件（说明 exe 依赖本地库，不是单文件绿色工具）
/// 4. 目录下有配置文件（.ini/.cfg/.json/.xml/.toml/.yaml）
/// 5. 目录下有已知的支撑子目录（resources/locales/plugins 等）
///
/// 全部不满足 → 该目录只是一个容器，exe 是孤立文件，不能作为安装目录
#[cfg(windows)]
fn validate_install_dir(dir: &Path, exe_path: &Path) -> bool {
    // 前置否决：聚合目录里的 exe 不算独立应用。
    // 必须放在最前——下方的「同目录还有其他 exe」判据本意是识别多 exe 套件，
    // 但聚合目录里恰好堆满互不相关的 exe，反而会变成它通过验证的理由。
    if is_aggregate_directory(dir, exe_path) {
        return false;
    }

    // 条件1：目录名与 exe 名相关
    let dir_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let exe_stem = exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    if !dir_name.is_empty()
        && !exe_stem.is_empty()
        && (dir_name.contains(&exe_stem) || exe_stem.contains(&dir_name))
    {
        return true;
    }

    // 条件2~5：扫描目录内容
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };

    let mut other_exe_count = 0u32;
    let mut has_dll = false;
    let mut has_config = false;
    let mut has_supporting_subdir = false;

    for entry in entries.flatten() {
        let path = entry.path();
        // Windows 路径大小写不敏感，用 normalize_path 统一比较，避免误计自身
        if normalize_path(&path.to_string_lossy()) == normalize_path(&exe_path.to_string_lossy()) {
            continue;
        }
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if is_supporting_subdir(name) {
                    has_supporting_subdir = true;
                }
            }
            continue;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            match ext.to_lowercase().as_str() {
                "exe" => other_exe_count += 1,
                "dll" => has_dll = true,
                "ini" | "cfg" | "json" | "xml" | "toml" | "yaml" | "yml" | "conf" => {
                    has_config = true;
                }
                _ => {}
            }
        }
        if other_exe_count >= 1 || has_dll || has_config || has_supporting_subdir {
            return true;
        }
    }

    other_exe_count >= 1 || has_dll || has_config || has_supporting_subdir
}

// ============================================================================
// 应用候选与评分（exe 驱动模型）
// ============================================================================

struct ApplicationCandidate {
    exe_path: PathBuf,
    exe_name: String,
    has_dll: bool,
    has_config: bool,
    has_supporting_subdirs: bool,
    exe_count: u32,
}

#[derive(Debug, Clone, Copy)]
enum NameMatchKind {
    Exact,
    Contains,
    None,
}

/// 多信号融合评分（0.0 ~ 1.0）
#[cfg(windows)]
fn score_application_candidate(
    exe_path: &Path,
    has_dll: bool,
    has_config: bool,
    has_supporting_subdirs: bool,
    exe_count: u32,
    name_match: NameMatchKind,
) -> f32 {
    let mut score: f32 = 0.0;

    // 基础分：exe 存在即为应用的有力证据
    score += 0.30;

    // 路径语义：不在下载目录
    let exe_lower = exe_path.to_string_lossy().to_lowercase();
    let in_downloads = (*DOWNLOADS_DIR_LOWER)
        .as_ref()
        .map(|dl| exe_lower.starts_with(dl.as_str()))
        .unwrap_or(false);
    if !in_downloads {
        score += 0.10;
    }

    if has_dll {
        score += 0.15;
    }
    if has_config {
        score += 0.10;
    }
    if has_supporting_subdirs {
        score += 0.10;
    }
    if exe_count >= 2 {
        score += 0.05;
    }

    match name_match {
        NameMatchKind::Exact => score += 0.35,
        NameMatchKind::Contains => score += 0.25,
        NameMatchKind::None => {}
    }

    score = score.min(1.0);

    // 提前提取 stem（供后续多项检查复用）
    let stem = exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    // 版本号模式惩罚（无论名称是否匹配均适用）
    // 阻止 aDrive-6.9.1.exe 等安装包因 Exact name match 获得过高评分
    if has_version_pattern_in_stem(stem) {
        score -= 0.30;
    }

    // 随机文件名惩罚（高熵）
    if is_random_filename(stem) {
        score -= 0.20;
    }

    // 数字占比惩罚：exe 名含大量数字但与父目录名不匹配（如 PCQQ2021.exe）
    if matches!(name_match, NameMatchKind::None) {
        let digit_count = stem.chars().filter(|c| c.is_ascii_digit()).count();
        if !stem.is_empty() {
            let digit_ratio = digit_count as f32 / stem.len() as f32;
            if digit_ratio > 0.30 {
                score -= 0.15;
            }
        }
    }

    score
}

/// exe 驱动目录识别：扫描目录，对每个 exe 独立评分，返回最佳候选
#[cfg(windows)]
fn directory_looks_like_app(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<ApplicationCandidate> = Vec::new();
    let mut best_launcher: Option<PathBuf> = None;
    let mut has_non_installer_exe = false;
    let mut has_dll = false;
    let mut has_config = false;
    let mut has_supporting_subdirs = false;
    let mut exe_count: u32 = 0;
    let dir_name_lower = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if is_supporting_subdir(name) {
                    has_supporting_subdirs = true;
                }
            }
            continue;
        }
        if !path.is_file() {
            continue;
        }
        let file_name_lower = path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            match ext.to_lowercase().as_str() {
                "exe" => {
                    exe_count += 1;
                    // 安装包/更新程序一票否决，不进入候选列表
                    if is_installer_like_exe(&file_name_lower) {
                        continue;
                    }
                    has_non_installer_exe = true;
                    let exe_name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    // 跳过无意义文件名 + 随机哈希文件名
                    if exe_name.len() <= 1 || is_random_filename(&exe_name) {
                        continue;
                    }
                    candidates.push(ApplicationCandidate {
                        exe_path: path.clone(),
                        exe_name,
                        has_dll: false,
                        has_config: false,
                        has_supporting_subdirs: false,
                        exe_count: 0,
                    });
                }
                "dll" => has_dll = true,
                "bat" | "cmd" => {
                    if best_launcher.is_none() {
                        best_launcher = Some(path);
                    }
                }
                "ini" | "xml" | "json" | "cfg" | "conf" | "toml" | "yaml" | "yml" => {
                    has_config = true;
                }
                _ => {}
            }
        }
    }

    // 阶段1：纯安装包目录过滤
    let is_pure_installer_dir = !has_non_installer_exe
        && best_launcher.is_none()
        && !has_dll
        && !has_config
        && !has_supporting_subdirs
        && exe_count > 0;

    if is_pure_installer_dir {
        return None;
    }

    // 排除下载/临时目录中无旁证的 exe
    let in_transient_dir = dir_name_lower == "download"
        || dir_name_lower == "downloads"
        || dir_name_lower == "temp"
        || dir_name_lower == "tmp";
    if in_transient_dir && !has_dll && !has_config && !has_supporting_subdirs {
        return None;
    }

    // 回填共享信号
    for c in &mut candidates {
        c.has_dll = has_dll;
        c.has_config = has_config;
        c.has_supporting_subdirs = has_supporting_subdirs;
        c.exe_count = exe_count;
    }

    // 阶段2：评分选取最佳 exe
    let mut best_exe: Option<PathBuf> = None;
    let mut best_score: f32 = 0.0;

    for c in &candidates {
        let exe_name_lower = c.exe_name.to_lowercase();
        let name_match = if exe_name_lower == dir_name_lower {
            NameMatchKind::Exact
        } else if !exe_name_lower.is_empty()
            && !dir_name_lower.is_empty()
            && (dir_name_lower.contains(&exe_name_lower) || exe_name_lower.contains(&dir_name_lower))
        {
            NameMatchKind::Contains
        } else {
            NameMatchKind::None
        };

        let score = score_application_candidate(
            &c.exe_path,
            c.has_dll,
            c.has_config,
            c.has_supporting_subdirs,
            c.exe_count,
            name_match,
        );

        if score > best_score {
            best_score = score;
            best_exe = Some(c.exe_path.clone());
        }
    }

    if best_score >= SCORE_THRESHOLD {
        return best_exe;
    }

    None
}

// ============================================================================
// Tier 2 支撑：LNK 解析 + 搜索目录
// ============================================================================

/// 收集所有需要扫描 .lnk 文件的系统目录
#[cfg(windows)]
fn collect_lnk_search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    // %APPDATA%\Microsoft\Windows\Start Menu\Programs
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(&appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        dirs.push(p);
    }

    // %PROGRAMDATA%\Microsoft\Windows\Start Menu\Programs
    if let Ok(pd) = std::env::var("PROGRAMDATA") {
        let p = PathBuf::from(&pd)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        dirs.push(p);
    }

    // Desktop (user)
    if let Some(desktop) = dirs::desktop_dir() {
        dirs.push(desktop);
    }

    // Public Desktop
    if let Ok(pd) = std::env::var("PUBLIC") {
        dirs.push(PathBuf::from(&pd).join("Desktop"));
    }

    dirs
}

/// 手动解析 LNK 文件，提取目标路径
///
/// LNK 二进制格式（简化解析，仅提取目标路径）：
/// - 偏移 0x00: 4 字节 GUID = {00021401-0000-0000-C000-000000000046}
/// - 偏移 0x14: 4 字节 LinkFlags
///   - bit 1 (0x02): HasLinkInfo — 含 LocalBasePath
/// - 跳过 LinkTargetIDList（若 bit 0 置位）
/// - LinkInfo 结构中提取 LocalBasePath 字符串
#[cfg(windows)]
fn parse_lnk_target(lnk_path: &Path) -> Option<String> {
    let data = std::fs::read(lnk_path).ok()?;
    if data.len() < 76 {
        return None;
    }

    // 校验 GUID
    let guid: [u8; 16] = [
        0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
    ];
    if data.len() < 16 || data[..16] != guid {
        return None;
    }

    // LinkFlags 在偏移 0x14
    let flags = u32::from_le_bytes([data[0x14], data[0x15], data[0x16], data[0x17]]);
    let has_link_target_id_list = (flags & 0x01) != 0;
    let has_link_info = (flags & 0x02) != 0;

    if !has_link_info {
        return None;
    }

    // 跳过 Header(76) + LinkTargetIDList
    let mut offset = 76usize;
    if has_link_target_id_list {
        if offset + 2 > data.len() {
            return None;
        }
        let id_list_size = u16::from_le_bytes([data[offset], data[offset + 1]]) as usize;
        offset += id_list_size;
    }

    // 跳过 LinkInfo header 到 LocalBasePath
    if offset + 20 > data.len() {
        return None;
    }
    let link_info_size = u32::from_le_bytes([
        data[offset], data[offset + 1], data[offset + 2], data[offset + 3],
    ]) as usize;
    if link_info_size < 16 || offset + link_info_size > data.len() {
        return None;
    }

    let link_info_flags = u32::from_le_bytes([
        data[offset + 8], data[offset + 9], data[offset + 10], data[offset + 11],
    ]);
    // VolumeIDAndLocalBasePath 位 (bit 0)
    let has_volume_and_local = (link_info_flags & 0x01) != 0;
    if !has_volume_and_local {
        return None;
    }

    let local_base_path_offset =
        u32::from_le_bytes([
            data[offset + 16], data[offset + 17], data[offset + 18], data[offset + 19],
        ]) as usize;

    let str_offset = offset + local_base_path_offset;
    if str_offset >= data.len() {
        return None;
    }

    // 读取 null-terminated string
    let mut end = str_offset;
    while end < data.len() && data[end] != 0 {
        end += 1;
    }
    let target_bytes = &data[str_offset..end];
    String::from_utf8(target_bytes.to_vec()).ok()
}

// ============================================================================
// Tier 3 支撑：文件系统扫描
// ============================================================================

/// 收集文件系统扫描根目录
/// 返回 (program_files, local_app_data, other_drives, high_priority_app_dirs)
#[cfg(windows)]
fn collect_filesystem_roots(
    disk_scan_policy: &DiskScanPolicy,
) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>) {
    let mut pf_roots: Vec<PathBuf> = Vec::new();
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        pf_roots.push(PathBuf::from(pf));
    }
    if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
        pf_roots.push(PathBuf::from(pf86));
    }

    let mut lad_roots: Vec<PathBuf> = Vec::new();
    if let Some(la) = std::env::var_os("LocalAppData") {
        let local_app_data = PathBuf::from(la);
        lad_roots.push(local_app_data.clone());
        let programs = local_app_data.join("Programs");
        if programs.exists() {
            lad_roots.push(programs);
        }
    }
    if let Some(pd) = std::env::var_os("ProgramData") {
        lad_roots.push(PathBuf::from(pd));
    }

    let mut other_roots: Vec<PathBuf> = Vec::new();
    let mut high_priority_roots: Vec<PathBuf> = Vec::new();

    // 用户常见的便携/绿色应用存放目录名
    const APP_DIR_NAMES: &[&str] = &[
        "software", "app", "apps", "tools", "games", "programs", "applications", "portable",
    ];

    let disks = sysinfo::Disks::new_with_refreshed_list();
    for disk in &disks {
        let mount = disk.mount_point();
        let mount_str = mount.to_string_lossy().to_uppercase();
        if mount_str.starts_with("C:") {
            continue;
        }
        let mount_path = mount.to_path_buf();
        if !disk_scan_policy.should_defer_path(&mount_path) {
            other_roots.push(mount_path.clone());
        }

        // 将用户常见的软件存放目录列为高优先级扫描根。
        for dir_name in APP_DIR_NAMES {
            let candidate = mount_path.join(dir_name);
            if !disk_scan_policy.should_defer_path(&candidate)
                && candidate.exists()
                && candidate.is_dir()
            {
                high_priority_roots.push(candidate);
            }
        }
    }

    let pf_roots = pf_roots
        .into_iter()
        .filter(|root| !disk_scan_policy.should_defer_path(root))
        .collect();
    let lad_roots = lad_roots
        .into_iter()
        .filter(|root| !disk_scan_policy.should_defer_path(root))
        .collect();

    (pf_roots, lad_roots, other_roots, high_priority_roots)
}

/// 受限递归扫描（单线程内部使用，由 rayon 并行调度外层）
#[cfg(windows)]
fn scan_directory_constrained(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    existing_paths: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<InstalledApp>,
    registry_install_location: Option<&Path>,
) {
    if depth > max_depth {
        return;
    }
    if is_blacklisted_path(dir) {
        return;
    }
    if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
        if is_skippable_dir(name) {
            return;
        }
        if name.eq_ignore_ascii_case("InstallShield Installation Information") {
            return;
        }
    }

    // Quark 深度过滤：exe 目录深度超过 InstallLocation + 3 则跳过
    if let Some(reg_loc) = registry_install_location {
        if let Ok(relative) = dir.strip_prefix(reg_loc) {
            if relative.components().count() > 3 {
                return; // 辅助组件，非独立应用
            }
        }
    }

    if let Some(exe_path) = directory_looks_like_app(dir) {
        // Tier 3 激进过滤：exe 含版本号且不在注册表/LNK 已知路径中 → 丢弃
        // 阻止 PCQQ2021.exe、app_v2.0_setup.exe 等安装包被误判为应用
        let dir_key = normalize_path(&dir.to_string_lossy());
        if !existing_paths.contains(&dir_key) {
            let stem = exe_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if has_version_pattern_in_stem(stem) {
                return;
            }
        }
        maybe_push_app(dir, &exe_path, existing_paths, seen, out);
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        // 目录联接在 Windows 上被归类为「重解析点」而非目录（is_dir=false），
        // 因此必须先判断链接再判断目录，否则迁移后的绿色软件会被整个跳过
        if ft.is_symlink() {
            // 迁移后的目录联接仍需检查是否为可识别应用
            // 绿色软件（无注册表条目）仅靠 Tier3 发现，跳过会导致迁移后消失
            let symlink_dir = entry.path();
            if let Some(exe_path) = directory_looks_like_app(&symlink_dir) {
                let dir_key = normalize_path(&symlink_dir.to_string_lossy());
                if !existing_paths.contains(&dir_key) {
                    let stem = exe_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                    if !has_version_pattern_in_stem(stem) {
                        maybe_push_app(&symlink_dir, &exe_path, existing_paths, seen, out);
                        // 将联接目标物理路径也加入 seen，防止 Tier3 在新盘重复发现
                        if let Ok(target) = std::fs::read_link(&symlink_dir) {
                            seen.insert(normalize_path(&target.to_string_lossy()));
                        }
                    }
                }
            }
            continue; // 不递归进入联接内部，避免重复计算
        }
        if !ft.is_dir() {
            continue;
        }
        scan_directory_constrained(
            &entry.path(),
            depth + 1,
            max_depth,
            existing_paths,
            seen,
            out,
            registry_install_location,
        );
    }
}

/// 将候选目录注册为应用
#[cfg(windows)]
fn maybe_push_app(
    dir: &Path,
    exe_path: &Path,
    existing_paths: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<InstalledApp>,
) {
    // 容器目录不能作为安装根（如 AppData\Local 下直接有 exe，Tier 3 扫到后
    // 通过 directory_looks_like_app → maybe_push_app 进入，此前无容器检查）
    if is_container_directory(dir) {
        return;
    }
    // 聚合目录同理：目录里堆着多个互不相关的 exe 时，把它整个登记为某个应用的
    // 安装根会让大小严重虚高、迁移连带搬走无关文件。Tier 3 的评分只看「目录里有
    // 几个 exe」，无法区分套件与聚合，需要在这里补一道否决。
    if is_aggregate_directory(dir, exe_path) {
        return;
    }
    // 平台客户端根目录（如 Steam：steam.exe 与 steamapps 清单目录并存）同理：
    // 里面的游戏已由注册表逐个列出，客户端本体若再作为普通应用列出，
    // 体积会把整个游戏库重复计入，迁移也会连带搬走全部游戏。
    if is_platform_client_root(dir) {
        return;
    }
    let install_location = dir.to_string_lossy().to_string();
    let loc_key = normalize_path(&install_location);
    let exe_key = normalize_path(&exe_path.to_string_lossy());
    if loc_key.is_empty()
        || exe_key.is_empty()
        || existing_paths.contains(&loc_key)
        || seen.contains(&loc_key)
        || seen.contains(&exe_key)
    {
        return;
    }

    let display_name = exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            dir.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string()
        });

    if display_name.is_empty() {
        return;
    }

    seen.insert(loc_key);
    seen.insert(exe_key);

    out.push(InstalledApp {
        display_name,
        install_location,
        display_icon: exe_path.to_string_lossy().to_string(),
        estimated_size: 0,
        icon_base64: String::new(),
        icon_url: String::new(),
        registry_path: String::new(),
        publisher: String::new(),
    });
}

// ============================================================================
// 后处理
// ============================================================================

/// 平台客户端根目录（如 Steam）：目录下同时有启动器 exe 和 steamapps 清单目录。
/// 它的子目录里的游戏是独立应用，去重时不能被客户端条目按「子目录应用」吞掉。
fn is_platform_client_root(dir: &Path) -> bool {
    dir.join("steam.exe").is_file() && dir.join("steamapps").is_dir()
}

/// 应用目录大小（KB）：平台客户端根目录（如 Steam）排除游戏库 steamapps，
/// 游戏已由各自条目统计，否则客户端条目会把整个库再算一遍、底部总占用虚高。
fn app_dir_size_kb(dir: &Path) -> u64 {
    if is_platform_client_root(dir) {
        return crate::utils::get_dir_size_safe_excluding(dir, &["steamapps"]) / 1024;
    }
    crate::utils::get_dir_size_safe(dir) / 1024
}

/// 子目录去重：若 path_j 是 path_i 的子目录，移除 path_j
/// 排序后线性扫描 O(n log n)，替代原双层循环 O(n²)
/// 按路径字典序排序，子目录必然紧跟在父目录后面
fn dedup_subdirectory_apps(apps: &mut Vec<InstalledApp>) {
    apps.sort_unstable_by(|a, b| {
        normalize_path(&a.install_location).cmp(&normalize_path(&b.install_location))
    });

    let paths: Vec<String> = apps
        .iter()
        .map(|a| normalize_path(&a.install_location))
        .collect();

    let mut remove_set: HashSet<usize> = HashSet::new();
    // 客户端根目录判定带磁盘 IO，同一父目录只判一次
    let mut client_root_cache: HashMap<String, bool> = HashMap::new();
    for i in 0..paths.len() {
        if remove_set.contains(&i) {
            continue;
        }
        for j in (i + 1)..paths.len() {
            if paths[j].starts_with(&paths[i])
                && paths[j].as_bytes().get(paths[i].len()) == Some(&b'\\')
            {
                // Steam 等平台客户端的子目录游戏是独立应用，客户端条目不吞并它们
                let parent_is_client = *client_root_cache
                    .entry(paths[i].clone())
                    .or_insert_with(|| is_platform_client_root(Path::new(&apps[i].install_location)));
                if !parent_is_client {
                    remove_set.insert(j);
                }
            } else if !paths[j].starts_with(&paths[i]) {
                // 排序后该父目录下不会再有更多子目录
                break;
            }
        }
    }

    if remove_set.is_empty() {
        return;
    }

    let mut idx = 0;
    apps.retain(|_| {
        let keep = !remove_set.contains(&idx);
        idx += 1;
        keep
    });
}

/// 计算目录下所有文件的总大小（KB）
#[cfg(windows)]
fn compute_dir_size_kb(dir: &Path) -> u64 {
    app_dir_size_kb(dir)
}

// ============================================================================
// 公共 API
// ============================================================================

/// 获取已安装应用列表（优先读取内存缓存，避免重复全量扫描）
pub fn get_installed_apps() -> Result<Vec<InstalledApp>, String> {
    crate::app_manager::cache::get_or_scan()
}

/// 增量扫描：仅刷新注册表（若 TTL 过期）
#[allow(dead_code)]
pub fn get_installed_apps_incremental() -> Result<Vec<InstalledApp>, String> {
    #[cfg(windows)]
    {
        SCANNER.scan_incremental()
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

/// 按需获取应用目录大小（延迟计算，不阻塞主扫描流程）
pub fn get_app_size(install_location: String) -> Result<u64, String> {
    #[cfg(windows)]
    {
        let dir = Path::new(&install_location);
        // 迁移后路径为目录联接，exists() 跟随重解析点到目标
        // 若目标不可达但联接本身存在，仍允许计算大小（前端的容错逻辑会自动跳过）
        if !dir.exists() && !dir.is_symlink() {
            return Err(crate::localized_format!("目录不存在: {}",
                "Folder does not exist: {}", install_location));
        }
        if !dir.exists() && dir.is_symlink() {
            return Ok(0); // 联接目标暂时不可达，返回 0
        }
        Ok(compute_dir_size_kb(dir))
    }
    #[cfg(not(windows))]
    {
        Ok(0)
    }
}

/// 检测指定路径是否被进程占用
pub fn check_process_locks(source_path: String) -> Result<ProcessLockResult, String> {
    let source = Path::new(&source_path);

    if !source.exists() {
        return Err(crate::localized_format!("源路径不存在: {}",
            "Source path does not exist: {}", source_path));
    }

    let mut sys = System::new_all();
    sys.refresh_all();

    let mut locked_processes: Vec<String> = Vec::new();
    let source_lower = source_path.to_lowercase();

    for (_, process) in sys.processes() {
        if let Some(exe_path) = process.exe() {
            let exe_str = exe_path.to_string_lossy().to_lowercase();
            if exe_str.starts_with(&source_lower) {
                let name = process.name().to_string_lossy().to_string();
                if !locked_processes.contains(&name) {
                    locked_processes.push(name);
                }
            }
        }
    }

    Ok(ProcessLockResult {
        is_locked: !locked_processes.is_empty(),
        processes: locked_processes,
    })
}

// ============================================================================
// 单元测试
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_dedup_keeps_steam_games_under_client_root() {
        let root = std::env::temp_dir().join("viap_test_dedup_steam");
        let game = root.join("steamapps").join("common").join("cs2");
        let _ = fs::create_dir_all(&game);
        let _ = fs::write(root.join("steam.exe"), b"MZ");
        let steam_app = InstalledApp {
            display_name: "Steam".to_string(),
            install_location: root.to_string_lossy().to_string(),
            display_icon: String::new(),
            estimated_size: 0,
            icon_base64: String::new(),
            icon_url: String::new(),
            registry_path: String::new(),
            publisher: String::new(),
        };
        let game_app = InstalledApp {
            display_name: "Counter-Strike 2".to_string(),
            install_location: game.to_string_lossy().to_string(),
            ..steam_app.clone()
        };
        // 客户端根目录不吞并子目录里的游戏
        let mut apps = vec![steam_app.clone(), game_app];
        dedup_subdirectory_apps(&mut apps);
        assert_eq!(apps.len(), 2);

        // 对照：普通父目录仍按原规则吞并子目录应用
        let plain_root = std::env::temp_dir().join("viap_test_dedup_plain");
        let child = plain_root.join("tool");
        let _ = fs::create_dir_all(&child);
        let parent_app = InstalledApp {
            display_name: "parent".to_string(),
            install_location: plain_root.to_string_lossy().to_string(),
            ..steam_app.clone()
        };
        let child_app = InstalledApp {
            display_name: "child".to_string(),
            install_location: child.to_string_lossy().to_string(),
            ..steam_app.clone()
        };
        let mut apps = vec![parent_app, child_app];
        dedup_subdirectory_apps(&mut apps);
        assert_eq!(apps.len(), 1);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&plain_root);
    }

    #[test]
    fn test_tier3_skips_platform_client_root() {
        let root = std::env::temp_dir().join("viap_test_tier3_client_root");
        let _ = fs::create_dir_all(root.join("steamapps"));
        let exe = root.join("steam.exe");
        let _ = fs::write(&exe, b"MZ");
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        maybe_push_app(&root, &exe, &HashSet::new(), &mut seen, &mut out);
        // 客户端根目录里的游戏由注册表列出，Tier 3 不得再把它当成普通应用
        assert!(out.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_steam_app_id_from_uninstall_string() {
        assert_eq!(
            steam_app_id("\"F:\\\\games\\\\steam\\\\steam.exe\" steam://uninstall/730"),
            Some("730")
        );
        assert_eq!(steam_app_id("\"C:\\\\App\\\\unins000.exe\" /SILENT"), None);
        assert_eq!(steam_app_id("steam://uninstall/"), None);
    }

    #[test]
    fn test_steam_game_resolves_real_dir_instead_of_client_root() {
        let root = std::env::temp_dir().join("viap_test_steam_root");
        let game_dir = root
            .join("steamapps")
            .join("common")
            .join("Counter-Strike Global Offensive");
        let _ = fs::create_dir_all(root.join("steamapps"));
        let _ = fs::create_dir_all(&game_dir);
        let _ = fs::write(
            root.join("steamapps").join("appmanifest_730.acf"),
            "\"AppState\"\n{\n\t\"installdir\"\t\t\"Counter-Strike Global Offensive\"\n}\n",
        );
        // 注册表里 InstallLocation 为空、UninstallString 指向客户端：必须解析到游戏目录而不是 root
        let uninstall = format!("\"{}\" steam://uninstall/730", root.join("steam.exe").display());
        match resolve_steam_game_location(&uninstall) {
            Some(ResolvedInstallLocation::Verified(dir)) => {
                assert_eq!(normalize_path(&dir), normalize_path(&game_dir.to_string_lossy()));
            }
            other => panic!("expected Verified game dir, got {:?}", other),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_steam_game_without_manifest_is_unverified() {
        let root = std::env::temp_dir().join("viap_test_steam_no_manifest");
        let _ = fs::create_dir_all(root.join("steamapps"));
        let uninstall = format!("\"{}\" steam://uninstall/999", root.join("steam.exe").display());
        // 找不到清单时不能回退到客户端目录，位置应视为未知
        assert!(matches!(
            resolve_steam_game_location(&uninstall),
            Some(ResolvedInstallLocation::Unverified)
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_steam_library_roots_include_vdf_paths() {
        let root = std::env::temp_dir().join("viap_test_steam_vdf");
        let _ = fs::create_dir_all(root.join("steamapps"));
        let _ = fs::write(
            root.join("steamapps").join("libraryfolders.vdf"),
            "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\libs\\\\steam2\"\n\t}\n}\n",
        );
        let roots = steam_library_roots(&root);
        let keys: Vec<String> = roots
            .iter()
            .map(|r| normalize_path(&r.to_string_lossy()))
            .collect();
        assert!(keys.contains(&normalize_path(&root.to_string_lossy())));
        assert!(keys.contains(&normalize_path("D:\\libs\\steam2")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_validate_install_dir_rejects_lone_exe() {
        let tmp = std::env::temp_dir().join("viap_test_lone_exe");
        let _ = fs::create_dir_all(&tmp);
        let exe = tmp.join("AradIns.exe");
        let _ = fs::write(&exe, b"MZ");
        // 目录名是 "viap_test_lone_exe"，与 "AradIns" 无关，且目录下无 dll/config
        assert!(!validate_install_dir(&tmp, &exe));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_validate_install_dir_accepts_app_with_dll() {
        let tmp = std::env::temp_dir().join("viap_test_app_with_dll");
        let _ = fs::create_dir_all(&tmp);
        let exe = tmp.join("MyApp.exe");
        let dll = tmp.join("helper.dll");
        let _ = fs::write(&exe, b"MZ");
        let _ = fs::write(&dll, b"MZ");
        assert!(validate_install_dir(&tmp, &exe));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_rejects_exe_isolated_in_aggregate_directory() {
        // 复现用户反馈：安装在「软件安装包」这类聚合目录里的单文件小工具，
        // 目录中其他安装包不该被算进它的大小、也不该被一起迁移
        let tmp = std::env::temp_dir().join("viap_test_aggregate_dir");
        let _ = fs::create_dir_all(&tmp);
        let tool = tmp.join("geek.exe");
        let _ = fs::write(&tool, b"MZ");
        let _ = fs::write(tmp.join("dism++x64.exe"), b"MZ");
        let _ = fs::write(tmp.join("everything-1.4.exe"), b"MZ");

        assert!(is_aggregate_directory(&tmp, &tool));
        assert!(!validate_install_dir(&tmp, &tool));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_keeps_multi_exe_suite_in_own_directory() {
        // 同套件的多 exe 目录必须仍被接受，不能被聚合目录判据误伤
        let tmp = std::env::temp_dir().join("viap_test_suite_dir");
        let _ = fs::create_dir_all(&tmp);
        let main_exe = tmp.join("MySuite.exe");
        let _ = fs::write(&main_exe, b"MZ");
        let _ = fs::write(tmp.join("MySuiteHelper.exe"), b"MZ");

        assert!(!is_aggregate_directory(&tmp, &main_exe));
        assert!(validate_install_dir(&tmp, &main_exe));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_related_stem_matching_ignores_short_names() {
        // 短词干参与比较会大量误配，必须判为无关
        assert!(!exe_stems_are_related("a", "abc"));
        assert!(!exe_stems_are_related("go", "goland"));
        assert!(exe_stems_are_related("MyApp", "myapp"));
        assert!(exe_stems_are_related("photoshop", "photoshophelper"));
    }

    /// DisplayIcon 指向合集目录里的孤立 exe 时，推导必须返回 None。
    /// 旧实现在验证失败后回落到 extract_dir_from_command_string，把同一个
    /// 目录不经验证再返回一遍，导致整个合集目录被当成安装目录统计体积。
    #[test]
    fn test_derive_rejects_lone_exe_in_collection_dir() {
        let tmp = std::env::temp_dir().join("viap_test_derive_collection");
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::create_dir_all(&tmp);
        let tool = tmp.join("tool.exe");
        let _ = fs::write(&tool, b"MZ");
        // 同目录另一个互不相关的 exe：目录名与两个 exe 均无命名关联 → 聚合目录
        let _ = fs::write(tmp.join("unrelated.exe"), b"MZ");

        let display_icon = format!(r#"{}"#, tool.to_string_lossy());
        let parsed = parse_install_location_from_string(&display_icon)
            .expect("应解析出目录与主文件");
        assert!(parsed.1.is_some(), "主文件存在时必须返回用于验证的文件路径");
        assert!(
            !validate_install_dir(&parsed.0, &parsed.1.unwrap()),
            "合集目录必须无法通过归属验证"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    /// 专属目录（目录名与 exe 同名）正常返回，验证不能误伤
    #[test]
    fn test_derive_keeps_dedicated_dir() {
        let tmp = std::env::temp_dir().join("viap_test_derive_dedicated");
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("mytool");
        let _ = fs::create_dir_all(&dir);
        let exe = dir.join("mytool.exe");
        let _ = fs::write(&exe, b"MZ");

        let display_icon = format!(r#"{}"#, exe.to_string_lossy());
        let parsed = parse_install_location_from_string(&display_icon)
            .expect("专属目录应当被解析");
        assert!(
            validate_install_dir(&parsed.0, &parsed.1.expect("主文件存在")),
            "专属目录必须通过归属验证"
        );
        assert_eq!(
            normalize_path(&parsed.0.to_string_lossy()),
            normalize_path(&dir.to_string_lossy())
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_short_identical_stem_is_related() {
        // VLC / vlc.exe：完全同名是强信号，不受最小长度限制
        assert!(exe_stems_are_related("VLC", "vlc"));
        assert!(exe_stems_are_related("go", "GO"));
        // 非完全同名的短词干仍判无关，避免短名误配
        assert!(!exe_stems_are_related("vlc", "vlcc"));
    }

    #[test]
    fn test_aggregate_dir_ignores_uninstaller_sibling() {
        // 复现鸣潮：目录名与主程序名无关联，根目录只有 launcher.exe + uninst.exe，
        // 卸载器不能被当成「另一个无关程序」把安装目录判成聚合目录
        let tmp = std::env::temp_dir().join("viap_test_wuthering");
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("Wuthering Waves");
        let _ = fs::create_dir_all(&dir);
        let launcher = dir.join("launcher.exe");
        let _ = fs::write(&launcher, b"MZ");
        let _ = fs::write(dir.join("uninst.exe"), b"MZ");

        assert!(!is_aggregate_directory(&dir, &launcher));
        assert!(validate_install_dir(&dir, &launcher));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_vlc_dir_with_short_stem_and_uninstaller() {
        // 复现 VLC：目录名与 exe 名同为 3 字符 vlc，且根目录有 vlc-cache-gen / uninstall
        let tmp = std::env::temp_dir().join("viap_test_vlc_short_stem");
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("VLC");
        let _ = fs::create_dir_all(&dir);
        let main_exe = dir.join("vlc.exe");
        let _ = fs::write(&main_exe, b"MZ");
        let _ = fs::write(dir.join("vlc-cache-gen.exe"), b"MZ");
        let _ = fs::write(dir.join("uninstall.exe"), b"MZ");

        assert!(!is_aggregate_directory(&dir, &main_exe));
        assert!(validate_install_dir(&dir, &main_exe));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_icon_and_uninstaller_are_not_main_program_evidence() {
        // 复现搜图神器：DisplayIcon 指向 .ico，卸载器是 unins000.exe，
        // 二者都不能当主程序做归属验证，应改用目录内的真实主程序
        let tmp = std::env::temp_dir().join("viap_test_icon_evidence");
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("搜图神器");
        let _ = fs::create_dir_all(&dir);
        let main_exe = dir.join("搜图神器.exe");
        let _ = fs::write(&main_exe, b"MZ");
        let ico = dir.join("vlc_launcher.ico");
        let _ = fs::write(&ico, b"ICO");
        let unins = dir.join("unins000.exe");
        let _ = fs::write(&unins, b"MZ");

        assert!(!is_main_program_exe(&ico));
        assert!(!is_main_program_exe(&unins));
        assert!(is_main_program_exe(&main_exe));
        let found = find_main_program_in_dir(&dir).expect("应找到真实主程序");
        assert_eq!(
            normalize_path(&found.to_string_lossy()),
            normalize_path(&main_exe.to_string_lossy())
        );
        assert!(validate_install_dir(&dir, &found));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_uninstaller_fallback_finds_real_main_exe() {
        // 复现无 DisplayIcon 退回 UninstallString=unins000.exe 的场景
        let tmp = std::env::temp_dir().join("viap_test_uninstaller_fallback");
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("MyApp");
        let _ = fs::create_dir_all(&dir);
        let main_exe = dir.join("MyApp.exe");
        let _ = fs::write(&main_exe, b"MZ");
        let unins = dir.join("unins000.exe");
        let _ = fs::write(&unins, b"MZ");

        assert!(!is_main_program_exe(&unins));
        let found = find_main_program_in_dir(&dir).expect("应找到真实主程序");
        assert_eq!(
            normalize_path(&found.to_string_lossy()),
            normalize_path(&main_exe.to_string_lossy())
        );
        assert!(validate_install_dir(&dir, &found));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_aggregate_dir_still_rejects_unrelated_exes() {
        // 回归：目录里同时有多个互不相关的程序时，仍须判为聚合目录
        let tmp = std::env::temp_dir().join("viap_test_aggregate_with_uninst");
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::create_dir_all(&tmp);
        let tool = tmp.join("geek.exe");
        let _ = fs::write(&tool, b"MZ");
        let _ = fs::write(tmp.join("unrelated.exe"), b"MZ");
        let _ = fs::write(tmp.join("another.exe"), b"MZ");

        assert!(is_aggregate_directory(&tmp, &tool));
        assert!(!validate_install_dir(&tmp, &tool));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_aggregate_dir_keeps_installer_packages_as_evidence() {
        // 回归：安装包（setup.exe 等）不是卸载器，必须继续算作无关程序，
        // 否则「安装包合集目录」的保护会被削掉
        let tmp = std::env::temp_dir().join("viap_test_aggregate_packages");
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::create_dir_all(&tmp);
        let tool = tmp.join("geek.exe");
        let _ = fs::write(&tool, b"MZ");
        let _ = fs::write(tmp.join("setup.exe"), b"MZ");

        assert!(is_aggregate_directory(&tmp, &tool));
        assert!(!validate_install_dir(&tmp, &tool));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_chinese_uninstaller_keeps_crossfire_dir() {
        // 复现穿越火线：UninstallString 指向中文卸载器，目录根有大量互不相关的 exe
        let tmp = std::env::temp_dir().join("viap_test_crossfire");
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("CF(2)");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join("穿越火线卸载.exe"), b"MZ");
        let _ = fs::write(dir.join("crossfire.exe"), b"MZ");
        let _ = fs::write(dir.join("GameLoader.exe"), b"MZ");
        let _ = fs::write(dir.join("QQLogin.exe"), b"MZ");
        let _ = fs::write(dir.join("CrossFire.ico"), b"ICO");

        assert!(is_installer_like_exe("穿越火线卸载.exe"));
        assert!(!is_main_program_exe(&dir.join("穿越火线卸载.exe")));
        assert!(!is_aggregate_directory(&dir, &dir.join("crossfire.exe")));
        assert!(validate_install_dir(&dir, &dir.join("crossfire.exe")));

        // 图标候选：.ico 优先，且不能把卸载器当成图标来源
        let candidates = collect_fallback_icon_paths(&dir.to_string_lossy());
        assert_eq!(
            candidates
                .first()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().to_string()),
            Some("CrossFire.ico".to_string())
        );
        assert!(candidates
            .iter()
            .all(|path| !path.to_string_lossy().contains("卸载")));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_qq_dir_short_stem_related_by_contains() {
        // 复现 QQ：目录名 QQNT 包含 exe 词干 QQ（仅 2 字符），且根目录有 QQEX.exe 等同套件程序
        let tmp = std::env::temp_dir().join("viap_test_qqnt");
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("QQNT");
        let _ = fs::create_dir_all(&dir);
        let main_exe = dir.join("QQ.exe");
        let _ = fs::write(&main_exe, b"MZ");
        let _ = fs::write(dir.join("QQEX.exe"), b"MZ");
        let _ = fs::write(dir.join("Uninstall.exe"), b"MZ");

        assert!(!is_aggregate_directory(&dir, &main_exe));
        assert!(validate_install_dir(&dir, &main_exe));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_platform_client_root_detection() {
        // Steam 客户端根目录：steam.exe + steamapps 并存，不能作为普通应用统计体积或迁移
        let root = std::env::temp_dir().join("viap_test_platform_root");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::create_dir_all(root.join("steamapps"));
        let _ = fs::write(root.join("steam.exe"), b"MZ");
        assert!(is_platform_client_root(&root));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_platform_client_root_size_excludes_steamapps() {
        // Steam 客户端根目录的体积不能把 steamapps 游戏库算进去，否则底部总占用重复统计
        let root = std::env::temp_dir().join("viap_test_platform_size");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::create_dir_all(root.join("steamapps").join("common").join("game"));
        let _ = fs::write(root.join("steam.exe"), b"MZ");
        let _ = fs::write(root.join("data.bin"), vec![0u8; 2048]);
        let _ = fs::write(
            root.join("steamapps").join("common").join("game").join("game.bin"),
            vec![0u8; 8192],
        );

        assert!(is_platform_client_root(&root));
        // 排除 steamapps 后只统计根目录文件：2 + 2048 字节 = 2 KB
        assert_eq!(app_dir_size_kb(&root), 2);
        // 对照：不排除时把游戏库也算进去
        assert_eq!(crate::utils::get_dir_size_safe(&root) / 1024, 10);
        let _ = fs::remove_dir_all(&root);
    }
}
