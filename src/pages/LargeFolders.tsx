import { uiText } from '../i18n';
// 数据迁移页面 — 桌面工具风格
// 紧凑行布局，弱化操作视觉

import { useEffect, useState, useMemo, useCallback, useContext, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { open, confirm } from '@tauri-apps/plugin-dialog';
import {
  RefreshCw, FolderOpen, AlertTriangle,
  Link2, Undo2, Plus, X, Loader2, Check,
  Monitor, FileText, Download, Image, Video,
  MessageCircle, Building2, Users, Phone, Bird, Send, Globe, Code, Package, Palette, Film, ArrowRightLeft,
} from 'lucide-react';
import Toast, { useToast } from '../components/Toast';
import EmptyState from '../components/EmptyState';
import Modal from '../components/Modal';
import MigrationModal from '../components/MigrationModal';
import TargetPickerDialog from '../components/TargetPickerDialog';
import { useDangerousPathCheck, WarningInfo } from '../hooks/useDangerousPathCheck';
import WarningConfirmDialog from '../components/WarningConfirmDialog';
import BatchMigrationReport from '../components/BatchMigrationReport';
import { useViapStore } from '../store';
import {
  buildTargetOverwritePrompt,
  formatMigrationFailureMessage,
  inspectTargetDirectory,
  parseTargetExistsConflict,
} from '../utils/migrationMessages';
import {
  buildBatchConfirmMessage, getAvailableSpaceForPath, type BatchReportItem,
} from '../utils/batchMigration';
import {
  LargeFolder, ProcessLockResult, LargeFolderSizeEvent,
  MigrationProgressEvent,
  MigrationResult, MigrationStep, TabType,
} from '../types';
import { TabNavigationContext } from '../App';
import { readLocalUserSettings } from '../utils/userSettings';
import AppDataAccordion from './largeFolders/AppDataAccordion';
import { appDataGroupTitle } from './largeFolders/appDataGroups';

function formatSize(bytes: number): string {
  if (bytes === 0) return '--';
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB', 'TB'];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return parseFloat((bytes / Math.pow(k, i)).toFixed(2)) + ' ' + sizes[i];
}

function getFolderIcon(iconId: string) {
  const map: Record<string, React.ReactNode> = {
    desktop: <Monitor className="w-4 h-4" />,
    documents: <FileText className="w-4 h-4" />,
    downloads: <Download className="w-4 h-4" />,
    pictures: <Image className="w-4 h-4" />,
    videos: <Video className="w-4 h-4" />,
    wechat: <MessageCircle className="w-4 h-4" />,
    wxwork: <Building2 className="w-4 h-4" />,
    qq: <Users className="w-4 h-4" />,
    dingtalk: <Phone className="w-4 h-4" />,
    feishu: <Bird className="w-4 h-4" />,
    telegram: <Send className="w-4 h-4" />,
    chrome_cache: <Globe className="w-4 h-4" />,
    edge_cache: <Globe className="w-4 h-4" />,
    vscode_extensions: <Code className="w-4 h-4" />,
    // 新增 IDE 模板统一使用代码图标，保持列表视觉密度一致。
    vscode_user_data: <Code className="w-4 h-4" />,
    cursor_appdata: <Code className="w-4 h-4" />,
    cursor_extensions: <Code className="w-4 h-4" />,
    npm_global: <Package className="w-4 h-4" />,
    npm_cache: <Package className="w-4 h-4" />,
    yarn_cache: <Package className="w-4 h-4" />,
    gradle_cache: <Package className="w-4 h-4" />,
    maven_repository: <Package className="w-4 h-4" />,
    cargo_home: <Package className="w-4 h-4" />,
    rustup_home: <Package className="w-4 h-4" />,
    pip_cache: <Package className="w-4 h-4" />,
    uv_cache: <Package className="w-4 h-4" />,
    nuget_packages: <Package className="w-4 h-4" />,
    docker_data: <Package className="w-4 h-4" />,
    dotnet_data: <Package className="w-4 h-4" />,
    adobe_appdata: <Palette className="w-4 h-4" />,
    adobe_localdata: <Palette className="w-4 h-4" />,
    jianying_appdata: <Film className="w-4 h-4" />,
    jianying_localdata: <Film className="w-4 h-4" />,
    // AI 工具目录没有统一品牌图标，使用代码图标避免引入额外依赖。
    claude_code: <Code className="w-4 h-4" />,
    codex_data: <Code className="w-4 h-4" />,
    devin_data: <Code className="w-4 h-4" />,
    ollama_data: <Code className="w-4 h-4" />,
    comfyui_data: <Code className="w-4 h-4" />,
    gemini_data: <Code className="w-4 h-4" />,
    // 新增的 AI 客户端共用「代码」图标；模型缓存用「包」图标，扫列表时一眼能分出大类。
    ai_data: <Code className="w-4 h-4" />,
    ai_models: <Package className="w-4 h-4" />,
  };
  return map[iconId] || <FolderOpen className="w-4 h-4" />;
}

/** 比较路径时用的归一化形式：去掉尾部斜杠、统一分隔符与大小写 */
function normalizePathForCompare(path: string): string {
  return path.replace(/[/\\]+$/, '').replace(/\//g, '\\').toLowerCase();
}

/** 从 localStorage 读取默认数据迁移目录，仅非 C 盘路径有效 */
function loadDataDefaultTarget(): string | null {
  const path = readLocalUserSettings().defaultDataTargetPath;
  // C 盘路径视为无效，需由用户重新选择。
  if (!path || path.startsWith('C:') || path.startsWith('c:')) return null;
  return path;
}

/**
 * 解析数据迁移目标目录：优先使用默认设置，否则引导配置或手动选择
 * 返回选中的目标路径，null 表示用户取消操作
 *
 * 使用自定义 TargetPickerDialog 替代原生 confirm 弹窗，
 * 以区分「使用默认」「自定义目录」和「X 关闭」三个独立操作。
 */
async function resolveDataMigrationTarget(
  defaultPath: string | null,
  folderName: string,
  navigateToSettings: ((tab: TabType) => void) | null,
  showTargetPicker: (defaultPath: string, itemName: string) => Promise<'default' | 'custom' | null>,
): Promise<string | null> {
  if (defaultPath) {
    const action = await showTargetPicker(defaultPath, uiText("文件夹 \"{0}\" 将迁移到此目录", folderName));
    if (action === 'default') return defaultPath;
    if (action === null) return null;
    // action === 'custom' → 继续往下打开文件夹选择器
  } else {
    // 无有效默认路径，引导前往设置
    const goSettings = await confirm(
      uiText("未设置默认迁移目录。\n\n是否前往设置页进行配置？"),
      { title: uiText("未配置迁移目录"), kind: 'info', okLabel: uiText("前往设置"), cancelLabel: uiText("取消") },
    );
    if (goSettings) {
      navigateToSettings?.('settings');
    }
    return null;
  }

  // 用户选择自定义目录
  const targetDir = await open({
    directory: true,
    multiple: false,
    title: uiText("选择迁移目录文件夹 - {0}", folderName),
  });
  return targetDir as string | null;
}

function RiskConfirmModal({
  isOpen, folder, onConfirm, onCancel,
}: {
  isOpen: boolean; folder: LargeFolder | null; onConfirm: () => void; onCancel: () => void;
}) {
  if (!folder) return null;
  const isSystem = folder.folder_type === 'System';

  return (
    // 图标与标题属于内容的一部分，不单独占一条标题栏；关闭入口是底部的「取消」
    <Modal isOpen={isOpen} onClose={onCancel} width={440} bodyClassName="flex-1 overflow-y-auto p-6">
        <div className="flex items-center gap-3 mb-4">
          <div className="w-9 h-9 rounded flex items-center justify-center" style={{ background: isSystem ? 'var(--color-danger-light)' : 'var(--color-warning-light)' }}>
            <AlertTriangle className="w-5 h-5" style={{ color: isSystem ? 'var(--color-danger)' : 'var(--color-warning)' }} />
          </div>
          <div>
            <h3 className="text-[14px] font-semibold" style={{ color: 'var(--text-primary)' }}>
              {isSystem ? uiText("高风险操作") : uiText("确认迁移")}
            </h3>
            <p className="text-[11px]" style={{ color: 'var(--text-tertiary)' }}>
              {folder.display_name} — {formatSize(folder.size)}
            </p>
          </div>
        </div>

        <div className="mb-5 text-[12px] leading-relaxed" style={{ color: 'var(--text-secondary)' }}>
          {isSystem ? (
            <>
              <p className="mb-2">{uiText("迁移系统文件夹")} <strong>{folder.display_name}</strong> {uiText("可能导致：")}</p>
              <ul className="list-disc pl-4 mb-2">
                <li>{uiText("部分应用无法正常访问该文件夹")}</li>
                <li>{uiText("Windows 系统功能异常")}</li>
                <li>{uiText("OneDrive 等服务出现问题")}</li>
              </ul>
            </>
          ) : (
            <>
              <p className="mb-2">{uiText("即将迁移")} <strong>{folder.display_name}</strong>{uiText("。")}</p>
              <ul className="list-disc pl-4">
                <li>{uiText("请确认已关闭相关应用")}</li>
                <li>{uiText("目标磁盘需有足够空间")}</li>
              </ul>
            </>
          )}
        </div>

        <div className="flex justify-end gap-2">
          <button onClick={onCancel} className="btn h-7 text-[12px]">{uiText("取消")}</button>
          <button onClick={onConfirm} className="btn btn-danger h-7 text-[12px]">
            {isSystem ? uiText("我了解风险，继续") : uiText("确认迁移")}
          </button>
        </div>
    </Modal>
  );
}

function FolderRow({
  folder, onMigrate, onRestore, onOpenFolder, onRemove,
  isMigrating, isRestoring,
  restoreProgress,
  showCheckbox, isSelected, onToggleSelect,
}: {
  folder: LargeFolder;
  onMigrate: (f: LargeFolder) => void;
  onRestore: (f: LargeFolder) => void;
  onOpenFolder: (path: string) => void;
  onRemove?: (f: LargeFolder) => void;
  isMigrating?: boolean;
  isRestoring?: boolean;
  restoreProgress?: number;
  showCheckbox?: boolean;
  isSelected?: boolean;
  onToggleSelect?: (f: LargeFolder) => void;
}) {
  const notFound = !folder.exists;
  const isSystem = folder.folder_type === 'System';
  const isCustom = folder.folder_type === 'Custom';

  const rowStyle: React.CSSProperties = {
    height: 'var(--row-height)' as unknown as string,
    padding: '0 8px',
    borderBottom: '1px solid var(--border-color-row)',
    opacity: notFound ? 0.4 : 1,
  } as React.CSSProperties;

  // 整行当作复选框的 label：点行内空白处即切换选中。
  // 已迁移（junction）与「未检测到」的条目都没有可迁移目标，两者都不给勾选，
  // 否则批量迁移只会把它们逐个跑成失败。
  const selectable = !!showCheckbox && !folder.is_junction && folder.exists;

  return (
    <div
      className={`flex items-center gap-3 ${selectable ? 'cursor-pointer' : ''}`}
      style={rowStyle}
      // 点行即切换勾选，行为对齐 <label>；行尾按钮所在容器会阻止冒泡
      onClick={selectable ? () => onToggleSelect?.(folder) : undefined}
      onMouseEnter={(e) => { (e.currentTarget as HTMLElement).style.background = 'var(--bg-row-hover)'; }}
      onMouseLeave={(e) => { (e.currentTarget as HTMLElement).style.background = 'transparent'; }}
    >
      {/* 批量选择复选框 — 已迁移与未检测到的条目不给勾选，但仍占位保持列对齐 */}
      {selectable && (
        <div
          className="flex items-center justify-center w-4 h-4 rounded-full border cursor-pointer flex-shrink-0"
          style={{
            borderColor: isSelected ? 'var(--color-primary)' : 'var(--border-color-strong)',
            background: isSelected ? 'var(--color-primary)' : 'transparent',
          }}
          onClick={(e) => { e.stopPropagation(); onToggleSelect?.(folder); }}
        >
          {isSelected && <Check className="w-3 h-3" style={{ color: '#fff' }} />}
        </div>
      )}
      {showCheckbox && !selectable && (
        <div className="w-4 h-4 flex-shrink-0" />
      )}
      {/* icon */}
      <div className="w-7 h-7 rounded flex items-center justify-center flex-shrink-0" style={{ color: 'var(--text-secondary)' }}>
        {getFolderIcon(folder.icon_id)}
      </div>

      {/* info */}
      <div className="flex-1 min-w-0 flex items-center gap-3">
        <span className="text-[13px] font-medium truncate" style={{ color: 'var(--text-primary)', maxWidth: '200px' }}>
          {folder.display_name}
        </span>
        <div className="flex items-center gap-1.5 flex-shrink-0">
          {notFound && <span className="badge" style={{ color: 'var(--text-tertiary)' }}>{uiText("未检测到")}</span>}
          {!notFound && isSystem && !folder.is_junction && (
            <span className="badge" style={{ color: 'var(--color-warning)', background: 'var(--color-warning-light)' }}>{uiText("系统")}</span>
          )}
          {isCustom && <span className="badge badge-primary">{uiText("自定义")}</span>}
          {folder.is_junction && <span className="badge badge-success"><Link2 className="w-2.5 h-2.5" />{uiText("已迁移")}</span>}
        </div>
        <span className="text-[11px] truncate flex-1 min-w-0" style={{ color: 'var(--text-tertiary)' }} title={folder.path}>
          {folder.is_junction && folder.junction_target
            ? `→ ${folder.junction_target}`
            : notFound ? uiText("默认: {0}", folder.path) : folder.path}
        </span>
      </div>

      {/* size —— 已迁移（junction）条目显示真实数据体积：徽标与目标路径已标明数据在目标盘，
          这里展示的是「这次迁移释放了多少」，不再用 -- 掩盖 */}
      <span className="text-[11px] tabular-nums flex-shrink-0 w-20 text-right" style={{ color: 'var(--text-secondary)' }}>
        {notFound ? '--' : formatSize(folder.size)}
      </span>

      {/* actions — 容器统一阻止冒泡：整行现在点一下就切换勾选，点按钮时不能被连带选中 */}
      <div className="flex items-center gap-1 flex-shrink-0" onClick={(event) => event.stopPropagation()}>
        {!notFound && (
          <button onClick={() => onOpenFolder(folder.path)} className="btn btn-ghost btn-icon" title={uiText("打开目录")}>
            <FolderOpen className="w-3.5 h-3.5" />
          </button>
        )}
        {isCustom && !folder.is_junction && onRemove && (
          <button onClick={() => onRemove(folder)} className="btn btn-ghost btn-icon" title={uiText("移除")}>
            <X className="w-3.5 h-3.5" />
          </button>
        )}

        {notFound ? (
          <span className="text-[11px] mr-2" style={{ color: 'var(--text-tertiary)' }}>{uiText("不可用")}</span>
        ) : folder.is_junction ? (
          <button
            onClick={() => onRestore(folder)}
            disabled={isRestoring}
            className="btn btn-sm h-6 text-[11px]"
            style={isRestoring ? {
              // 行内按钮绘制恢复进度，避免另加列导致表格抖动。
              background: `linear-gradient(to right, var(--color-primary-light) 0%, var(--color-primary-light) ${Math.round(restoreProgress ?? 0)}%, transparent ${Math.round(restoreProgress ?? 0)}%)`,
              borderColor: 'var(--color-primary)',
              color: 'var(--color-primary)',
            } : undefined}
          >
            {isRestoring ? <Loader2 className="w-3 h-3 animate-spin" /> : <Undo2 className="w-3 h-3" />}
            {/* 恢复过程展示后端百分比，让大目录恢复时不再只有 loading。 */}
            {isRestoring ? `${Math.round(restoreProgress ?? 0)}%` : uiText("恢复")}
          </button>
        ) : (
          <button onClick={() => onMigrate(folder)} disabled={isMigrating} className="btn btn-primary btn-sm h-6 text-[11px]">
            {isMigrating ? <Loader2 className="w-3 h-3 animate-spin" /> : null}
            {isMigrating ? uiText("迁移中") : uiText("迁移")}
          </button>
        )}
      </div>
    </div>
  );
}

/**
 * 前端危险路径检测（与后端 check_dangerous_path 保持同步）
 * 在 invoke 前给用户即时反馈，避免等待后端才报错
 * 返回错误消息字符串，或 null 表示安全
 */
export default function LargeFolders({ visible }: { visible: boolean }) {
  const storeApi = useViapStore;
  const [folders, setFolders] = useState<LargeFolder[]>(() => storeApi.getState().largeFolders);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [appDataScanning, setAppDataScanning] = useState(false);
  const appDataScanIdsRef = useRef<Set<string>>(new Set());
  const appDataCompletedIdsRef = useRef<Set<string>>(new Set());
  const appDataScanTokenRef = useRef<string | null>(null);
  const [restoringFolderId, setRestoringFolderId] = useState<string | null>(null);
  const [restoreProgressMap, setRestoreProgressMap] = useState<Record<string, number>>({});

  // 迁移进度弹窗状态
  const [migrationModalOpen, setMigrationModalOpen] = useState(false);
  const [migrationStep, setMigrationStep] = useState<MigrationStep>('idle');
  const [migratingFolder, setMigratingFolder] = useState<LargeFolder | null>(null);
  const [migrationMessage, setMigrationMessage] = useState('');
  const [migrationProgress, setMigrationProgress] = useState(0);
  const [lockedProcesses, setLockedProcesses] = useState<string[]>([]);

  // 批量迁移状态
  const [selectedKeys, setSelectedKeys] = useState<Set<string>>(new Set());
  const [batchMigrating, setBatchMigrating] = useState(false);
  const [batchProgress, setBatchProgress] = useState({ current: 0, total: 0 });
  // 批量结果清单：只要出现失败或跳过就用它替代 toast 汇总
  const [batchReport, setBatchReport] = useState<{ items: BatchReportItem[]; cancelled: boolean }>({
    items: [],
    cancelled: false,
  });
  const [batchReportVisible, setBatchReportVisible] = useState(false);
  const batchCancelledRef = useRef(false);
  // 批量模式下进程锁弹窗的 Promise resolve 函数
  const batchProcessLockResolveRef = useRef<((value: boolean) => void) | null>(null);
  const [batchWaitingProcessLock, setBatchWaitingProcessLock] = useState(false);

  // 系统文件夹风险确认弹窗（仅 System 类型显示）
  const [riskConfirm, setRiskConfirm] = useState<{
    isOpen: boolean; folder: LargeFolder | null; targetDir: string | null;
  }>({ isOpen: false, folder: null, targetDir: null });

  const { toast, showToast, hideToast } = useToast();

  const { checkBlocked, checkWarning } = useDangerousPathCheck();

  // 页面导航（跳转至设置页）
  const setActiveTab = useContext(TabNavigationContext);

  // 自定义目标选择弹窗（区分 默认 / 自定义 / X 取消 三个操作）
  const [pickerDialog, setPickerDialog] = useState<{
    isOpen: boolean; defaultPath: string; itemName: string;
    resolve: (action: 'default' | 'custom' | null) => void;
  } | null>(null);

  const showTargetPicker = useCallback(
    (defaultPath: string, itemName: string): Promise<'default' | 'custom' | null> =>
      new Promise((resolve) => {
        // 包装 resolve：先清除 dialog 状态再 resolve，避免 isOpen 永为 true 导致死循环
        setPickerDialog({
          isOpen: true, defaultPath, itemName,
          // 只关闭、不清空：清空会让组件立刻卸载，Modal 来不及播关闭动画。
          // 参数保留到下次打开时被覆盖，代价只是一个很小的常驻对象。
          resolve: (action) => {
            setPickerDialog(prev => (prev ? { ...prev, isOpen: false } : prev));
            resolve(action);
          },
        });
      }),
    [],
  );

  // WARNING 确认弹窗状态（Promise 模式，照抄 pickerDialog）
  const [warningDialog, setWarningDialog] = useState<{
    isOpen: boolean;
    warningInfo: WarningInfo | null;
    resolve: (confirmed: boolean) => void;
  } | null>(null);

  const showWarningDialog = useCallback(
    (warningInfo: WarningInfo): Promise<boolean> =>
      new Promise((resolve) => {
        setWarningDialog({
          isOpen: true, warningInfo,
          // 同 pickerDialog：只置 isOpen=false，保留对象让 Modal 能播完关闭动画
          resolve: (confirmed) => {
            setWarningDialog(prev => (prev ? { ...prev, isOpen: false } : prev));
            resolve(confirmed);
          },
        });
      }),
    [],
  );

  // WARNING 用户确认标志，供 handleRiskConfirm 读取
  const [userConfirmedWarning, setUserConfirmedWarning] = useState(false);

  const totalReclaimable = useMemo(
    () => folders.filter(f => !f.is_junction && f.exists).reduce((s, f) => s + f.size, 0),
    [folders],
  );
  const migratedCount = useMemo(() => folders.filter(f => f.is_junction).length, [folders]);
  const appDataLoaded = storeApi((state) => state.largeFoldersAppDataLoaded);

  const fetchFolders = useCallback(async () => {
    try {
      setLoading(true);
      // 刷新会替换目录快照，旧扫描事件不能再影响新列表的完成状态。
      setAppDataScanning(false);
      appDataScanIdsRef.current = new Set();
      appDataCompletedIdsRef.current = new Set();
      appDataScanTokenRef.current = null;
      const result = await invoke<LargeFolder[]>('get_large_folders');
      setFolders(result);
      storeApi.setState({ largeFolders: result, largeFoldersLoaded: true });
      storeApi.getState().setLargeFoldersAppDataLoaded(false);
      // 在前端监听器就绪后启动大小扫描，避免竞态导致事件丢失
      await invoke('start_folder_size_scan', { folders: result, scanId: null });
    } catch (error) {
      console.error(uiText("获取大文件夹列表失败:"), error);
      showToast(uiText("获取文件夹列表失败"), 'error');
    } finally { setLoading(false); }
  }, [showToast]);

  async function handleLoadAppData() {
    // 只提交当前快照中的真实目录，避免把已消失目录交给后台递归扫描。
    const candidates = folders.filter(folder => folder.folder_type === 'AppData' && folder.exists);
    const scanIds = new Set(candidates.map(folder => folder.id));
    const scanToken = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
    appDataScanIdsRef.current = scanIds;
    appDataCompletedIdsRef.current = new Set();
    appDataScanTokenRef.current = scanToken;

    if (scanIds.size === 0) {
      storeApi.getState().setLargeFoldersAppDataLoaded(true);
      showToast(uiText("没有检测到可扫描的应用数据目录"), 'info');
      return;
    }

    setAppDataScanning(true);
    try {
      await invoke('start_app_data_size_scan', { folders: candidates, scanId: scanToken });
    } catch (error) {
      setAppDataScanning(false);
      showToast(uiText("加载应用数据失败：{0}", error), 'error');
    }
  }

  // size update events
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    (async () => {
      try {
        unlisten = await listen<LargeFolderSizeEvent>('large-folder-size', (event) => {
          const { folder_id, size, scan_id } = event.payload;
          // 应用数据扫描可能跨越一次刷新，旧批次的结果不能覆盖新目录快照。
          if (scan_id != null && scan_id !== appDataScanTokenRef.current) return;
          setFolders(prev => prev.map(f => f.id === folder_id ? { ...f, size } : f));
          if (scan_id === appDataScanTokenRef.current && appDataScanIdsRef.current.has(folder_id)) {
            appDataCompletedIdsRef.current.add(folder_id);
            if (appDataCompletedIdsRef.current.size >= appDataScanIdsRef.current.size) {
              setAppDataScanning(false);
              storeApi.getState().setLargeFoldersAppDataLoaded(true);
            }
          }
        });
      } catch { /* ignore */ }
    })();
    return () => { if (unlisten) unlisten(); };
  }, []);

  // 迁移进度事件（复用 engine 层的 migration-progress，与 AppMigration 共享取消标志）
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    (async () => {
      try {
        unlisten = await listen<MigrationProgressEvent>('migration-progress', (event) => {
          const data = event.payload;
          setMigrationProgress(data.percent);
          switch (data.step) {
            case 'checking': setMigrationStep('checking'); break;
            case 'counting': setMigrationStep('counting'); break;
            case 'copying': setMigrationStep('copying'); break;
            case 'verifying': setMigrationStep('verifying'); break;
            case 'linking': setMigrationStep('linking'); break;
          }
          setMigrationMessage(data.message);
        });
      } catch { /* ignore */ }
    })();
    return () => { if (unlisten) unlisten(); };
  }, []);

  useEffect(() => {
    if (!visible) return;
    if (storeApi.getState().largeFoldersLoaded) return;
    fetchFolders();
  }, [visible, fetchFolders]);

  async function handleRefresh() { setRefreshing(true); await fetchFolders(); setRefreshing(false); }

  async function openFolder(path: string) {
    try { await invoke('open_folder', { path }); }
    catch (error) { console.error(uiText("打开文件夹失败:"), error); showToast(uiText("打开文件夹失败"), 'error'); }
  }

  // 判断文件夹是否已迁移（Junction 状态）
  const isFolderMigrated = useCallback((f: LargeFolder) => f.is_junction, []);

  // 选择/取消选择文件夹：不可用文件夹（!exists）不允许选中
  function handleToggleSelect(folder: LargeFolder) {
    if (!folder.exists) return;
    setSelectedKeys((prev) => {
      const next = new Set(prev);
      if (next.has(folder.id)) next.delete(folder.id);
      else next.add(folder.id);
      return next;
    });
  }

  function handleSelectAll() {
    // 只选可迁移的：未迁移 且 路径存在
    const selectable = folders.filter((f) => !isFolderMigrated(f) && f.exists);
    setSelectedKeys((prev) => {
      if (prev.size === selectable.length && selectable.length > 0) return new Set();
      return new Set(selectable.map((f) => f.id));
    });
  }

  async function handleMigrate(folder: LargeFolder) {
    // 步骤 0: BLOCKED 前置检测（与后端黑名单同步）
    const blockedMsg = checkBlocked(folder.path);
    if (blockedMsg) {
      showToast(blockedMsg, 'error');
      return;
    }

    // 步骤 0.5: WARNING 检测 — 非批量模式弹确认弹窗
    let localConfirmedWarning = false;
    const warningInfo = checkWarning(folder.path);
    if (warningInfo) {
      const confirmed = await showWarningDialog(warningInfo);
      if (!confirmed) return;
      localConfirmedWarning = true;
    }
    setUserConfirmedWarning(localConfirmedWarning);

    // 步骤 1: 进程锁检查
    try {
      const lockResult = await invoke<ProcessLockResult>('check_process_locks', { sourcePath: folder.path });
      if (lockResult.is_locked) {
        const isSystem = folder.folder_type === 'System';
        if (isSystem) {
          // 系统文件夹被占用时仅警告，允许强制继续
          const proceed = await confirm(
            uiText("以下系统进程正在使用 \"{0}\"：\n{1}\n\n强制继续？", folder.display_name, lockResult.processes.join(', ')),
            { title: uiText("进程占用警告"), kind: 'warning', okLabel: uiText("强制继续"), cancelLabel: uiText("取消") }
          );
          if (!proceed) return;
        } else {
          showToast(uiText("请先关闭: {0}", lockResult.processes.join(', ')), 'error');
          return;
        }
      }
    } catch { /* 进程检测非关键，失败不阻塞 */ }

    // 步骤 2: 解析迁移目标
    const defaultTarget = loadDataDefaultTarget();
    const targetDir = await resolveDataMigrationTarget(defaultTarget, folder.display_name, setActiveTab, showTargetPicker);
    if (!targetDir) return;

    // 步骤 3: 系统文件夹先弹出风险确认弹窗
    if (folder.folder_type === 'System') {
      setRiskConfirm({ isOpen: true, folder, targetDir });
    } else {
      await startFolderMigration(folder, targetDir, localConfirmedWarning);
    }
  }

  /** 风险确认弹窗确认回调：关闭弹窗后启动迁移 */
  async function handleRiskConfirm() {
    const { folder, targetDir } = riskConfirm;
    if (!folder || !targetDir) return;
    setRiskConfirm({ isOpen: false, folder: null, targetDir: null });
    await startFolderMigration(folder, targetDir, userConfirmedWarning);
  }

  /** 启动文件夹迁移，打开进度弹窗并监听进度事件 */
  async function startFolderMigration(folder: LargeFolder, targetDir: string, userConfirmedWarning: boolean) {
    setMigratingFolder(folder);
    setMigrationModalOpen(true);
    setMigrationStep('checking');
    setMigrationMessage('');
    setMigrationProgress(0);
    setLockedProcesses([]);

    try {
      let result = await invoke<MigrationResult>('migrate_large_folder', {
        sourcePath: folder.path,
        targetDir,
        userConfirmedWarning,
      });

      const targetConflict = parseTargetExistsConflict(result.message);
      // 单个数据目录迁移也要处理后端控制协议，否则会把 TARGET_EXISTS_RETRY 直接展示给用户。
      if (!result.success && targetConflict) {
        const summary = await inspectTargetDirectory(targetConflict.existingPath);
        const decision = buildTargetOverwritePrompt(targetConflict.existingPath, summary);
        if (!decision.allowed) {
          setMigrationStep('error');
          setMigrationMessage(decision.blockedReason || decision.message);
          return;
        }
        const overwrite = await confirm(decision.message, {
          title: uiText("目标目录已存在"),
          kind: 'warning',
          okLabel: uiText("覆盖并迁移"),
          cancelLabel: uiText("取消"),
        });
        if (!overwrite) {
          setMigrationStep('error');
          setMigrationMessage(uiText("用户取消了迁移（目标路径已存在）"));
          return;
        }

        // 用户明确确认后才允许后端清理目标残留，保护已有数据不被静默覆盖。
        result = await invoke<MigrationResult>('migrate_large_folder', {
          sourcePath: folder.path,
          targetDir,
          forceOverwrite: true,
          userConfirmedWarning,
        });
      }

      if (result.success) {
        setMigrationStep('success');
        setMigrationProgress(100);
        setMigrationMessage(result.message);
        showToast(uiText("迁移成功！"), 'success');
        await fetchFolders();
      } else {
        setMigrationStep('error');
        setMigrationMessage(formatMigrationFailureMessage(result.message));
      }
    } catch (error) {
      const errStr = String(error);
      setMigrationStep('error');
      setMigrationMessage(
        errStr.includes(uiText("用户取消了迁移"))
          ? uiText("迁移已被取消")
          : uiText("迁移过程中发生错误: {0}", error)
      );
    }
  }

  /** 取消当前迁移 */
  async function handleCancelMigration() {
    // 进程锁检测阶段（迁移尚未启动）：直接关闭弹窗
    if (migrationStep === 'checking' && lockedProcesses.length > 0) {
      handleCloseMigrationModal();
      return;
    }
    try {
      await invoke('cancel_migration');
      showToast(uiText("正在取消迁移..."), 'info');
    } catch (error) {
      console.error(uiText("取消迁移失败:"), error);
    }
  }

  /** 关闭迁移弹窗 */
  function handleCloseMigrationModal() {
    // 进程占用等待期间点 X / Esc / 遮罩都会走到这里，而 handleBatchMigrate 此刻正停在
    // 一个「等用户决定继续还是跳过」的 Promise 上。不先把它解开，批量就会永远挂住：
    // batchMigrating 再也回不去，工具栏一直显示「停止」而那个取消标志无人检查。
    // 这里按「停止」处理，与用户主动关闭弹窗的意图一致。
    if (batchProcessLockResolveRef.current) {
      batchProcessLockResolveRef.current(false);
      batchProcessLockResolveRef.current = null;
    }
    setMigrationModalOpen(false);
    setMigratingFolder(null);
    setMigrationStep('idle');
    setMigrationMessage('');
    setMigrationProgress(0);
    setLockedProcesses([]);
  }

  /** 迁移进行中点击 X → 二次确认后取消 */
  async function handleRequestCloseDuringMigration() {
    // 进程锁检测阶段（迁移尚未启动）：直接关闭弹窗，无需确认
    if (migrationStep === 'checking' && lockedProcesses.length > 0) {
      handleCloseMigrationModal();
      return;
    }

    const confirmed = await confirm(
      uiText("确定要取消当前迁移吗？\n\n已复制的文件将被清理，操作不可撤销。"),
      { title: uiText("取消迁移"), kind: 'warning', okLabel: uiText("取消迁移"), cancelLabel: uiText("继续迁移") }
    );
    if (!confirmed) return;
    try { await invoke('cancel_migration'); } catch { /* ignore */ }
    handleCloseMigrationModal();
  }

  /** 批量迁移：依次迁移每个选中的文件夹，复用单个迁移的进度弹窗 */
  async function handleBatchMigrate() {
    if (selectedKeys.size === 0) return;

    // 只处理真正可迁移的：已迁移、未检测到、已不在列表里的都排除，
    // 免得把注定失败的项目排进批次，白跑一趟还制造失败记录
    const selectedFolders = folders.filter(
      (folder) => selectedKeys.has(folder.id) && folder.exists && !isFolderMigrated(folder),
    );
    if (selectedFolders.length === 0) return;

    const defaultTarget = loadDataDefaultTarget();
    const targetDir = await resolveDataMigrationTarget(defaultTarget, uiText("批量迁移"), setActiveTab, showTargetPicker);
    if (!targetDir) return;

    // 确认框要回答三个问题：搬多少、目标盘够不够、哪些会因为高风险被跳过
    const totalBytes = selectedFolders.reduce((sum, folder) => sum + Math.max(folder.size, 0), 0);
    const riskyCount = selectedFolders.filter((folder) => checkWarning(folder.path) !== null).length;
    const hasSystemFolder = selectedFolders.some((folder) => folder.folder_type === 'System');
    const freeBytes = await getAvailableSpaceForPath(targetDir);

    const confirmed = await confirm(
      buildBatchConfirmMessage({
        noun: uiText("个文件夹"),
        count: selectedFolders.length,
        targetDir,
        totalBytes,
        freeBytes,
        riskyCount,
        extraWarning: hasSystemFolder
          ? uiText("⚠ 选择中包含系统文件夹（桌面 / 文档 / 下载等），迁移前请确认相关程序已关闭。")
          : undefined,
      }),
      {
        title: uiText("确认批量迁移"),
        kind: hasSystemFolder ? 'warning' : 'info',
        okLabel: uiText("开始迁移"),
        cancelLabel: uiText("取消"),
      },
    );
    if (!confirmed) return;

    // 初始化批量状态
    setBatchMigrating(true);
    batchCancelledRef.current = false;
    setBatchProgress({ current: 0, total: selectedFolders.length });
    setSelectedKeys(new Set());

    // 打开进度弹窗（复用 MigrationModal）
    setMigrationModalOpen(true);
    setMigrationStep('counting');
    setMigrationMessage(uiText("准备开始批量迁移..."));
    setMigrationProgress(0);
    setLockedProcesses([]);

    // 逐项结果：批量里不能用 toast 报错（toast 只有单槽位，连续失败会互相覆盖），
    // 统一收集后结束时弹一个结果清单
    const results: BatchReportItem[] = [];

    for (let i = 0; i < selectedFolders.length; i++) {
      if (batchCancelledRef.current) break;

      const folder = selectedFolders[i];
      setBatchProgress({ current: i + 1, total: selectedFolders.length });

      // 更新弹窗显示当前正在迁移的文件夹
      setMigratingFolder(folder);
      setMigrationStep('checking');
      setMigrationProgress(0);
      setMigrationMessage(uiText("正在处理 ({0}/{1})...", i + 1, selectedFolders.length));

      try {
        // BLOCKED 前端拦截
        const blockedMsg = checkBlocked(folder.path);
        if (blockedMsg) {
          results.push({ name: folder.display_name, status: 'failed', reason: blockedMsg });
          continue;
        }

        // WARNING 检测 — 批量模式不弹窗，直接跳过
        const warningInfo = checkWarning(folder.path);
        if (warningInfo) {
          results.push({
            name: folder.display_name,
            status: 'skipped',
            reason: uiText("位于「{0}」({1})，需单独迁移并确认风险", warningInfo.category, warningInfo.label),
          });
          continue;
        }

        // 直接调用 migrate_large_folder，后端步骤 0.5 会做准确的占用检测
        const result = await invoke<MigrationResult>('migrate_large_folder', {
          sourcePath: folder.path,
          targetDir,
          userConfirmedWarning: false,
        });

        // 后端步骤 0.5 检测到进程占用 → 暂停批量等待用户介入
        if (!result.success && result.message.includes(uiText("检测到以下程序正在运行"))) {
          const lines = result.message.split('\n');
          const processLine = lines.find(l => !l.includes(uiText("检测到以下程序")) && l.trim().length > 0);
          const processes = processLine
            ? processLine.split(uiText("、")).map(p => p.trim()).filter(Boolean)
            : [uiText("（未知进程）")];

          setLockedProcesses(processes);
          setMigrationStep('checking');
          setMigrationMessage(uiText("{0} 有进程占用，请处理后选择继续或跳过", folder.display_name));

          setBatchWaitingProcessLock(true);
          const shouldContinue = await new Promise<boolean>((resolve) => {
            batchProcessLockResolveRef.current = resolve;
          });
          batchProcessLockResolveRef.current = null;
          setBatchWaitingProcessLock(false);

          setLockedProcesses([]);
          setMigrationStep('checking');

          if (!shouldContinue || batchCancelledRef.current) {
            batchCancelledRef.current = true;
            break;
          }
          results.push({
            name: folder.display_name,
            status: 'skipped',
            reason: uiText("有程序占用该目录，已跳过"),
          });
          continue;
        }

        // 处理 TARGET_EXISTS 特殊返回值（不能直接 Toast 路径字符串给用户）
        const targetConflict = parseTargetExistsConflict(result.message);
        if (!result.success && targetConflict) {
          if (batchCancelledRef.current) {
            results.push({ name: folder.display_name, status: 'failed', reason: uiText("批量已停止") });
            continue;
          }
          const summary = await inspectTargetDirectory(targetConflict.existingPath);
          const decision = buildTargetOverwritePrompt(targetConflict.existingPath, summary, folder.display_name);
          if (!decision.allowed) {
            results.push({ name: folder.display_name, status: 'skipped', reason: decision.blockedReason || decision.message });
            continue;
          }
          const overwrite = await confirm(decision.message, {
            title: uiText("目标目录已存在"),
            kind: 'warning',
            okLabel: uiText("覆盖并迁移"),
            cancelLabel: uiText("跳过"),
          });
          if (overwrite) {
            // 以 force_overwrite 重试
            const retryResult = await invoke<MigrationResult>('migrate_large_folder', {
              sourcePath: folder.path,
              targetDir,
              forceOverwrite: true,
              userConfirmedWarning: false,
            });
            if (retryResult.success) {
              results.push({ name: folder.display_name, status: 'success' });
            } else {
              results.push({
                name: folder.display_name,
                status: 'failed',
                reason: formatMigrationFailureMessage(retryResult.message),
              });
            }
          } else {
            results.push({
              name: folder.display_name,
              status: 'skipped',
              reason: uiText("目标目录已存在，未覆盖"),
            });
          }
          continue;
        }

        if (result.success) {
          results.push({ name: folder.display_name, status: 'success' });
        } else {
          // 后端错误消息（文件占用、空间不足等），原样带进结果清单
          results.push({
            name: folder.display_name,
            status: 'failed',
            reason: formatMigrationFailureMessage(result.message),
          });
        }
      } catch (error) {
        const errStr = String(error);
        results.push({
          name: folder.display_name,
          status: 'failed',
          // 用户主动取消不算异常，如实标注即可
          reason: errStr.includes(uiText("用户取消了迁移")) ? uiText("迁移被取消") : errStr,
        });
      }
    }

    setBatchMigrating(false);
    setBatchProgress({ current: 0, total: 0 });
    handleCloseMigrationModal();

    const successCount = results.filter((item) => item.status === 'success').length;
    if (results.length === 0) {
      showToast(uiText("批量迁移已停止，没有开始任何项目"), 'info');
    } else if (successCount === results.length) {
      // 全部成功时没必要再弹清单，一个 toast 就够
      showToast(uiText("批量迁移完成：{0} 个全部成功", successCount), 'success');
    } else {
      setBatchReport({ items: results, cancelled: batchCancelledRef.current });
      setBatchReportVisible(true);
    }

    await fetchFolders();
  }

  /** 停止批量迁移 */
  function handleStopBatchMigrate() {
    batchCancelledRef.current = true;
    invoke('cancel_migration').catch(() => {});
  }

  // 批量迁移进程锁：跳过当前文件夹，继续批量
  function handleBatchProcessLockSkip() {
    batchProcessLockResolveRef.current?.(true);
  }
  // 批量迁移进程锁：停止批量迁移
  function handleBatchProcessLockStop() {
    batchProcessLockResolveRef.current?.(false);
  }

  async function handleRestore(folder: LargeFolder) {
    if (folder.app_process_names.length > 0) {
      try {
        const lockResult = await invoke<ProcessLockResult>('check_process_locks', { sourcePath: folder.path });
        if (lockResult.is_locked) {
          showToast(uiText("请先关闭: {0}", lockResult.processes.join(', ')), 'error');
          return;
        }
      } catch { /* non-critical */ }
    }
    setRestoringFolderId(folder.id);
    setRestoreProgressMap(prev => ({ ...prev, [folder.id]: 0 }));
    let unlisten: UnlistenFn | null = null;
    try {
      try {
        unlisten = await listen<MigrationProgressEvent>('migration-progress', (event) => {
          const data = event.payload;
          // 恢复事件以原路径作为 task_id，只更新当前文件夹按钮。
          if (data.task_id.toLowerCase() === folder.path.toLowerCase()) {
            setRestoreProgressMap(prev => ({ ...prev, [folder.id]: data.percent }));
          }
        });
      } catch { /* 监听失败不阻断恢复，按钮会保持 0% */ }
      const result = await invoke<MigrationResult>('restore_large_folder', { junctionPath: folder.path });
      if (result.success) {
        showToast(result.message, 'success');
        await fetchFolders();
      } else {
        showToast(result.message, 'error');
      }
    } catch (error) {
      showToast(uiText("恢复失败: {0}", error), 'error');
    } finally {
      if (unlisten) unlisten();
      setRestoreProgressMap(prev => {
        const next = { ...prev };
        delete next[folder.id];
        return next;
      });
      setRestoringFolderId(null);
    }
  }

  async function handleAddCustomFolder() {
    const selectedPath = await open({ directory: true, title: uiText("选择要监控的文件夹") });
    if (!selectedPath) return;
    // 危险路径检测：拦截系统目录、浏览器安装目录、GPU 驱动目录
    const dangerMsg = checkBlocked(selectedPath as string);
    if (dangerMsg) {
      showToast(dangerMsg, 'error');
      return;
    }
    // 内置优先：命中的目录已经在列表里（内置条目带图标与进程名，信息更全），
    // 这里直接提示并中止，避免同一目录在「应用数据」和「自定义文件夹」各出现一次。
    const target = normalizePathForCompare(selectedPath as string);
    const covered = folders.find((f) => normalizePathForCompare(f.path) === target);
    if (covered) {
      if (covered.folder_type === 'Custom') {
        showToast(uiText("「{0}」已经在列表里了", covered.display_name));
        return;
      }
      // 存在同名不同路径的目录（如 AppData\Local\npm-cache 与 AppData\Roaming\npm-cache），
      // 只说「已被内置覆盖」会让用户以为要加的那个加不了；
      // 必须把内置条目叫什么、在哪个分组说清楚，用户才能确认被挡住的其实是另一个路径。
      const groupName = covered.folder_type === 'System'
        ? uiText("系统文件夹")
        : appDataGroupTitle(covered.id) ?? uiText("应用数据");
      showToast(
        uiText("该目录已经在列表里了：内置条目「{0}」（{1}分组），在那里迁移即可，无需重复添加", covered.display_name, groupName),
        'info',
        6000,
      );
      return;
    }
    try {
      await invoke('add_custom_folder', { path: selectedPath as string });
      showToast(uiText("文件夹已添加"), 'success');
      await fetchFolders();
    } catch (error) { showToast(uiText("添加失败: {0}", error), 'error'); }
  }

  async function handleRemoveCustomFolder(folder: LargeFolder) {
    try {
      await invoke('remove_custom_folder', { id: folder.id });
      showToast(uiText("已移除 \"{0}\"", folder.display_name), 'success');
      await fetchFolders();
    } catch (error) { showToast(uiText("移除失败: {0}", error), 'error'); }
  }

  const systemFolders = folders.filter(f => f.folder_type === 'System');
  const appDataFolders = folders.filter(f => f.folder_type === 'AppData');
  const customFolders = folders.filter(f => f.folder_type === 'Custom');
  // 与 handleSelectAll 的筛选口径保持一致：只有未迁移且路径存在的才可全选
  const selectableFolderCount = folders.filter((f) => !isFolderMigrated(f) && f.exists).length;

  return (
    <div className="h-full overflow-hidden flex flex-col"
      style={{ padding: '12px var(--spacing-8)', width: '100%' }}>
      {/* 不再用 gap-3 分隔工具栏与内容卡片：工具栏自带 12px 下内边距，
          再叠一层 12px 的 gap 会让工具栏下方变成 24px，与上方 12px 不对称。 */}
      <div className="h-full flex flex-col w-full">
        {/* top stats + actions */}
        <div className="flex items-center justify-between flex-wrap gap-2 flex-shrink-0"
          style={{ paddingBottom: '12px', borderBottom: '1px solid var(--border-color-row)' }}>
          <div className="flex items-center gap-4 text-[12px]">
            <span style={{ color: 'var(--text-secondary)' }}>
              {uiText("可释放")} <strong style={{ color: 'var(--text-primary)' }}>{loading ? '...' : formatSize(totalReclaimable)}</strong>
            </span>
            {migratedCount > 0 && (
              <span style={{ color: 'var(--text-secondary)' }}>
                {uiText("已迁移")} <strong style={{ color: 'var(--color-success)' }}>{migratedCount}</strong> {uiText("个")}
              </span>
            )}
            {/* 批量操作 */}
            <button
              onClick={handleSelectAll}
              className="text-[11px] cursor-pointer"
              style={{ color: 'var(--color-primary)', background: 'none', border: 'none' }}
            >
              {selectableFolderCount > 0 && selectedKeys.size === selectableFolderCount
                ? uiText("取消全选")
                : uiText("全选未迁移")}
            </button>
            {batchMigrating ? (
              <button
                onClick={handleStopBatchMigrate}
                className="btn btn-sm h-7 text-[11px]"
                style={{ background: 'var(--color-danger)', color: 'var(--text-inverse)', borderColor: 'var(--color-danger)' }}
              >
                {uiText("停止 (")}{batchProgress.current}/{batchProgress.total})
              </button>
            ) : selectedKeys.size > 0 ? (
              <button
                onClick={handleBatchMigrate}
                className="btn btn-primary btn-sm h-7 text-[11px]"
              >
                <ArrowRightLeft className="w-3.5 h-3.5" />
                {uiText("批量迁移 (")}{selectedKeys.size})
              </button>
            ) : null}
          </div>
          <div className="flex items-center gap-2">
            <button onClick={handleAddCustomFolder} className="btn h-7 text-[12px]">
              <Plus className="w-3.5 h-3.5" />
              {uiText("添加文件夹")}
            </button>
            <button onClick={handleRefresh} disabled={refreshing} className="btn h-7 text-[12px]">
              <RefreshCw className={`w-3.5 h-3.5 ${refreshing ? 'animate-spin' : ''}`} />
              {uiText("刷新")}
            </button>
          </div>
        </div>

        {/* content — 卡片只作外框，滚动在内层，与另外两个模块结构一致 */}
        <div className="flex-1 min-h-0 flex flex-col glass-surface">
          <div className="flex-1 min-h-0 overflow-y-auto">
            {loading ? (
              <div className="flex flex-col">
                {[1,2,3,4,5].map(i => (
                  <div key={i} className="flex items-center gap-3 animate-pulse" style={{ height: 'var(--row-height)', padding: '0 8px', borderBottom: '1px solid var(--border-color-row)' }}>
                    <div className="w-7 h-7 rounded" style={{ background: 'var(--bg-row-hover)' }} />
                    <div className="flex-1 h-3 rounded" style={{ background: 'var(--bg-row-hover)' }} />
                    <div className="w-20 h-3 rounded" style={{ background: 'var(--bg-row-hover)' }} />
                    <div className="w-16 h-7 rounded" style={{ background: 'var(--bg-row-hover)' }} />
                  </div>
                ))}
              </div>
            ) : folders.length === 0 ? (
              <EmptyState icon={<FolderOpen />} title={uiText("未检测到可迁移的文件夹")} description={uiText("系统扫描未发现可管理的数据目录")} />
            ) : (
              <div className="flex flex-col gap-4">
                {systemFolders.length > 0 && (
                  <section>
                    <div className="flex items-center gap-2 mb-1.5 px-2">
                      <span className="text-[12px] font-semibold" style={{ color: 'var(--text-primary)' }}>{uiText("系统文件夹")}</span>
                      <span className="badge" style={{ color: 'var(--color-warning)', background: 'var(--color-warning-light)' }}>
                        <AlertTriangle className="w-3 h-3" />{uiText("谨慎操作")}
                      </span>
                    </div>
                    {systemFolders.map(f => (
                      <FolderRow key={f.id} folder={f} onMigrate={handleMigrate} onRestore={handleRestore}
                        onOpenFolder={openFolder} isMigrating={migratingFolder?.id === f.id} isRestoring={restoringFolderId === f.id}
                        restoreProgress={restoreProgressMap[f.id]}
                        showCheckbox isSelected={selectedKeys.has(f.id)} onToggleSelect={handleToggleSelect} />
                    ))}
                  </section>
                )}

                {appDataFolders.length > 0 && (
                  <section>
                    <div className="flex items-center justify-between px-2 mb-1.5">
                      {/* 列表只展示检测到的目录，没装的或不在这几个已知位置的应用不会出现，
                          这里把规则说明白，避免用户以为「装了却不见了」 */}
                      <span
                        className="text-[12px] font-semibold"
                        title={uiText("只列出本机确实存在的目录：没安装的应用、或数据不在已知位置的应用不会显示；想迁移其它位置可以添加到「自定义文件夹」")}
                        style={{ color: 'var(--text-primary)' }}
                      >
                        {uiText("应用数据")}
                      </span>
                      <div className="flex items-center gap-2">
                        {!appDataLoaded && !appDataScanning && (
                          <span className="text-[10px]" style={{ color: 'var(--text-tertiary)' }}>
                            {uiText("只列出本机存在的目录 · 默认不扫描体积")}
                          </span>
                        )}
                        {appDataScanning && (
                          <span className="text-[10px]" style={{ color: 'var(--color-primary)' }}>
                            {uiText("正在后台加载应用数据...")}
                          </span>
                        )}
                        <button
                          onClick={handleLoadAppData}
                          disabled={appDataScanning}
                          className="btn h-6 text-[11px]"
                          title={uiText("扫描应用数据目录大小，机械硬盘可能需要较长时间")}
                        >
                          {appDataScanning && <Loader2 className="w-3 h-3 animate-spin" />}
                          {appDataLoaded ? uiText("重新加载") : uiText("加载应用数据")}
                        </button>
                      </div>
                    </div>
                    <AppDataAccordion
                      folders={appDataFolders}
                      renderFolder={(f) => (
                        <FolderRow key={f.id} folder={f} onMigrate={handleMigrate} onRestore={handleRestore}
                          onOpenFolder={openFolder} isMigrating={migratingFolder?.id === f.id} isRestoring={restoringFolderId === f.id}
                          restoreProgress={restoreProgressMap[f.id]}
                          showCheckbox isSelected={selectedKeys.has(f.id)} onToggleSelect={handleToggleSelect} />
                      )}
                    />
                  </section>
                )}

                {customFolders.length > 0 && (
                  <section>
                    <div className="px-2 mb-1.5">
                      <span className="text-[12px] font-semibold" style={{ color: 'var(--text-primary)' }}>{uiText("自定义文件夹")}</span>
                    </div>
                    {customFolders.map(f => (
                      <FolderRow key={f.id} folder={f} onMigrate={handleMigrate} onRestore={handleRestore}
                        onOpenFolder={openFolder} onRemove={handleRemoveCustomFolder}
                        isMigrating={migratingFolder?.id === f.id} isRestoring={restoringFolderId === f.id}
                        restoreProgress={restoreProgressMap[f.id]}
                        showCheckbox isSelected={selectedKeys.has(f.id)} onToggleSelect={handleToggleSelect} />
                    ))}
                  </section>
                )}
              </div>
            )}
          </div>
        </div>
      </div>

      <RiskConfirmModal isOpen={riskConfirm.isOpen} folder={riskConfirm.folder}
        onConfirm={handleRiskConfirm}
        onCancel={() => setRiskConfirm({ isOpen: false, folder: null, targetDir: null })} />

      {/* WARNING 危险路径确认弹窗 */}
      {warningDialog && (
        <WarningConfirmDialog
          isOpen={warningDialog.isOpen}
          warningInfo={warningDialog.warningInfo}
          onConfirm={() => warningDialog.resolve(true)}
          onCancel={() => warningDialog.resolve(false)}
        />
      )}

      {/* 迁移目标选择弹窗（区分 默认 / 自定义 / 取消） */}
      {pickerDialog && (
        <TargetPickerDialog
          isOpen={pickerDialog.isOpen}
          title={uiText("迁移目录")}
          defaultPath={pickerDialog.defaultPath}
          itemName={pickerDialog.itemName}
          onUseDefault={() => pickerDialog.resolve('default')}
          onUseCustom={() => pickerDialog.resolve('custom')}
          onClose={() => pickerDialog.resolve(null)}
        />
      )}

      {/* 迁移进度弹窗 */}
      <MigrationModal
        isOpen={migrationModalOpen}
        step={migrationStep}
        appName={
          batchMigrating && batchProgress.total > 0
            ? uiText("批量迁移 ({0}/{1}) — {2}", batchProgress.current, batchProgress.total, migratingFolder?.display_name || '')
            : migratingFolder?.display_name || ''
        }
        message={migrationMessage}
        lockedProcesses={lockedProcesses}
        progress={migrationProgress}
        title={uiText("数据迁移")}
        onCancel={
          batchMigrating
            ? (batchWaitingProcessLock
                ? handleBatchProcessLockStop
                : handleStopBatchMigrate)
            : handleCancelMigration
        }
        onForceContinue={
          batchWaitingProcessLock
            ? handleBatchProcessLockSkip
            : undefined
        }
        onClose={handleCloseMigrationModal}
        onRequestClose={batchMigrating
          ? async () => { handleStopBatchMigrate(); }
          : handleRequestCloseDuringMigration
        }
      />

      {/* 批量结果清单：有失败或跳过时展示，替代含糊的 toast 汇总 */}
      <BatchMigrationReport
        isOpen={batchReportVisible}
        onClose={() => setBatchReportVisible(false)}
        title={uiText("数据迁移")}
        items={batchReport.items}
        cancelled={batchReport.cancelled}
      />

      {/* Toast 根据通知类型自动选择停留时间，错误提示默认更久。 */}
      <Toast message={toast.message} type={toast.type} visible={toast.visible} duration={toast.duration} onClose={hideToast} />
    </div>
  );
}
