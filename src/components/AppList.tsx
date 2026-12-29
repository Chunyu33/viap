import { uiText, uiLocale } from '../i18n';
// 应用列表组件 — 桌面工具风格
// 表格化行布局，紧凑信息密度，弱化操作按钮视觉

import { Package, Search, X, Link2, Check, ArrowRightLeft, FolderOpen, RotateCw, LoaderCircle, ArrowUpDown, ArrowUp, ArrowDown, ShieldCheck, ShieldOff } from 'lucide-react';
import { InstalledApp } from '../types';
import { useState, useMemo, useDeferredValue, memo, useEffect, useRef } from 'react';
import FilterSelect from './FilterSelect';
import EmptyState from './EmptyState';
import { useViapStore } from '../store';
import { useDangerousPathCheck } from '../hooks/useDangerousPathCheck';

type MigrationFilter = 'all' | 'migrated' | 'not_migrated';
type DriveFilter = 'all' | 'c' | 'other';

function extractDriveLetters(apps: InstalledApp[]): string[] {
  const drives = new Set<string>();
  for (const app of apps) {
    const match = app.install_location.match(/^([A-Za-z]):/i);
    if (match) drives.add(match[1].toUpperCase());
  }
  return Array.from(drives).sort();
}

interface AppListProps {
  apps: InstalledApp[];
  loading: boolean;
  onMigrate: (app: InstalledApp) => void;
  onRestore: (app: InstalledApp) => void;
  onUninstall: (app: InstalledApp) => void;
  onOpenFolder?: (app: InstalledApp) => void;
  uninstallingKey?: string | null;
  restoringKey?: string | null;
  restoreProgressMap?: Record<string, number>;
  migratedPaths?: string[];
  selectedKeys?: Set<string>;
  onToggleSelect?: (app: InstalledApp) => void;
  /** 传入当前列表可见、可迁移的应用，由父组件决定全选/取消全选 */
  onSelectAll?: (selectableApps: InstalledApp[]) => void;
  /** 搜索/筛选条件变化时通知父组件清空选择，避免隐藏项被批量处理 */
  onClearSelection?: () => void;
  onBatchMigrate?: () => void;
  onStopBatchMigrate?: () => void;
  batchMigrating?: boolean;
  batchProgress?: { current: number; total: number };
  sizesLoading?: boolean;
  sizeMap?: Map<string, number>;
  onRefresh?: () => void;
  refreshing?: boolean;
  /** Viap 自身的安装目录，用于禁用自身的迁移/卸载按钮 */
  viapInstallPath?: string;
  /** 卸载期间锁定列表操作，避免多个文件操作并行修改应用状态。 */
  operationsLocked?: boolean;
  /** 流式扫描阶段 */
  scanPhase?: 'idle' | 'snapshot' | 'tier1' | 'tier2' | 'tier3' | 'icons' | 'sizes' | 'sizes_done' | 'done';
  /** 当前累计扫描到的应用数 */
  scanTotalCount?: number;
}

function formatSize(kb: number): string {
  if (kb === 0) return '—'; // em dash
  if (kb < 1024) return `${kb} KB`;
  if (kb < 1024 * 1024) return `${(kb / 1024).toFixed(1)} MB`;
  return `${(kb / (1024 * 1024)).toFixed(2)} GB`;
}

function AppIconFallback({ app, iconsLoading }: { app: InstalledApp; iconsLoading?: boolean }) {
  const initial = app.display_name.charAt(0).toUpperCase();
  const hue = (app.display_name.charCodeAt(0) * 37) % 360;

  // 图标仍在加载中时保留轻量动效，避免用户误以为列表卡住。
  if (iconsLoading) {
    return (
      <div className="w-7 h-7 rounded-full flex items-center justify-center flex-shrink-0 relative">
        <div
          className="absolute inset-0 rounded-full animate-spin"
          style={{
            border: '2px solid transparent',
            borderTopColor: `hsl(${hue}, 55%, 55%)`,
            borderRightColor: `hsl(${hue}, 55%, 55%)`,
          }}
        />
        <span
          className="text-[11px] font-semibold"
          style={{ color: `hsl(${hue}, 55%, 55%)`, opacity: 0.5 }}
        >
          {initial}
        </span>
      </div>
    );
  }

  return (
    <div
      className="w-7 h-7 rounded flex items-center justify-center flex-shrink-0 text-[11px] font-semibold text-white"
      style={{ background: `hsl(${hue}, 55%, 55%)` }}
      title={uiText("未能提取应用图标，显示首字母占位")}
    >
      {initial}
    </div>
  );
}

function AppIcon({ app, iconsLoading }: { app: InstalledApp; iconsLoading?: boolean }) {
  const [imageFailed, setImageFailed] = useState(false);
  const iconSource = app.icon_url || app.icon_base64;
  if (iconSource && !imageFailed) {
    return (
      <div
        className="w-7 h-7 rounded flex items-center justify-center flex-shrink-0 overflow-hidden"
        style={{ background: 'var(--color-gray-100)' }}
      >
        <img
          src={iconSource}
          alt=""
          className="w-5 h-5 object-contain"
          // 有些卸载器/辅助 exe 没有可提取图标，失败后切换到稳定占位而不是留下灰块。
          onError={() => setImageFailed(true)}
        />
      </div>
    );
  }
  return <AppIconFallback app={app} iconsLoading={iconsLoading} />;
}

const AppRow = memo(function AppRow({
  app, onMigrate, onRestore, onUninstall, onOpenFolder,
  isUninstalling, isMigrated, isRestoring,
  restoreProgress,
  isSelected, onToggleSelect, showCheckbox,
  appSize, isViap, iconsLoading, operationsLocked,
}: {
  app: InstalledApp;
  onMigrate: (app: InstalledApp) => void;
  onRestore: (app: InstalledApp) => void;
  onUninstall: (app: InstalledApp) => void;
  onOpenFolder: (app: InstalledApp) => void;
  isUninstalling: boolean;
  isMigrated: boolean;
  isRestoring: boolean;
  restoreProgress?: number;
  isSelected?: boolean;
  onToggleSelect?: (app: InstalledApp) => void;
  showCheckbox?: boolean;
  appSize?: number;
  isViap?: boolean;
  iconsLoading?: boolean;
  operationsLocked: boolean;
}) {
  const rowStyle: React.CSSProperties = {
    height: 'var(--row-height)' as unknown as string,
    padding: '0 8px',
    background: isSelected ? 'var(--bg-row-selected)' : 'transparent',
    // 行分隔线单独用 --border-color-row：液态玻璃外观下这条线会被移除
    borderBottom: '1px solid var(--border-color-row)',
  } as React.CSSProperties;

  // 位置未知（无 install_location）没有可迁移目录，和已迁移 / Viap 自身一样不参与勾选
  const canSelect = !!app.install_location && !isMigrated && !isViap;
  // 整行当作复选框的 label：点击行内空白处即切换选中。
  // 不可选 / 操作锁定统一在这里判定，行点击与复选框按钮共用同一个开关，避免两处条件写歪。
  const selectable = !!showCheckbox && canSelect && !operationsLocked;

  return (
    <div
      className={`flex items-center gap-3 transition-colors relative ${selectable ? 'cursor-pointer' : ''}`}
      style={rowStyle}
      // 点行即切换勾选，行为对齐 <label>；行内按钮所在的容器会阻止冒泡，不会被连带选中
      onClick={selectable ? () => onToggleSelect?.(app) : undefined}
      onMouseEnter={(e) => {
        if (!isSelected) (e.currentTarget as HTMLElement).style.background = 'var(--bg-row-hover)';
      }}
      onMouseLeave={(e) => {
        if (!isSelected) (e.currentTarget as HTMLElement).style.background = 'transparent';
      }}
    >
      {/* checkbox */}
      {showCheckbox && canSelect && (
        <button
          onClick={(e) => { e.stopPropagation(); onToggleSelect?.(app); }}
          disabled={operationsLocked}
          className={`flex-shrink-0 w-4 h-4 rounded-full border flex items-center justify-center ${
            isSelected
              ? ''
              : 'border-[var(--border-color-strong)] opacity-60 hover:opacity-100'
          }`}
          style={isSelected ? {
            background: 'var(--color-primary)',
            borderColor: 'var(--color-primary)',
          } : undefined}
        >
          {isSelected && <Check className="w-3 h-3 text-white" strokeWidth={3} />}
        </button>
      )}
      {showCheckbox && !canSelect && <div className="flex-shrink-0 w-4 h-4" />}

      {/* left bar for migrated */}
      {isMigrated && (
        <div
          className="absolute left-0 top-0 bottom-0 w-0.5"
          style={{ background: 'var(--color-primary)' }}
        />
      )}

      {/* icon */}
      <AppIcon app={app} iconsLoading={iconsLoading} />

      {/* name + path */}
      <div className="flex-1 min-w-0 flex items-center gap-4">
        <div className="flex items-center gap-2 min-w-0" style={{ maxWidth: '280px' }}>
          <span
            className="text-[13px] font-medium truncate"
            style={{ color: 'var(--text-primary)' }}
          >
            {app.display_name}
          </span>
          {isMigrated && (
            <span className="badge badge-success flex-shrink-0">
              <Link2 className="w-2.5 h-2.5" />
              {uiText("已迁移")}
            </span>
          )}
        </div>
        <span
          className="text-[11px] truncate flex-1 min-w-0 hidden sm:block"
          style={{ color: 'var(--text-tertiary)' }}
          title={app.install_location}
        >
          {app.install_location || uiText("位置未知（登记信息与实际文件对不上）")}
        </span>
      </div>

      {/* size */}
      <span
        className="text-[11px] tabular-nums flex-shrink-0 w-16 text-right"
        style={{ color: 'var(--text-secondary)' }}
      >
        {formatSize(appSize ?? 0)}
      </span>

      {/* actions — 用最小宽度而非固定宽度：字号调大时按钮可以变宽，避免文字换行。
          容器统一阻止冒泡：整行现在点一下就切换勾选，点按钮时不能被连带选中。 */}
      <div
        className="flex items-center gap-1 flex-shrink-0"
        style={{ minWidth: '150px', justifyContent: 'flex-end' }}
        onClick={(event) => event.stopPropagation()}
      >
        <button
          onClick={() => onOpenFolder(app)}
          disabled={operationsLocked || !app.install_location}
          className="btn btn-ghost btn-icon"
          title={app.install_location ? uiText("打开目录") : uiText("未识别到安装目录")}
        >
          <FolderOpen className="w-3.5 h-3.5" />
        </button>

        {isMigrated ? (
          <button
            onClick={() => onRestore(app)}
            disabled={operationsLocked || isRestoring}
            className="btn btn-sm h-6 text-[11px]"
            style={isRestoring ? {
              // 直接在按钮背景绘制进度条，列表行无需额外占用空间。
              background: `linear-gradient(to right, var(--color-primary-light) 0%, var(--color-primary-light) ${Math.round(restoreProgress ?? 0)}%, transparent ${Math.round(restoreProgress ?? 0)}%)`,
              borderColor: 'var(--color-primary)',
              color: 'var(--color-primary)',
            } : undefined}
          >
            {/* 恢复过程由后端推送百分比，按钮内直接展示，避免只显示 loading。 */}
            {isRestoring ? `${Math.round(restoreProgress ?? 0)}%` : uiText("还原")}
          </button>
        ) : (
          <button
            onClick={() => onMigrate(app)}
            disabled={operationsLocked || isViap || !app.install_location}
            className="btn btn-primary btn-sm h-6 text-[11px]"
            title={isViap
              ? uiText("Viap 是当前运行的应用，不可迁移自身")
              : app.install_location ? undefined : uiText("未识别到安装目录，无法迁移")}
          >
            {uiText("迁移")}
          </button>
        )}

        <button
          onClick={() => onUninstall(app)}
          disabled={operationsLocked || isUninstalling || isViap}
          className="btn btn-link btn-link-danger h-6 min-w-9 px-1.5 justify-center text-[11px]"
          title={isViap ? uiText("Viap 是当前运行的应用，不可卸载自身") : undefined}
        >
          {isUninstalling ? <LoaderCircle className="w-3.5 h-3.5 animate-spin" /> : uiText("卸载")}
        </button>
      </div>
    </div>
  );
});

function LoadingSkeleton() {
  const items = [1, 2, 3, 4, 5, 6, 7, 8];
  const rowStyle: React.CSSProperties = {
    height: 'var(--row-height)' as unknown as string,
    padding: '0 8px',
    borderBottom: '1px solid var(--border-color-row)',
  } as React.CSSProperties;

  return (
    <div className="flex flex-col">
      {items.map((i) => (
        <div key={i} className="flex items-center gap-3 animate-pulse" style={rowStyle}>
          <div className="w-4 h-4 rounded-sm" style={{ background: 'var(--bg-row-hover)' }} />
          <div className="w-7 h-7 rounded" style={{ background: 'var(--bg-row-hover)' }} />
          <div className="flex-1 min-w-0">
            <div className="h-3 rounded w-32" style={{ background: 'var(--bg-row-hover)' }} />
          </div>
          <div className="w-16 h-3 rounded" style={{ background: 'var(--bg-row-hover)' }} />
          <div className="flex gap-1" style={{ width: '130px', justifyContent: 'flex-end' }}>
            <div className="w-7 h-7 rounded" style={{ background: 'var(--bg-row-hover)' }} />
            <div className="w-12 h-7 rounded" style={{ background: 'var(--bg-row-hover)' }} />
            <div className="w-10 h-7 rounded" style={{ background: 'var(--bg-row-hover)' }} />
          </div>
        </div>
      ))}
    </div>
  );
}

export default function AppList({
  apps, loading, onMigrate, onRestore, onUninstall, onOpenFolder,
  uninstallingKey = null, restoringKey = null, migratedPaths = [],
  restoreProgressMap = {},
  selectedKeys, onToggleSelect, onSelectAll, onClearSelection, onBatchMigrate,
  onStopBatchMigrate,
  batchMigrating = false, batchProgress,
  sizesLoading = false,
  sizeMap,
  onRefresh,
  refreshing = false,
  viapInstallPath,
  operationsLocked = false,
  scanPhase,
  // scanTotalCount = 0,
}: AppListProps) {
  const defaultOpenFolder = async (app: InstalledApp) => {
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('open_folder', { path: app.install_location });
    } catch (error) {
      console.error('Failed to open folder:', error);
    }
  };
  const handleOpenFolder = onOpenFolder ?? defaultOpenFolder;
  // ── Zustand 全局 UI 状态：跨 Tab 保持 ──
  const searchQuery = useViapStore((s) => s.searchQuery);
  const setSearchQuery = useViapStore((s) => s.setSearchQuery);
  const migrationFilter = useViapStore((s) => s.migrationFilter);
  const setMigrationFilter = useViapStore((s) => s.setMigrationFilter);
  const driveFilter = useViapStore((s) => s.driveFilter as DriveFilter);
  const setDriveFilter = useViapStore((s) => s.setDriveFilter);
  const sortKey = useViapStore((s) => s.sortKey);
  const sortOrder = useViapStore((s) => s.sortOrder);
  const setSort = useViapStore((s) => s.setSort);
  const resetUI = useViapStore((s) => s.resetUI);

  // BLOCKED 应用显隐切换：默认隐藏，仅展示可安全操作的应用
  const [showBlockedApps, setShowBlockedApps] = useState(false);
  const { isBlockedPath } = useDangerousPathCheck();

  const [inputQuery, setInputQuery] = useState(searchQuery);
  const deferredSearchQuery = useDeferredValue(inputQuery);

  // 同步 inputQuery → store.searchQuery（用于跨 Tab 恢复）
  useEffect(() => { setSearchQuery(inputQuery); }, [inputQuery, setSearchQuery]);

  // 刷新时重置排序状态
  useEffect(() => {
    if (refreshing) { resetUI(); }
  }, [refreshing, resetUI]);
  const migratedPathSet = useMemo(
    () => new Set(migratedPaths.map((path) => path.toLowerCase())),
    [migratedPaths],
  );

  const isAppMigrated = (app: InstalledApp): boolean =>
    migratedPathSet.has(app.install_location.toLowerCase());

  const isViapSelfApp = (app: InstalledApp): boolean =>
    viapInstallPath
      ? app.install_location.toLowerCase().replace(/\//g, '\\') ===
        viapInstallPath.toLowerCase().replace(/\//g, '\\')
      : false;

  // 可见应用（受 BLOCKED 过滤影响）：用于筛选下拉选项的动态列表
  // 避免隐藏的 BLOCKED 应用所在盘符仍出现在盘符筛选中
  const visibleApps = useMemo(() => {
    if (showBlockedApps) return apps;
    return apps.filter(app => !isBlockedPath(app.install_location));
  }, [apps, showBlockedApps, isBlockedPath]);

  const availableDrives = useMemo(() => extractDriveLetters(visibleApps), [visibleApps]);
  const otherDrives = useMemo(() => availableDrives.filter(d => d !== 'C'), [availableDrives]);

  const filteredApps = useMemo(() => {
    const q = deferredSearchQuery.trim().toLowerCase();
    return apps.filter(app => {
      if (q && !app.display_name.toLowerCase().includes(q) && !app.install_location.toLowerCase().includes(q)) {
        return false;
      }
      if (migrationFilter !== 'all') {
        const migrated = migratedPathSet.has(app.install_location.toLowerCase());
        if (migrationFilter === 'migrated' && !migrated) return false;
        if (migrationFilter === 'not_migrated' && migrated) return false;
      }
      if (driveFilter !== 'all') {
        const dl = app.install_location.charAt(0).toUpperCase();
        if (driveFilter === 'c' && dl !== 'C') return false;
        if (driveFilter === 'other' && dl === 'C') return false;
      }
      // BLOCKED 应用默认隐藏（系统目录/浏览器/GPU 驱动等不可迁移项）
      if (!showBlockedApps && isBlockedPath(app.install_location)) {
        return false;
      }
      return true;
    });
  }, [apps, deferredSearchQuery, migrationFilter, driveFilter, migratedPathSet, showBlockedApps, isBlockedPath]);

  // 排序点击处理：同 key 三态切换 asc → desc → 清除
  const handleSort = (key: 'name' | 'size') => {
    if (sortKey === key) {
      if (sortOrder === 'asc') {
        setSort(key, 'desc');
      } else {
        setSort(null, 'asc');
      }
    } else {
      setSort(key, 'asc');
    }
  };

  // 本地内存排序，不触发任何后端调用
  const sortedApps = useMemo(() => {
    if (!sortKey) return filteredApps;
    const sorted = [...filteredApps];
    sorted.sort((a, b) => {
      let cmp: number;
      if (sortKey === 'name') {
        cmp = a.display_name.localeCompare(b.display_name, uiLocale());
      } else {
        const keyA = a.registry_path || a.install_location;
        const keyB = b.registry_path || b.install_location;
        const sizeA = sizeMap?.get(keyA) ?? sizeMap?.get(a.install_location.toLowerCase()) ?? 0;
        const sizeB = sizeMap?.get(keyB) ?? sizeMap?.get(b.install_location.toLowerCase()) ?? 0;
        cmp = sizeA - sizeB;
      }
      return sortOrder === 'desc' ? -cmp : cmp;
    });
    return sorted;
  }, [filteredApps, sortKey, sortOrder, sizeMap]);

  // 根据当前筛选/搜索结果聚合大小，跟随过滤条件实时变化
  const filteredTotalSize = useMemo(() => {
    if (!sizeMap || sizeMap.size === 0) return 0;
    let total = 0;
    for (const app of filteredApps) {
      const key = app.registry_path || app.install_location;
      total += sizeMap.get(key) ?? sizeMap.get(app.install_location.toLowerCase()) ?? 0;
    }
    return total;
  }, [filteredApps, sizeMap]);

  const migrationOptions: { value: MigrationFilter; label: string }[] = [
    { value: 'all', label: uiText("全部") },
    { value: 'migrated', label: uiText("已迁移") },
    { value: 'not_migrated', label: uiText("未迁移") },
  ];

  // 当前列表可见、可迁移的应用：排除已迁移、Viap 自身和位置未知（无 install_location）
  const selectableApps = useMemo(
    () => filteredApps.filter(a => !isAppMigrated(a) && !isViapSelfApp(a) && !!a.install_location),
    [filteredApps, migratedPathSet, viapInstallPath],
  );
  const selectableCount = selectableApps.length;

  // 搜索/筛选/BLOCKED 显隐变化后清空选择：选中项若被筛掉，批量按钮计数和实际迁移范围会对不上
  const filterStateRef = useRef({ deferredSearchQuery, migrationFilter, driveFilter, showBlockedApps });
  useEffect(() => {
    const prev = filterStateRef.current;
    if (
      prev.deferredSearchQuery !== deferredSearchQuery
      || prev.migrationFilter !== migrationFilter
      || prev.driveFilter !== driveFilter
      || prev.showBlockedApps !== showBlockedApps
    ) {
      filterStateRef.current = { deferredSearchQuery, migrationFilter, driveFilter, showBlockedApps };
      onClearSelection?.();
    }
  }, [deferredSearchQuery, migrationFilter, driveFilter, showBlockedApps, onClearSelection]);

  const driveOptions: { value: DriveFilter; label: string }[] = [
    { value: 'all', label: uiText("全部盘") },
    { value: 'c', label: uiText("C 盘") },
    { value: 'other', label: uiText("其他盘{0}", otherDrives.length > 0 ? ` (${otherDrives.join('/')})` : '') },
  ];

  if (loading) {
    const loadingHint = uiText("正在扫描应用...");
    return (
      <div className="flex-1 flex flex-col glass-surface">
        <div
          className="flex items-center gap-2 mb-2 text-[12px]"
          style={{ color: 'var(--text-tertiary)' }}
        >
          <div className="w-3.5 h-3.5 border-2 border-[var(--color-primary)] border-t-transparent rounded-full animate-spin" />
          {loadingHint}
        </div>
        <LoadingSkeleton />
      </div>
    );
  }

  if (apps.length === 0) {
    return (
      <EmptyState icon={<Package />} title={uiText("未找到可迁移的应用")} description={uiText("系统扫描未发现已安装的应用")} />
    );
  }

  return (
    <div className="flex-1 flex flex-col min-h-0">
      {/* toolbar — 允许换行：窗口变窄或字号调大时筛选器不挤压搜索框。
          左右内缩走 --toolbar-inset-x：液态玻璃下内容装进卡片，这里要收到 0 才能与卡片左边缘齐平。
          上下不要额外内边距、只用 mb-3：这样内容离标题栏与离内容卡片都是 12px，
          和另外两个模块完全一致（换行时间距由 flex 的 gap-2 提供）。 */}
      <div className="flex items-center gap-2 flex-wrap flex-shrink-0 mb-3" style={{ padding: '0 var(--toolbar-inset-x)' }}>
        {/* 搜索框与两个筛选器按容器宽度按比例伸缩：
            flex-1 让它们平分剩余空间，min-w 保证窗口很窄时不塌成一条线，
            max-w 用百分比而不是固定像素，窗口变宽时才会跟着一起变宽。
            三者上限合计 54%，剩下的宽度留给右侧图标按钮与批量操作。 */}
        <div className="relative flex-1 min-w-[170px] max-w-[30%]">
          <Search
            className="absolute left-2 top-1/2 -translate-y-1/2 w-3.5 h-3.5"
            style={{ color: 'var(--text-tertiary)' }}
          />
          <input
            type="text"
            placeholder={uiText("搜索应用...")}
            value={inputQuery}
            onChange={(e) => setInputQuery(e.target.value)}
            disabled={operationsLocked}
            className="w-full h-8 pl-7 pr-7 text-[12px] rounded border outline-none transition-colors"
            style={{
              background: 'var(--bg-input)',
              borderColor: 'var(--border-color-control)',
              color: 'var(--text-primary)',
            }}
            onFocus={(e) => { e.currentTarget.style.borderColor = 'var(--color-primary)'; }}
            onBlur={(e) => { e.currentTarget.style.borderColor = 'var(--border-color-control)'; }}
          />
          {inputQuery && (
            <button
              onClick={() => setInputQuery('')}
              disabled={operationsLocked}
              className="absolute right-1.5 top-1/2 -translate-y-1/2 w-4 h-4 flex items-center justify-center rounded-sm"
              style={{ color: 'var(--text-tertiary)' }}
              onMouseEnter={(e) => { (e.currentTarget as HTMLElement).style.color = 'var(--text-primary)'; }}
              onMouseLeave={(e) => { (e.currentTarget as HTMLElement).style.color = 'var(--text-tertiary)'; }}
            >
              <X className="w-3 h-3" />
            </button>
          )}
        </div>
        <FilterSelect
          value={migrationFilter}
          onChange={setMigrationFilter}
          options={migrationOptions}
          className="flex-1 min-w-[104px] max-w-[12%]"
          disabled={operationsLocked}
        />
        <FilterSelect
          value={driveFilter}
          onChange={setDriveFilter}
          options={driveOptions}
          className="flex-1 min-w-[104px] max-w-[20%]"
          disabled={operationsLocked}
        />
        {/* BLOCKED 应用显隐切换 + 刷新。
            原来这里多了一个 ml-1、两个按钮之间用 gap-1，与工具栏其它项的 gap-2 不同，
            一行里出现 8/8/12/4 四种间距；统一成 gap-2 后整行节奏一致。

            底色走 --bg-control：普通模式仍是原来的透明底，液态玻璃下换成与左侧下拉、
            搜索框相同的填充，整行才是同一种设计语言（之前是裸图标，与旁边的白色胶囊并排很割裂）。
            圆角、内高光由 glass.css 里与下拉共用的一组规则接管。 */}
        <span className="text-[11px] flex-shrink-0 flex items-center gap-2">
          <button
            onClick={() => setShowBlockedApps(!showBlockedApps)}
            disabled={operationsLocked}
            className="ctrl-icon flex items-center justify-center h-8 w-8 rounded border cursor-pointer transition-colors"
            style={{
              background: 'var(--bg-control)',
              borderColor: 'var(--border-color-control)',
            }}
            title={showBlockedApps ? uiText("隐藏不可迁移的系统应用") : uiText("显示所有应用（含不可迁移项）")}
            onMouseEnter={(e) => { (e.currentTarget as HTMLElement).style.background = 'var(--bg-row-hover)'; }}
            onMouseLeave={(e) => { (e.currentTarget as HTMLElement).style.background = 'var(--bg-control)'; }}
          >
            {showBlockedApps
              ? <ShieldOff className="w-3.5 h-3.5" style={{ color: 'var(--color-warning)' }} />
              : <ShieldCheck className="w-3.5 h-3.5" style={{ color: 'var(--color-primary)' }} />
            }
          </button>
          {onRefresh && (
            <button
              onClick={onRefresh}
              className="ctrl-icon flex items-center justify-center h-8 w-8 rounded border cursor-pointer transition-colors"
              style={{
                background: 'var(--bg-control)',
                borderColor: 'var(--border-color-control)',
              }}
              title={uiText("刷新应用列表")}
              disabled={operationsLocked || refreshing}
              onMouseEnter={(e) => { if (!refreshing) (e.currentTarget as HTMLElement).style.background = 'var(--bg-row-hover)'; }}
              onMouseLeave={(e) => { (e.currentTarget as HTMLElement).style.background = 'var(--bg-control)'; }}
            >
              <RotateCw className={`w-3 h-3 ${refreshing ? 'animate-spin' : ''}`} />
            </button>
          )}
        </span>

        {onToggleSelect && onSelectAll && onBatchMigrate && (
          <div className="flex items-center gap-2 ml-auto">
            <button onClick={() => onSelectAll(selectableApps)} disabled={operationsLocked} className="text-[11px] btn-link">
              {selectableCount > 0 && selectedKeys && selectedKeys.size === selectableCount
                ? uiText("取消全选")
                : uiText("全选未迁移")}
            </button>
            {batchMigrating ? (
              <button
                onClick={onStopBatchMigrate}
                className="btn h-7 text-[11px]"
                style={{ background: 'var(--color-danger)', color: 'var(--text-inverse)', borderColor: 'var(--color-danger)' }}
              >
                {batchProgress
                  ? uiText("停止 ({0}/{1})", batchProgress.current, batchProgress.total)
                  : uiText("停止")}
              </button>
            ) : (
              <button
                onClick={onBatchMigrate}
                disabled={operationsLocked || !selectedKeys || selectedKeys.size === 0}
                className="btn btn-primary h-7 text-[11px]"
                style={{
                  visibility: selectedKeys && selectedKeys.size > 0 ? 'visible' : 'hidden',
                }}
              >
                <ArrowRightLeft className="w-3 h-3" />
                {uiText("批量迁移 (")}{selectedKeys?.size ?? 0})
              </button>
            )}
          </div>
        )}
      </div>

      {/* 列表卡片：表头、列表与页脚同属一张卡片，行在卡内滚动 */}
      <div className="flex-1 min-h-0 flex flex-col glass-surface">
        {/* column header */}
        <div
          className="flex items-center gap-3 flex-shrink-0 text-[10px] uppercase tracking-wider"
          style={{
            padding: '0 8px',
            height: '24px',
            color: 'var(--text-tertiary)',
            borderBottom: '1px solid var(--border-color-divider)',
          }}
        >
          <div className="flex-shrink-0 w-4" />
          <div className="flex-shrink-0 w-7" />
          <button
            className="flex-1 min-w-0 flex items-center gap-1 cursor-pointer hover:text-[var(--text-primary)] transition-colors"
            onClick={() => handleSort('name')}
            disabled={operationsLocked}
            style={{ background: 'none', border: 'none', padding: 0, color: 'inherit', font: 'inherit' }}
          >
            {uiText("名称")}
            {sortKey === 'name' ? (
              sortOrder === 'asc'
                ? <ArrowUp className="h-3 w-3" style={{ color: 'var(--color-primary)' }} />
                : <ArrowDown className="h-3 w-3" style={{ color: 'var(--color-primary)' }} />
            ) : (
              <ArrowUpDown className="h-3 w-3 opacity-30" />
            )}
          </button>
          <button
            className="flex-shrink-0 w-16 flex items-center justify-end gap-0.5 cursor-pointer hover:text-[var(--text-primary)] transition-colors"
            onClick={() => handleSort('size')}
            disabled={operationsLocked}
            style={{ background: 'none', border: 'none', padding: 0, color: 'inherit', font: 'inherit' }}
          >
            {uiText("大小")}
            {sortKey === 'size' ? (
              sortOrder === 'asc'
                ? <ArrowUp className="h-3 w-3" style={{ color: 'var(--color-primary)' }} />
                : <ArrowDown className="h-3 w-3" style={{ color: 'var(--color-primary)' }} />
            ) : (
              <ArrowUpDown className="h-3 w-3 opacity-30" />
            )}
          </button>
          {/* 与行内操作列保持一致：最小宽度，让字号调大时表头与行同步变宽 */}
          <span className="flex-shrink-0" style={{ minWidth: '150px', textAlign: 'right' }}>{uiText("操作")}</span>
        </div>

        {/* 扫描/刷新进度提示：仅在进行中显示，不遮挡已加载的应用 */}
        {((scanPhase && scanPhase !== 'done') || refreshing) && (
          <div
            className="flex items-center gap-2 px-3 py-1.5 text-xs rounded-md mb-1 flex-shrink-0"
            style={{ background: 'var(--color-primary-light)', color: 'var(--color-primary)' }}
          >
            <LoaderCircle className="h-3 w-3 animate-spin flex-shrink-0" />
            <span>
              {refreshing && uiText("正在刷新应用列表...")}
              {!refreshing && scanPhase === 'snapshot' && uiText("已读取上次快照，正在校验应用列表...")}
              {!refreshing && scanPhase === 'tier1' && uiText("正在扫描快捷方式...")}
              {!refreshing && scanPhase === 'tier2' && uiText("正在扫描文件系统...")}
              {!refreshing && scanPhase === 'tier3' && uiText("正在加载图标...")}
              {!refreshing && scanPhase === 'icons' && uiText("正在加载图标...")}
              {!refreshing && scanPhase === 'sizes' && uiText("正在计算目录大小...")}
            </span>
          </div>
        )}

        {/* list body */}
        <div className="flex-1 min-h-0 overflow-y-auto">
          {sortedApps.length > 0 ? (
            <div className="flex flex-col">
              {sortedApps.map((app) => {
                const key = app.registry_path || app.install_location;
                const isViapSelf = isViapSelfApp(app);
                // 流式扫描完成前图标尚未全部加载
                const iconsLoading = !!scanPhase && scanPhase !== 'done' && scanPhase !== 'idle';
                return (
                  <AppRow
                    key={key}
                    app={app}
                    iconsLoading={iconsLoading}
                    onMigrate={onMigrate}
                    onRestore={onRestore}
                    onUninstall={onUninstall}
                    onOpenFolder={handleOpenFolder}
                    isUninstalling={uninstallingKey === `${app.display_name}|${app.registry_path}`}
                    isRestoring={restoringKey === `${app.display_name}|${app.registry_path}`}
                    restoreProgress={restoreProgressMap[`${app.display_name}|${app.registry_path}`]}
                    isMigrated={isAppMigrated(app)}
                    isSelected={selectedKeys?.has(key)}
                    onToggleSelect={onToggleSelect}
                    showCheckbox={!!onToggleSelect}
                    // 后台线程以 install_location 为 key 推送大小
                    // 兼容 registry-scanned 应用（key = registry_path）和非注册表应用（key = install_location）
                    appSize={sizeMap?.get(key) ?? sizeMap?.get(app.install_location.toLowerCase())}
                    isViap={isViapSelf}
                    operationsLocked={operationsLocked}
                  />
                );
              })}
            </div>
          ) : (
            <div className='flex justify-center items-center w-full h-full'>
              <EmptyState icon={<Search />} title={uiText("未找到匹配的应用")} description={uiText("尝试调整筛选条件或搜索关键词")} />
            </div>
          )}
        </div>

        {/* footer: 应用总数 + 总占用 */}
        <div
          className="flex-shrink-0 flex items-center gap-2 text-[12px]"
          style={{
            padding: '8px 0',
            color: 'var(--text-secondary)',
            borderTop: '1px solid var(--border-color-row)',
          }}
        >
          <span className="tabular-nums" style={{ color: 'var(--text-primary)' }}>
            <span className="mr-1 font-bold" style={{ color: 'var(--text-primary)' }}>
              {filteredApps.length}
            </span>
            {uiText("个应用")}
          </span>
          <span style={{ color: 'var(--border-color-strong)' }}>·</span>
          {sizesLoading ? (
            <span className="inline-block w-3 h-3 border border-[var(--color-primary)] border-t-transparent rounded-full animate-spin" />
          ) : (
            <>
              <span>{uiText("总占用")}</span>
              <span className="tabular-nums font-bold" style={{ color: 'var(--text-primary)' }}>
                {formatSize(filteredTotalSize)}
              </span>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
