// 危险路径分级检测子模块
// 对源路径做黑名单匹配，拦截不可迁移的系统目录

/// 危险路径分级
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DangerLevel {
    Blocked,   // 绝对拦截，迁移必然导致系统级不可逆损坏
    Warning,   // 高风险但可手动恢复，用户确认后放行
}

/// 危险路径匹配规则
struct DangerRule {
    pattern: &'static str,
    level: DangerLevel,
    category: &'static str,
    label: &'static str,
}

/// 危险路径检测（两级：BLOCKED / WARNING）
///
/// 对源路径做黑名单匹配，拦截以下类别的目录：
///
/// BLOCKED — 迁移必然导致系统级不可逆损坏：
/// 1. **系统核心目录**：Windows / Program Files / WindowsApps 等
/// 2. **系统级浏览器**：Edge / Chrome 安装目录（自动修复服务会覆盖 Junction）
/// 3. **GPU / 显卡驱动**：NVIDIA / AMD / Intel 驱动路径写死进服务注册表
/// 4. **结构性危险路径**：盘符根、用户配置根、Program Files 根等（见 check_structural_block）
///
/// WARNING — 迁移可能导致相关软件失效，但可手动恢复：
/// 1. **虚拟化软件**：VMware / VirtualBox / Hyper-V（含绝对路径引用）
/// 2. **数据库**：MySQL / PostgreSQL / MongoDB / Redis / SQL Server（含事务日志）
/// 3. **安全软件**：Defender / Kaspersky / ESET（含内核级驱动）
/// 4. **系统组件缓存**：VS Package Cache
/// 5. **开发工具**：Visual Studio / JetBrains（含内核映射 DLL）
/// 6. **ProgramData 根目录**（包含大量系统级配置）
///
/// 返回 Some((level, 用户可见消息)) 或 None（安全路径）
pub(crate) fn check_dangerous_path(source: &str) -> Option<(DangerLevel, String)> {
    let source_lower = source.to_lowercase();
    let source_normalized = source_lower.replace('/', "\\");

    // ── 别名路径展开：8.3 短名（PROGRA~1）/ subst 盘符 / UNC 别名能让字面
    // contains 匹配全部失守（如 C:\PROGRA~1\WindowsApps 绕过 WindowsApps 拦截）。
    // canonicalize 等价 GetFinalPathNameByHandle，可把别名展开成真实路径；
    // 返回值带 \\?\ 前缀，须剥掉后再匹配。展开失败（路径不存在等）时保留
    // 原串匹配——黑名单只是少拦一层，绝不能因展开失败而误拦。
    if let Ok(real_path) = std::fs::canonicalize(source) {
        let real_normalized = crate::utils::normalize_extended_path_prefix(
            &real_path.to_string_lossy(),
        )
        .to_lowercase()
        .replace('/', "\\");
        if real_normalized != source_normalized {
            if let Some(hit) = check_dangerous_path_normalized(&real_normalized) {
                return Some(hit);
            }
        }
    }

    check_dangerous_path_normalized(&source_normalized)
}

/// 对已归一化（小写、反斜杠、无扩展前缀）的路径执行结构性检查与规则表匹配
fn check_dangerous_path_normalized(source_normalized: &str) -> Option<(DangerLevel, String)> {
    // ── 结构性拦截优先于关键词规则 ──────────────────────────────────────
    // C:\Users\chunyu、D:\ 这类路径不含任何关键词，只能按路径形态判断；
    // 必须排在关键词表之前，否则会被 ProgramData 之类的 WARNING 规则降级
    if let Some(message) = check_structural_block(&source_normalized) {
        return Some((DangerLevel::Blocked, message));
    }

    // ── 规则表（BLOCKED 在前，WARNING 在后）──────────────────────────────
    // 顺序至关重要：c:\programdata\microsoft\windows (BLOCKED) 必须在
    // c:\programdata (WARNING) 之前，确保具体子路径不会被父路径规则降级
    let rules: &[DangerRule] = &[
        // ═══════════════════════════════════════
        // BLOCKED — 系统核心目录
        // ═══════════════════════════════════════
        DangerRule { pattern: r"c:\windows",                            level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Windows 系统目录", "Windows system folder") },
        DangerRule { pattern: r"c:\program files\windowsapps",          level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Windows 应用商店目录", "Windows Store apps folder") },
        DangerRule { pattern: r"c:\programdata\microsoft\windows",      level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Windows 系统数据目录", "Windows system data folder") },
        DangerRule { pattern: r"c:\windows\system32",          level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Windows System32 目录", "Windows System32 folder") },
        DangerRule { pattern: r"c:\windows\syswow64",          level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Windows SysWOW64 目录", "Windows SysWOW64 folder") },
        DangerRule { pattern: r"c:\windows\winsxs",            level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Windows WinSxS 组件库", "Windows WinSxS component store") },
        DangerRule { pattern: r"^c:\users$",                   level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Users 用户配置根目录", "User profiles root") },
        DangerRule { pattern: r"wpsystem",                     level: DangerLevel::Blocked, category: "系统目录", label: crate::i18n::text("Windows 商店加密数据目录", "Encrypted Windows Store data folder") },

        // ═══════════════════════════════════════
        // BLOCKED — 系统级浏览器安装目录
        // ═══════════════════════════════════════
        DangerRule { pattern: r"microsoft\edge\application",            level: DangerLevel::Blocked, category: "浏览器", label: crate::i18n::text("Microsoft Edge 安装目录", "Microsoft Edge installation folder") },
        DangerRule { pattern: r"microsoft\msedge\application",          level: DangerLevel::Blocked, category: "浏览器", label: crate::i18n::text("Microsoft Edge 安装目录", "Microsoft Edge installation folder") },
        DangerRule { pattern: r"microsoft\edgewebview\application",     level: DangerLevel::Blocked, category: "浏览器", label: crate::i18n::text("Microsoft WebView2 运行时目录", "Microsoft WebView2 runtime folder") },
        DangerRule { pattern: r"google\chrome\application",             level: DangerLevel::Blocked, category: "浏览器", label: crate::i18n::text("Google Chrome 安装目录", "Google Chrome installation folder") },
        DangerRule { pattern: r"google\chrome beta\application",        level: DangerLevel::Blocked, category: "浏览器", label: crate::i18n::text("Google Chrome Beta 安装目录", "Google Chrome Beta installation folder") },
        DangerRule { pattern: r"google\chrome dev\application",         level: DangerLevel::Blocked, category: "浏览器", label: crate::i18n::text("Google Chrome Dev 安装目录", "Google Chrome Dev installation folder") },
        DangerRule { pattern: r"bromite\application",                   level: DangerLevel::Blocked, category: "浏览器", label: crate::i18n::text("Bromite 安装目录", "Bromite installation folder") },

        // ═══════════════════════════════════════
        // BLOCKED — Microsoft Office ClickToRun
        // ═══════════════════════════════════════
        DangerRule { pattern: r"\microsoft office",                       level: DangerLevel::Blocked, category: "办公软件", label: crate::i18n::text("Microsoft Office 安装目录", "Microsoft Office installation folder") },
        DangerRule { pattern: r"programdata\microsoft\clicktorun",         level: DangerLevel::Blocked, category: "办公软件", label: crate::i18n::text("Office ClickToRun 服务目录", "Office Click-to-Run service folder") },

        // ═══════════════════════════════════════
        // BLOCKED — GPU / 显卡驱动
        // ═══════════════════════════════════════
        DangerRule { pattern: r"nvidia corporation\installer2",         level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("NVIDIA 驱动安装目录", "NVIDIA driver installation folder") },
        DangerRule { pattern: r"nvidia\displaydriver",                  level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("NVIDIA 显卡驱动目录", "NVIDIA graphics driver folder") },
        DangerRule { pattern: r"\nvidia corporation",                   level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("NVIDIA 驱动目录", "NVIDIA driver folder") },
        DangerRule { pattern: r"\nvidia\",                              level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("NVIDIA 驱动目录", "NVIDIA driver folder") },
        DangerRule { pattern: r"amd\ccc2",                             level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("AMD 显卡控制中心目录", "AMD graphics control center folder") },
        DangerRule { pattern: r"advanced micro devices",               level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("AMD 驱动目录", "AMD driver folder") },
        DangerRule { pattern: r"intel\graphics",                       level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("Intel 核显驱动目录", "Intel integrated graphics driver folder") },
        DangerRule { pattern: r"intel\intelgraphicscontrolpanel",      level: DangerLevel::Blocked, category: "GPU驱动", label: crate::i18n::text("Intel 显卡控制面板目录", "Intel graphics control panel folder") },

        // ═══════════════════════════════════════
        // BLOCKED — .NET Runtime
        // ═══════════════════════════════════════
        DangerRule { pattern: r"c:\program files\dotnet",                 level: DangerLevel::Blocked, category: "运行时", label: crate::i18n::text(".NET Runtime 安装目录", ".NET runtime installation folder") },

        // ═══════════════════════════════════════
        // WARNING — 虚拟化软件
        // ═══════════════════════════════════════
        DangerRule { pattern: r"vmware",         level: DangerLevel::Warning, category: "虚拟化", label: crate::i18n::text("VMware 目录", "VMware folder") },
        DangerRule { pattern: r"virtualbox",     level: DangerLevel::Warning, category: "虚拟化", label: crate::i18n::text("VirtualBox 目录", "VirtualBox folder") },
        DangerRule { pattern: r"hyper-v",        level: DangerLevel::Warning, category: "虚拟化", label: crate::i18n::text("Hyper-V 目录", "Hyper-V folder") },

        // ═══════════════════════════════════════
        // WARNING — 数据库
        // ═══════════════════════════════════════
        DangerRule { pattern: r"mysql",                level: DangerLevel::Warning, category: "数据库", label: crate::i18n::text("MySQL 数据目录", "MySQL data folder") },
        DangerRule { pattern: r"postgresql",           level: DangerLevel::Warning, category: "数据库", label: crate::i18n::text("PostgreSQL 数据目录", "PostgreSQL data folder") },
        DangerRule { pattern: r"mongodb",              level: DangerLevel::Warning, category: "数据库", label: crate::i18n::text("MongoDB 数据目录", "MongoDB data folder") },
        DangerRule { pattern: r"redis",                level: DangerLevel::Warning, category: "缓存服务", label: crate::i18n::text("Redis 数据目录", "Redis data folder") },
        DangerRule { pattern: r"microsoft sql server", level: DangerLevel::Warning, category: "数据库", label: crate::i18n::text("SQL Server 数据目录", "SQL Server data folder") },
        DangerRule { pattern: r"elasticsearch",          level: DangerLevel::Warning, category: "数据库", label: crate::i18n::text("Elasticsearch 数据目录", "Elasticsearch data folder") },
        DangerRule { pattern: r"rabbitmq",               level: DangerLevel::Warning, category: "数据库", label: crate::i18n::text("RabbitMQ 数据目录", "RabbitMQ data folder") },
        DangerRule { pattern: r"kafka",                  level: DangerLevel::Warning, category: "数据库", label: crate::i18n::text("Kafka 数据目录", "Kafka data folder") },

        // ═══════════════════════════════════════
        // WARNING — 安全软件
        // ═══════════════════════════════════════
        DangerRule { pattern: r"windows defender", level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("Windows Defender 目录", "Windows Defender folder") },
        DangerRule { pattern: r"kaspersky",        level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("Kaspersky 目录", "Kaspersky folder") },
        DangerRule { pattern: r"eset",             level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("ESET 目录", "ESET folder") },
        DangerRule { pattern: r"norton",          level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("Norton 安全软件目录", "Norton security folder") },
        DangerRule { pattern: r"symantec",        level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("Symantec 目录", "Symantec folder") },
        DangerRule { pattern: r"mcafee",          level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("McAfee/Trellix 目录", "McAfee/Trellix folder") },
        DangerRule { pattern: r"360安全",          level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("360 安全卫士目录", "360 Safe Guard folder") },
        DangerRule { pattern: r"360total",        level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("360 Total Security 目录", "360 Total Security folder") },
        DangerRule { pattern: r"huorong",         level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("火绒安全目录", "Huorong Internet Security folder") },
        DangerRule { pattern: r"bitdefender",     level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("Bitdefender 目录", "Bitdefender folder") },
        DangerRule { pattern: r"malwarebytes",    level: DangerLevel::Warning, category: "安全软件", label: crate::i18n::text("Malwarebytes 目录", "Malwarebytes folder") },

        // ═══════════════════════════════════════
        // WARNING — 系统组件缓存
        // ═══════════════════════════════════════
        DangerRule { pattern: r"package cache",  level: DangerLevel::Warning, category: "系统组件", label: "Visual Studio Package Cache" },

        // ═══════════════════════════════════════
        // WARNING — 开发工具
        // ═══════════════════════════════════════
        DangerRule { pattern: r"microsoft visual studio", level: DangerLevel::Warning, category: "开发工具", label: crate::i18n::text("Visual Studio 安装目录", "Visual Studio installation folder") },
        DangerRule { pattern: r"jetbrains",              level: DangerLevel::Warning, category: "开发工具", label: crate::i18n::text("JetBrains IDE 目录", "JetBrains IDE folder") },
        DangerRule { pattern: r"\microsoft vs code", level: DangerLevel::Warning, category: "开发工具", label: crate::i18n::text("VSCode 安装目录", "VS Code installation folder") },

        // ═══════════════════════════════════════
        // WARNING — 即时通讯应用数据
        // ═══════════════════════════════════════
        DangerRule { pattern: r"wechat files",  level: DangerLevel::Warning, category: "缓存服务", label: crate::i18n::text("微信数据目录", "WeChat data folder") },
        DangerRule { pattern: r"tencent files", level: DangerLevel::Warning, category: "缓存服务", label: crate::i18n::text("腾讯系应用数据目录", "Tencent app data folder") },

        // ═══════════════════════════════════════
        // WARNING — 游戏平台库
        // ═══════════════════════════════════════
        DangerRule { pattern: r"steamapps", level: DangerLevel::Warning, category: "游戏平台", label: crate::i18n::text("Steam 游戏库目录", "Steam library folder") },

        // ═══════════════════════════════════════
        // WARNING — ProgramData 根目录
        // 必须排在 c:\programdata\microsoft\windows (BLOCKED) 之后
        // ═══════════════════════════════════════
        DangerRule { pattern: r"c:\programdata", level: DangerLevel::Warning, category: "系统目录", label: crate::i18n::text("ProgramData 根目录", "ProgramData root") },
    ];

    /// 路径匹配：支持 ^pattern$ 精确匹配（如 ^c:\users$ 只匹配根目录，不匹配子目录），
    /// 其余规则用 contains 前缀匹配。确保 Blocked First 原则：BLOCKED 规则先遍历，
    /// 命中即返回，不会降级为 WARNING。
    fn match_path(source: &str, pattern: &str) -> bool {
        let is_exact = pattern.starts_with('^') && pattern.ends_with('$');
        let match_pattern = if is_exact { &pattern[1..pattern.len()-1] } else { pattern };
        if is_exact { source == match_pattern } else { source.contains(match_pattern) }
    }

    for rule in rules {
        if match_path(&source_normalized, rule.pattern) {
            match rule.level {
                DangerLevel::Blocked => {
                    return Some((
                        DangerLevel::Blocked,
                        blocked_message(rule.category, rule.label),
                    ));
                }
                DangerLevel::Warning => {
                    // WARNING 返回简短标签信息；详细风险说明由前端弹窗展示
                    return Some((DangerLevel::Warning, crate::localized_format!("高风险目录：{label}（{category}）",
                            "High-risk folder: {label} ({category})",
                        label = rule.label,
                        category = category_label(rule.category),
                    )));
                }
            }
        }
    }

    None
}

fn category_label(category: &str) -> &str {
    match category {
        "系统目录" => crate::i18n::text("系统目录", "System folder"),
        "浏览器" => crate::i18n::text("浏览器", "Browser"),
        "GPU驱动" => crate::i18n::text("GPU驱动", "GPU driver"),
        "办公软件" => crate::i18n::text("办公软件", "Office software"),
        "运行时" => crate::i18n::text("运行时", "Runtime"),
        "虚拟化" => crate::i18n::text("虚拟化", "Virtualization"),
        "数据库" => crate::i18n::text("数据库", "Database"),
        "缓存服务" => crate::i18n::text("缓存服务", "Cache service"),
        "安全软件" => crate::i18n::text("安全软件", "Security software"),
        "系统组件" => crate::i18n::text("系统组件", "System component"),
        "开发工具" => crate::i18n::text("开发工具", "Developer tool"),
        "游戏平台" => crate::i18n::text("游戏平台", "Game platform"),
        other => other,
    }
}

/// 组装 BLOCKED 提示文案（关键词规则与结构性规则共用，避免两处文案漂移）
fn blocked_message(category: &str, label: &str) -> String {
    let tip = match category {
        "系统目录" => crate::i18n::text("迁移系统核心目录会导致 Windows 组件崩溃，无法开机。", "Moving core Windows folders can break system components and prevent Windows from booting."),
        "浏览器"   => crate::i18n::text("浏览器安装目录含有系统级注册和自动修复机制，迁移后 Junction 会被自动覆盖，且所有扩展插件将损坏。\n如需释放空间，请迁移浏览器的缓存目录（在「数据迁移」页面的快捷项中）。", "Browser registration and self-repair can overwrite the junction and break extensions.\nTo free space, move the browser cache from the Data Migration page."),
        "GPU驱动"  => crate::i18n::text("GPU 驱动路径写死进系统服务注册表，迁移后驱动无法加载，轻则降级到基本显示模式，重则蓝屏。", "System services reference fixed GPU driver paths. Moving a driver can force Windows into basic display mode or cause a system crash."),
        "办公软件" => crate::i18n::text("Microsoft Office 使用 ClickToRun 虚拟化安装机制，迁移后自动修复服务会覆盖 Junction，COM 注册表记录无法跟随迁移。", "Office Click-to-Run self-repair can overwrite the junction, and COM registration may still reference the original installation."),
        "运行时"   => crate::i18n::text(".NET 运行时路径被大量应用和系统组件硬编码引用，迁移后依赖 .NET 的应用将无法启动。", "Apps and system components reference fixed .NET runtime paths. Moving the runtime can prevent dependent apps from starting."),
        "开发工具" => crate::i18n::text("开发工具目录含被 Windows 内核内存映射的 DLL 和后台语言服务，复制阶段容易失败，迁移前需完全退出所有相关进程。", "Developer tools keep DLLs mapped and run background language services. Exit all related processes before copying their files."),
        _          => crate::i18n::text("该目录包含系统级组件，不支持迁移。", "This folder contains system components and cannot be migrated."),
    };
    crate::localized_format!("🚫 无法迁移：{label} 属于「{category}」，不支持迁移。\n\n{tip}",
            "Cannot migrate {label}. It belongs to a protected category ({category}).\n\n{tip}",
        label = label,
        category = category_label(category),
        tip = tip,
    )
}

/// 结构性危险路径检测（关键词规则覆盖不到、但绝不允许迁移的路径形态）
///
/// 单独成函数的原因：`C:\Users\chunyu`、`D:\`、`C:\Program Files` 这类路径不含任何
/// 危险关键词，靠 contains 匹配识别不出来，但它们一旦被迁移就是不可逆的系统损坏。
/// 返回 Some(提示文案) 表示必须 BLOCKED。
fn check_structural_block(source_normalized: &str) -> Option<String> {
    let trimmed = source_normalized.trim_end_matches('\\');
    let segments: Vec<&str> = trimmed.split('\\').filter(|part| !part.is_empty()).collect();
    let is_drive_letter = |segment: &str| {
        let bytes = segment.as_bytes();
        bytes.len() == 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
    };

    if segments.is_empty() {
        return None;
    }

    // 1) 盘符根：迁移整个卷既不可能成功也没意义
    if segments.len() == 1 && is_drive_letter(segments[0]) {
        return Some(blocked_message("系统目录", crate::i18n::text("磁盘根目录", "Drive root")));
    }

    // 2) 用户配置根：C:\Users\<用户名>，或与 USERPROFILE / APPDATA / LOCALAPPDATA 完全一致
    //（配置目录被策略搬到别的盘时，后一条判断才覆盖得到）
    let is_profile_root = segments.len() == 3
        && is_drive_letter(segments[0])
        && segments[1] == "users"
        || ["userprofile", "appdata", "localappdata"].iter().any(|var| {
            std::env::var(var)
                .ok()
                .map(|value| value.to_lowercase().replace('/', "\\"))
                .map(|value| value.trim_end_matches('\\').to_string() == trimmed)
                .unwrap_or(false)
        });
    if is_profile_root {
        return Some(blocked_message("系统目录", crate::i18n::text("用户配置根目录", "User profile root")));
    }

    // 3) Program Files 系列根目录（子目录仍然允许迁移）
    if segments.len() >= 2 {
        let last = segments[segments.len() - 1];
        if matches!(last, "program files" | "program files (x86)" | "program files (arm)") {
            return Some(blocked_message("系统目录", crate::i18n::text("Program Files 根目录", "Program Files root")));
        }
    }

    // 4) 盘符根下由系统独占的目录（任意盘符，带 $ 的名字也要覆盖）
    if segments.len() == 2 {
        let root_child = segments[1];
        const SYSTEM_ROOT_CHILDREN: &[&str] = &[
            "$recycle.bin",
            "system volume information",
            "recovery",
            "boot",
            "config.msi",
            "perflogs",
            "msocache",
            "$windows.~bt",
            "$windows.~ws",
        ];
        if SYSTEM_ROOT_CHILDREN.contains(&root_child) {
            return Some(blocked_message("系统目录", crate::i18n::text("系统保留目录", "Reserved system folder")));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_blocked(path: &str) -> bool {
        matches!(check_dangerous_path(path), Some((DangerLevel::Blocked, _)))
    }

    #[test]
    fn blocks_drive_roots_and_system_root_children() {
        assert!(is_blocked(r"C:\"));
        assert!(is_blocked(r"c:"));
        assert!(is_blocked(r"D:\"));
        assert!(is_blocked(r"C:\$Recycle.Bin"));
        assert!(is_blocked(r"D:\System Volume Information"));
        assert!(is_blocked(r"C:\Recovery"));
        assert!(is_blocked(r"C:\Boot"));
    }

    #[test]
    fn blocks_user_profile_root_but_not_its_subfolders() {
        // 用户配置根目录被迁移会导致登录服务失效，必须拦下
        assert!(is_blocked(r"C:\Users\chunyu"));
        assert!(is_blocked(r"D:\Users\someone"));
        // 但用户目录下的普通文件夹仍然允许迁移
        assert!(!is_blocked(r"C:\Users\chunyu\Documents"));
        assert!(!is_blocked(r"C:\Users\chunyu\AppData\Local\Wand"));
    }

    #[test]
    fn blocks_program_files_root_but_not_installed_apps() {
        assert!(is_blocked(r"C:\Program Files"));
        assert!(is_blocked(r"C:\Program Files (x86)"));
        assert!(!is_blocked(r"C:\Program Files\SomeApp"));
        assert!(!is_blocked(r"D:\Program Files\SomeApp"));
    }

    #[test]
    fn blocked_rules_still_win_over_warning_rules() {
        // c:\programdata\microsoft\windows 必须仍是 BLOCKED，不能被 programdata 的 WARNING 降级
        assert!(is_blocked(r"C:\ProgramData\Microsoft\Windows"));
        assert!(matches!(
            check_dangerous_path(r"C:\ProgramData"),
            Some((DangerLevel::Warning, _))
        ));
    }

    #[test]
    fn normal_data_folders_are_not_flagged() {
        assert!(check_dangerous_path(r"D:\software\other\Clash Verge").is_none());
        assert!(check_dangerous_path(r"C:\Users\chunyu\AppData\Local\Programs\antigravity").is_none());
        assert!(check_dangerous_path(r"D:\C_Map\link\Wand").is_none());
    }
}
