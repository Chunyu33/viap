import { uiText, uiLocale } from '../i18n';
// 迁移记录页面 — 桌面工具风格
// 表格化行布局，紧凑信息密度

import { useEffect, useState, useMemo } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { confirm } from '@tauri-apps/plugin-dialog';
import {
  History, RotateCcw, RefreshCw, Loader2,
  FolderArchive, AppWindow, ArrowRight, CheckCircle2, AlertTriangle,
  Search, X, ChevronDown, ChevronUp, ArrowUpDown, ArrowUp, ArrowDown, Trash2, Link2, HardDrive, FolderOpen,
} from 'lucide-react';
import { MigrationProgressEvent, MigrationRecord, MigrationRecordSizeEvent, MigrationResult } from '../types';
import Toast, { useToast } from '../components/Toast';
import FilterSelect from '../components/FilterSelect';
import EmptyState from '../components/EmptyState';
import LinkRecoveryModal from '../components/LinkRecoveryModal';
import ContextMenu from '../components/ContextMenu';
import Checkbox from '../components/Checkbox';
import Modal from '../components/Modal';
import { useViapStore } from '../store';

// no_data: 原路径已消失且目标为空/不存在，通常表示应用已被外部卸载。
// broken_fixable: 链接失效但可修复——原路径存在真实目录（应用更新重建）或目标仍有数据，可重新迁移/恢复
// broken_lost: target 已不存在且原路径已消失，数据已丢失，只能清理
type LinkStatus = 'checking' | 'healthy' | 'broken_fixable' | 'broken_lost' | 'no_data' | 'unknown';

function formatSize(bytes: number): string {
  if (bytes === 0) return '--';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function formatDate(timestamp: number): string {
  const d = new Date(timestamp);
  return `${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')} ${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

function formatFullDate(timestamp: number): string {
  return new Date(timestamp).toLocaleString(uiLocale(), {
    year: 'numeric', month: '2-digit', day: '2-digit',
    hour: '2-digit', minute: '2-digit', second: '2-digit',
  });
}

function shortenPath(path: string): string {
  if (path.length <= 36) return path;
  const parts = path.split('\\');
  if (parts.length <= 2) return path;
  return `${parts[0]}\\...\\${parts.slice(-2).join('\\')}`;
}

/** 列头排序按钮 — 三态切换 asc → desc → 清除 */
type SortKey = 'name' | 'path' | 'size';
type SortBy = 'date_desc' | 'date_asc' | 'size_desc' | 'size_asc' | 'name_asc' | 'name_desc' | 'path_asc' | 'path_desc';

function SortHeader({ label, sortKey, sortBy, onSort, style }: {
  label: string;
  sortKey: SortKey;
  sortBy: SortBy;
  onSort: (key: SortKey) => void;
  style?: React.CSSProperties;
}) {
  const isActive = sortBy.startsWith(sortKey);
  const isAsc = sortBy.endsWith('_asc');

  return (
    <button
      onClick={() => onSort(sortKey)}
      className="flex items-center gap-0.5 cursor-pointer border-none bg-transparent uppercase tracking-wider"
      style={{ ...style, color: isActive ? 'var(--color-primary)' : 'var(--text-tertiary)', fontSize: '10px' }}
    >
      {label}
      {isActive
        ? (isAsc ? <ArrowUp className="w-2.5 h-2.5" /> : <ArrowDown className="w-2.5 h-2.5" />)
        : <ArrowUpDown className="w-2.5 h-2.5 opacity-30" />
      }
    </button>
  );
}

// health cache
const HEALTH_CACHE_KEY = 'viap_health_cache';
const HEALTH_CACHE_TTL = 5 * 60 * 1000;

interface CachedHealth { status: LinkStatus; timestamp: number; }

function loadHealthCache(): Record<string, CachedHealth> {
  try { const raw = localStorage.getItem(HEALTH_CACHE_KEY); return raw ? JSON.parse(raw) : {}; }
  catch { return {}; }
}
function saveHealthCache(cache: Record<string, CachedHealth>) {
  try { localStorage.setItem(HEALTH_CACHE_KEY, JSON.stringify(cache)); } catch { /* quota */ }
}
function getCachedStatus(id: string): LinkStatus | null {
  const entry = loadHealthCache()[id];
  return entry && Date.now() - entry.timestamp < HEALTH_CACHE_TTL ? entry.status : null;
}
function setCachedStatus(id: string, status: LinkStatus) {
  const cache = loadHealthCache();
  cache[id] = { status, timestamp: Date.now() };
  saveHealthCache(cache);
}

function HistoryRow({
  record, onRestore, isRestoring, restoreProgress, linkStatus, onCleanup, onOpenPath, onContextMenu, onMore,
}: {
  record: MigrationRecord;
  onRestore: (id: string, recordType: string) => void;
  isRestoring: boolean;
  restoreProgress?: number;
  linkStatus: LinkStatus;
  onCleanup?: (id: string) => void;
  /** 打开路径所在文件夹 */
  onOpenPath: (path: string) => void;
  /** 右键菜单：交由页面统一用固定定位渲染 */
  onContextMenu?: (record: MigrationRecord, position: { x: number; y: number }) => void;
  /** 行内「更多」按钮：弹出重新迁移/删除记录菜单，由页面统一渲染 */
  onMore?: (record: MigrationRecord, position: { x: number; y: number }) => void;
}) {
  const isLargeFolder = record.record_type === 'LargeFolder';
  const [expanded, setExpanded] = useState(false);

  const rowStyle: React.CSSProperties = {
    // 行分隔线单独用 --border-color-row：液态玻璃外观下这条线会被移除
    borderBottom: '1px solid var(--border-color-row)',
    background: linkStatus === 'broken_lost' || linkStatus === 'no_data' ? 'var(--color-danger-light)'
      : linkStatus === 'broken_fixable' ? 'var(--color-warning-light)'
      : 'transparent',
  } as React.CSSProperties;

  return (
    <div style={rowStyle}>
      <div
        className="flex items-center gap-3 cursor-pointer"
        style={{ height: 'var(--row-height)', padding: '0 8px' }}
        onClick={() => setExpanded(!expanded)}
        onContextMenu={(event) => {
          if (!onContextMenu) return;
          event.preventDefault();
          onContextMenu(record, { x: event.clientX, y: event.clientY });
        }}
        onMouseEnter={(e) => {
          if (linkStatus !== 'broken_fixable' && linkStatus !== 'broken_lost' && linkStatus !== 'no_data') (e.currentTarget as HTMLElement).style.background = 'var(--bg-row-hover)';
        }}
        onMouseLeave={(e) => {
          if (linkStatus !== 'broken_fixable' && linkStatus !== 'broken_lost' && linkStatus !== 'no_data') (e.currentTarget as HTMLElement).style.background = 'var(--rowStyle-background, transparent)';
        }}
      >
        {/* icon */}
        <div
          className="w-7 h-7 rounded flex-shrink-0 flex items-center justify-center"
          style={{ color: isLargeFolder ? 'var(--color-warning)' : 'var(--color-primary)' }}
        >
          {isLargeFolder ? <FolderArchive className="w-4 h-4" /> : <AppWindow className="w-4 h-4" />}
        </div>

        {/* name + type + date */}
        <div className="flex-shrink-0" style={{ width: '180px' }}>
          <div className="flex items-center gap-1.5">
            <span className="text-[13px] font-medium truncate" style={{ color: 'var(--text-primary)', maxWidth: '120px' }} title={record.app_name}>
              {record.app_name}
            </span>
            <span className={`badge flex-shrink-0 ${isLargeFolder ? 'text-[var(--color-warning)]' : ''}`}
              style={isLargeFolder ? { background: 'var(--color-warning-light)', color: 'var(--color-warning)' } : undefined}>
              {isLargeFolder ? uiText("文件夹") : uiText("应用")}
            </span>
          </div>
          <p className="text-[11px]" style={{ color: 'var(--text-tertiary)' }}>{formatDate(record.migrated_at)}</p>
        </div>

        {/* path — 两段路径都可点击打开所在文件夹 */}
        <div className="flex-1 min-w-0 flex items-center gap-2 text-[11px]" style={{ color: 'var(--text-tertiary)' }}>
          <button
            type="button"
            onClick={e => { e.stopPropagation(); onOpenPath(record.original_path); }}
            className="truncate cursor-pointer hover:underline"
            style={{ maxWidth: '40%', background: 'none', border: 'none', padding: 0, textAlign: 'left', color: 'inherit' }}
            title={uiText("打开所在文件夹：{0}", record.original_path)}
          >
            {shortenPath(record.original_path)}
          </button>
          <ArrowRight className="w-3 h-3 flex-shrink-0" style={{ color: 'var(--text-tertiary)' }} />
          <button
            type="button"
            onClick={e => { e.stopPropagation(); onOpenPath(record.target_path); }}
            className="truncate cursor-pointer hover:underline"
            style={{ maxWidth: '40%', background: 'none', border: 'none', padding: 0, textAlign: 'left', color: 'var(--color-success)' }}
            title={uiText("打开所在文件夹：{0}", record.target_path)}
          >
            {shortenPath(record.target_path)}
          </button>
        </div>

        {/* status */}
        <div className="flex-shrink-0 w-5 flex justify-center" title={linkStatus === 'healthy' ? uiText("正常") : linkStatus === 'broken_fixable' ? uiText("链接失效，可重新迁移修复") : linkStatus === 'broken_lost' ? uiText("数据已丢失，只能清理") : linkStatus === 'no_data' ? uiText("应用已卸载，没有可恢复的数据") : ''}>
          {linkStatus === 'checking' && <Loader2 className="w-3.5 h-3.5 animate-spin" style={{ color: 'var(--text-tertiary)' }} />}
          {linkStatus === 'healthy' && <CheckCircle2 className="w-3.5 h-3.5" style={{ color: 'var(--color-success)' }} />}
          {(linkStatus === 'broken_fixable' || linkStatus === 'broken_lost' || linkStatus === 'no_data') && <span title={linkStatus === 'no_data' ? uiText("应用已卸载，没有可恢复的数据") : uiText("链接失效，可重新迁移或清理")}><AlertTriangle className="w-3.5 h-3.5" style={{ color: linkStatus === 'broken_lost' || linkStatus === 'no_data' ? 'var(--color-danger)' : 'var(--color-warning)' }} /></span>}
        </div>

        {/* size */}
        <span className="text-[11px] tabular-nums flex-shrink-0 w-16 text-right" style={{ color: 'var(--text-secondary)' }}>
          {formatSize(record.size)}
        </span>

        {/* action: 可修复 → 更多菜单(重新迁移/删除记录) + 清理, 数据丢失 → 清理, 正常 → 恢复 */}
        {linkStatus === 'broken_fixable' ? (
          <>
            {isRestoring ? (
              <button
                disabled
                className="btn btn-sm h-6 text-[11px] flex-shrink-0"
                style={{
                  // 重新迁移进度直接绘制在按钮底色中，保持历史列表列宽稳定。
                  background: `linear-gradient(to right, var(--color-primary-light) 0%, var(--color-primary-light) ${Math.round(restoreProgress ?? 0)}%, transparent ${Math.round(restoreProgress ?? 0)}%)`,
                  borderColor: 'var(--color-primary)',
                  color: 'var(--color-primary)',
                }}
                title={uiText("应用更新或手动改动导致链接失效，将原路径当前内容重新迁移到目标位置并重建链接")}
              >
                <Loader2 className="w-3 h-3 animate-spin" />
                {`${Math.round(restoreProgress ?? 0)}%`}
              </button>
            ) : (
              <button
                type="button"
                onClick={e => {
                  e.stopPropagation();
                  // 菜单按 140px 宽右对齐到按钮下方，超出视口时由 ContextMenu 自动翻转
                  const rect = e.currentTarget.getBoundingClientRect();
                  onMore?.(record, { x: Math.max(8, rect.right - 140), y: rect.bottom + 4 });
                }}
                className="btn btn-sm h-6 text-[11px] flex-shrink-0"
                style={{ color: 'var(--color-primary)', borderColor: 'var(--color-primary)' }}
                title={uiText("更多操作")}
                aria-label={uiText("更多操作")}
                aria-haspopup="menu"
              >
                {uiText("操作")}
                <ChevronDown className="w-3 h-3" />
              </button>
            )}
            <button
              onClick={e => { e.stopPropagation(); onCleanup?.(record.id); }}
              disabled={isRestoring}
              className="btn btn-sm h-6 text-[11px] flex-shrink-0"
              style={{ color: 'var(--color-danger)', borderColor: 'var(--color-danger)' }}
              title={uiText("清理残留记录（不删除原路径数据）")}
            >
              <Trash2 className="w-3 h-3" />
              {uiText("清理")}
            </button>
          </>
        ) : (linkStatus === 'broken_lost' || linkStatus === 'no_data') ? (
          <button
            onClick={e => { e.stopPropagation(); onCleanup?.(record.id); }}
            disabled={isRestoring}
            className="btn btn-sm h-6 text-[11px] flex-shrink-0"
            style={{ color: 'var(--color-danger)', borderColor: 'var(--color-danger)' }}
            title={linkStatus === 'no_data' ? uiText("应用已卸载，没有可恢复的数据，清理记录") : uiText("清理残留记录（数据已丢失，无法恢复）")}
          >
            {isRestoring ? <Loader2 className="w-3 h-3 animate-spin" /> : <Trash2 className="w-3 h-3" />}
            {linkStatus === 'no_data' ? uiText("清理记录") : uiText("清理")}
          </button>
        ) : (
          <button
            onClick={e => { e.stopPropagation(); onRestore(record.id, record.record_type || 'App'); }}
            disabled={isRestoring || linkStatus === 'checking'}
            className="btn btn-sm h-6 text-[11px] flex-shrink-0"
            style={isRestoring ? {
              // 恢复进度直接绘制在按钮底色中，保持历史列表列宽稳定。
              background: `linear-gradient(to right, var(--color-primary-light) 0%, var(--color-primary-light) ${Math.round(restoreProgress ?? 0)}%, transparent ${Math.round(restoreProgress ?? 0)}%)`,
              borderColor: 'var(--color-primary)',
              color: 'var(--color-primary)',
            } : undefined}
            title={linkStatus === 'checking' ? uiText("检测中…") : uiText("恢复")}
          >
            {isRestoring ? <Loader2 className="w-3 h-3 animate-spin" /> : <RotateCcw className="w-3 h-3" />}
            {/* 恢复中展示后端百分比，避免历史页只能看到 loading。 */}
            {isRestoring ? `${Math.round(restoreProgress ?? 0)}%` : uiText("恢复")}
          </button>
        )}

        {/* expand toggle */}
        <div className="flex-shrink-0 w-4">
          {expanded
            ? <ChevronUp className="w-3 h-3" style={{ color: 'var(--text-tertiary)' }} />
            : <ChevronDown className="w-3 h-3" style={{ color: 'var(--text-tertiary)' }} />
          }
        </div>
      </div>

      {/* expand detail panel — 手风琴过渡 */}
      <div
        className="overflow-hidden transition-all duration-200 ease-out"
        style={{
          maxHeight: expanded ? '200px' : '0px',
          opacity: expanded ? 1 : 0,
          borderTop: expanded ? '1px solid var(--border-color)' : '1px solid transparent',
          // 展开面板铺在列表卡片之上，用 --bg-inset 而不是 --bg-row-hover：
          // 后者在玻璃外观下是不透明度很高的白，叠在半透明卡片上会成为一块实色。
          background: 'var(--bg-inset)',
        }}
        onClick={e => e.stopPropagation()}
      >
        <div className="px-5 py-3 grid grid-cols-2 gap-x-8 gap-y-2 text-[11px]">
          <div>
            <span style={{ color: 'var(--text-tertiary)' }}>{uiText("原始路径")}</span>
            <button
              type="button"
              onClick={() => onOpenPath(record.original_path)}
              className="break-all mt-0.5 flex items-start gap-1 text-left cursor-pointer hover:underline"
              style={{ background: 'none', border: 'none', padding: 0, color: 'var(--text-primary)' }}
              title={uiText("打开所在文件夹")}
            >
              <FolderOpen className="w-3 h-3 mt-0.5 flex-shrink-0" style={{ color: 'var(--color-primary)' }} />
              {record.original_path}
            </button>
          </div>
          <div>
            <span style={{ color: 'var(--text-tertiary)' }}>{uiText("目标路径")}</span>
            <button
              type="button"
              onClick={() => onOpenPath(record.target_path)}
              className="break-all mt-0.5 flex items-start gap-1 text-left cursor-pointer hover:underline"
              style={{ background: 'none', border: 'none', padding: 0, color: 'var(--text-primary)' }}
              title={uiText("打开所在文件夹")}
            >
              <FolderOpen className="w-3 h-3 mt-0.5 flex-shrink-0" style={{ color: 'var(--color-primary)' }} />
              {record.target_path}
            </button>
          </div>
          <div>
            <span style={{ color: 'var(--text-tertiary)' }}>{uiText("迁移时间")}</span>
            <p style={{ color: 'var(--text-primary)' }}>{formatFullDate(record.migrated_at)}</p>
          </div>
          <div>
            <span style={{ color: 'var(--text-tertiary)' }}>{uiText("记录 ID")}</span>
            <p className="break-all text-[10px]" style={{ color: 'var(--text-primary)' }}>{record.id}</p>
          </div>
          <div>
            <span style={{ color: 'var(--text-tertiary)' }}>{uiText("链接状态")}</span>
            <p style={{
              color: linkStatus === 'healthy' ? 'var(--color-success)'
                : linkStatus === 'broken_fixable' ? 'var(--color-warning)'
                : linkStatus === 'broken_lost' ? 'var(--color-danger)'
                : 'var(--text-secondary)'
            }}>
              {linkStatus === 'healthy' ? uiText("正常")
                : linkStatus === 'broken_fixable' ? uiText("链接失效（应用更新或手动改动），可重新迁移修复")
                : linkStatus === 'broken_lost' ? uiText("严重损坏（数据已丢失，只能清理）")
                : linkStatus === 'checking' ? uiText("检查中")
                : uiText("未知")}
            </p>
          </div>
          <div>
            <span style={{ color: 'var(--text-tertiary)' }}>{uiText("大小")}</span>
            <p style={{ color: 'var(--text-primary)' }}>{formatSize(record.size)}</p>
          </div>
        </div>
      </div>
    </div>
  );
}

export default function MigrationHistory({ visible: _visible }: { visible: boolean }) {
  const storeApi = useViapStore;
  const [records, setRecords] = useState<MigrationRecord[]>(() => storeApi.getState().historyRecords);
  const [loading, setLoading] = useState(true);
  const [restoringId, setRestoringId] = useState<string | null>(null);
  const [restoreProgressMap, setRestoreProgressMap] = useState<Record<string, number>>({});
  const [linkStatuses, setLinkStatuses] = useState<Record<string, LinkStatus>>({});
  const { toast, showToast, hideToast } = useToast();

  const [searchQuery, setSearchQuery] = useState('');
  const [filterType, setFilterType] = useState<'all' | 'App' | 'LargeFolder'>('all');
  const [sortBy, setSortBy] = useState<SortBy>('date_desc');
  // 迁移记录重建弹窗：仅在用户点击时打开（不做自动检查）
  const [linkRecoveryOpen, setLinkRecoveryOpen] = useState(false);
  const [sizeScanRunning, setSizeScanRunning] = useState(false);
  // 右键菜单与删除确认
  // 行菜单：右键只保留删除记录；行内「更多」按钮额外提供重新迁移
  const [rowMenu, setRowMenu] = useState<{ record: MigrationRecord; x: number; y: number; mode: 'context' | 'more' } | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<MigrationRecord | null>(null);
  const [deleteBackupToo, setDeleteBackupToo] = useState(false);
  const [deleting, setDeleting] = useState(false);

  /** 列头点击排序：同 key 三态切换 asc → desc → 清除（回到 date_desc） */
  function handleColumnSort(key: SortKey) {
    const map: Record<SortKey, [SortBy, SortBy]> = {
      name: ['name_asc', 'name_desc'],
      path: ['path_asc', 'path_desc'],
      size: ['size_desc', 'size_asc'],  // 体积默认降序更符合直觉
    };
    const [asc, desc] = map[key];
    if (sortBy === asc) { setSortBy(desc); }
    else if (sortBy === desc) { setSortBy('date_desc'); }
    else { setSortBy(asc); }
  }
  const [currentPage, setCurrentPage] = useState(1);
  const PAGE_SIZE = 20;
  // 分页浮层是绝对定位、不占布局空间，会盖住列表最后一行，
  // 所以给滚动内容补一段等高留白（浮层高度 36px + 距底 8px + 余量 8px）。
  const PAGER_OVERLAY_RESERVE_PX = 52;

  /** 删除单条迁移记录：默认保留自动备份里的同一条记录，勾选后才一并删除 */
  async function handleConfirmDeleteRecord() {
    if (!deleteTarget) return;
    setDeleting(true);
    try {
      const result = await invoke<MigrationResult>('delete_migration_record', {
        historyId: deleteTarget.id,
        removeBackup: deleteBackupToo,
      });
      showToast(result.message, 'success', 8000);
      setDeleteTarget(null);
      setDeleteBackupToo(false);
      await loadHistory();
    } catch (error) {
      showToast(uiText("删除失败: {0}", error), 'error');
    } finally {
      setDeleting(false);
    }
  }

  async function loadHistory() {
    try {
      setLoading(true);
      const history = await invoke<MigrationRecord[]>('get_migration_history');
      setRecords(history);
      storeApi.setState({ historyRecords: history, historyRecordsLoaded: true });

      const initialStatuses: Record<string, LinkStatus> = {};
      const needCheck: MigrationRecord[] = [];
      for (const r of history) {
        const cached = getCachedStatus(r.id);
        if (cached && cached !== 'checking') { initialStatuses[r.id] = cached; }
        else { initialStatuses[r.id] = 'checking'; needCheck.push(r); }
      }
      setLinkStatuses(initialStatuses);

      // concurrent check (max 5)
      async function runWithConcurrency(
        items: MigrationRecord[], limit: number, worker: (r: MigrationRecord) => Promise<void>,
      ) {
        const queue = [...items];
        const active: Promise<void>[] = [];
        async function next() {
          while (queue.length > 0) {
            const item = queue.shift()!;
            const p = worker(item);
            active.push(p);
            p.finally(() => { active.splice(active.indexOf(p), 1); });
            if (active.length >= limit) await Promise.race(active);
          }
          await Promise.all(active);
        }
        await next();
      }

      runWithConcurrency(needCheck, 5, async (record) => {
        try {
          const result = await invoke<{
            healthy: boolean;
            target_exists: boolean;
            target_empty: boolean;
            original_exists: boolean;
          }>('check_link_status', { recordId: record.id });
          let status: LinkStatus;
          if (result.healthy) {
            status = 'healthy';
          } else if (!result.target_exists) {
            // 目标不存在：原路径还在 → 数据丢失；原路径也没了 → 应用已卸载
            status = result.original_exists ? 'broken_lost' : 'no_data';
          } else if (result.target_empty && !result.original_exists) {
            status = 'no_data'; // 目标空且原路径消失 → 无可恢复数据
          } else {
            // 目标存在（空或非空）且原路径有内容 → 可修复：
            // 应用更新重建了原路径目录（新版本）或目标仍有数据
            status = 'broken_fixable';
          }
          setCachedStatus(record.id, status);
          setLinkStatuses(prev => ({ ...prev, [record.id]: status }));
        } catch {
          setLinkStatuses(prev => ({ ...prev, [record.id]: 'unknown' }));
        }
      });
    } catch (error) {
      console.error('Failed to load history:', error);
      showToast(uiText("加载历史记录失败"), 'error');
    } finally { setLoading(false); }
  }

  /** 清理损坏的迁移记录（用户手动绕过 Viap 操作导致，直接清理残留） */
  async function handleCleanupBroken(historyId: string) {
    try {
      setRestoringId(historyId);
      const result = await invoke<MigrationResult>('cleanup_broken_record', { historyId });
      if (result.success) {
        showToast(result.message, 'success');
        // 清除健康缓存后重新加载列表
        setCachedStatus(historyId, 'unknown' as LinkStatus);
        await loadHistory();
      } else {
        showToast(result.message || uiText("清理失败"), 'error');
      }
    } catch (error) {
      showToast(uiText("清理失败: {0}", error), 'error');
    } finally {
      setRestoringId(null);
    }
  }

  /**
   * 重新迁移因应用更新而失效的记录：把原路径当前内容（新版本）重新迁移到
   * 目标位置并重建链接。目标目录非空时先请求后端确认标记，弹窗确认后重试。
   */
  async function handleRemigrate(historyId: string) {
    const record = records.find(item => item.id === historyId);
    let unlisten: UnlistenFn | null = null;
    try {
      setRestoringId(historyId);
      setRestoreProgressMap(prev => ({ ...prev, [historyId]: 0 }));
      if (record) {
        try {
          // 重新迁移复用 migration-progress 事件，按原路径 task_id 匹配
          unlisten = await listen<MigrationProgressEvent>('migration-progress', (event) => {
            const data = event.payload;
            if (data.task_id.toLowerCase() === record.original_path.toLowerCase()) {
              setRestoreProgressMap(prev => ({ ...prev, [historyId]: data.percent }));
            }
          });
        } catch { /* 监听失败不阻断重迁移 */ }
      }
      let result = await invoke<MigrationResult>('remigrate_ghost_link', { historyId });

      // 目标目录非空：弹窗确认后带 forceOverwrite 重试（覆盖目标残留）
      if (!result.success && result.message.startsWith('TARGET_NOT_EMPTY_CONFIRM:')) {
        const targetPath = result.message.replace('TARGET_NOT_EMPTY_CONFIRM:', '');
        const confirmed = await confirm(
          uiText("目标目录 {0} 不为空，重新迁移将覆盖其中的内容。\n\n", targetPath) +
          uiText("原路径当前的内容（应用更新后的新版本）会完整迁移过去，目标中现有文件将被删除。是否继续？"),
          { title: uiText("确认覆盖目标目录"), kind: 'warning' },
        );
        if (!confirmed) return;
        result = await invoke<MigrationResult>('remigrate_ghost_link', { historyId, forceOverwrite: true });
      }

      if (result.success) {
        showToast(result.message, 'success');
        setCachedStatus(historyId, 'unknown' as LinkStatus);
        await loadHistory();
      } else {
        showToast(result.message || uiText("重新迁移失败"), 'error');
      }
    } catch (error) {
      showToast(uiText("重新迁移失败: {0}", error), 'error');
    } finally {
      if (unlisten) unlisten();
      setRestoringId(null);
    }
  }

  async function handleRestore(historyId: string, _recordType: string) {
    const record = records.find(item => item.id === historyId);
    let unlisten: UnlistenFn | null = null;
    try {
      setRestoringId(historyId);
      setRestoreProgressMap(prev => ({ ...prev, [historyId]: 0 }));
      if (record) {
        try {
          unlisten = await listen<MigrationProgressEvent>('migration-progress', (event) => {
            const data = event.payload;
            // 恢复事件以原路径为 task_id，历史页按记录 ID 更新对应行按钮。
            if (data.task_id.toLowerCase() === record.original_path.toLowerCase()) {
              setRestoreProgressMap(prev => ({ ...prev, [historyId]: data.percent }));
            }
          });
        } catch { /* 监听失败不阻断恢复 */ }
      }
      // 统一使用 restore_app，后端根据 record_type 自动分发恢复逻辑
      // 避免 restore_large_folder 不更新 history 状态导致记录残留的问题
      const result = await invoke<MigrationResult>('restore_app', { historyId });

      if (result.success) {
        showToast(uiText("已成功恢复"), 'success');
        // 清除该条记录的健康状态缓存，避免缓存过期前显示旧状态
        setCachedStatus(historyId, 'unknown' as LinkStatus);
        await loadHistory();
      } else {
        if (result.message.startsWith('RECORD_CLEANED_NO_DATA:')) {
          // 后端已将无数据记录标记为已清理，必须立即同步列表，避免旧行继续显示恢复按钮。
          showToast(result.message.replace('RECORD_CLEANED_NO_DATA:', ''), 'info', 8000);
          setCachedStatus(historyId, 'unknown' as LinkStatus);
          await loadHistory();
        } else if (result.message === uiText("另一个迁移或恢复任务正在进行中，请等待完成后再试")) {
          showToast(uiText("请等待当前恢复任务完成后再操作"), 'info');
        } else {
          showToast(result.message, 'error');
        }
      }
    } catch (error) {
      showToast(uiText("恢复失败: {0}", error), 'error');
    } finally {
      if (unlisten) unlisten();
      setRestoreProgressMap(prev => {
        const next = { ...prev };
        delete next[historyId];
        return next;
      });
      setRestoringId(null);
    }
  }

  useEffect(() => {
    // 优先从 Zustand 缓存恢复，避免重复加载
    if (storeApi.getState().historyRecordsLoaded) {
      setRecords(storeApi.getState().historyRecords);
      setLoading(false);
      return;
    }
    loadHistory();
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  // 后台补全体积：重建的记录先按 -- 展示，算完逐条推送并就地刷新
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let disposed = false;

    (async () => {
      const stop = await listen<MigrationRecordSizeEvent>('migration-record-size', (event) => {
        const { record_id, size } = event.payload;
        setRecords((previous) => previous.map((record) => (
          record.id === record_id ? { ...record, size } : record
        )));
        // 同步全局缓存，避免切换页面后回退成旧体积
        storeApi.setState({
          historyRecords: storeApi.getState().historyRecords.map((record) => (
            record.id === record_id ? { ...record, size } : record
          )),
        });
      });
      if (disposed) stop();
      else unlisten = stop;
    })();

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  /** 打开路径所在文件夹：原始/目标路径都可能已不存在，失败时给出提示 */
  async function handleOpenPath(path: string) {
    const parent = path.replace(/[\\/][^\\/]+$/, '');
    try {
      await invoke('open_folder', { path: parent || path });
    } catch (error) {
      showToast(uiText("无法打开该位置：{0}", error), 'error');
    }
  }

  /** 手动触发体积补全：只处理体积为 0 的活跃记录 */
  async function handleFillSizes() {
    setSizeScanRunning(true);
    try {
      const queued = await invoke<number>('start_recovered_size_scan');
      showToast(queued > 0 ? uiText("正在后台统计 {0} 条记录的大小", queued) : uiText("没有需要补全的记录"), queued > 0 ? 'success' : 'info');
    } catch (error) {
      showToast(uiText("补全大小失败: {0}", error), 'error');
    } finally {
      setSizeScanRunning(false);
    }
  }

  const totalSize = records.reduce((sum, r) => sum + r.size, 0);
  // 体积为 0 的活跃记录只可能来自重建，据此提供「补全大小」入口
  const missingSizeCount = records.filter(record => record.status === 'active' && record.size === 0).length;
  const brokenCount = Object.values(linkStatuses).filter(s => s === 'broken_fixable' || s === 'broken_lost').length;

  const filteredRecords = useMemo(() => {
    let result = [...records];
    if (searchQuery.trim()) {
      const q = searchQuery.trim().toLowerCase();
      result = result.filter(r => r.app_name.toLowerCase().includes(q));
    }
    if (filterType !== 'all') {
      result = result.filter(r => (r.record_type || 'App') === filterType);
    }
    result.sort((a, b) => {
      switch (sortBy) {
        case 'date_asc': return a.migrated_at - b.migrated_at;
        case 'size_desc': return b.size - a.size;
        case 'size_asc': return a.size - b.size;
        case 'name_asc': return a.app_name.localeCompare(b.app_name, uiLocale());
        case 'name_desc': return b.app_name.localeCompare(a.app_name, uiLocale());
        case 'path_asc': return (a.original_path || '').localeCompare(b.original_path || '');
        case 'path_desc': return (b.original_path || '').localeCompare(a.original_path || '');
        default: return b.migrated_at - a.migrated_at;
      }
    });
    return result;
  }, [records, searchQuery, filterType, sortBy]);

  const totalPages = Math.max(1, Math.ceil(filteredRecords.length / PAGE_SIZE));
  const pageRecords = filteredRecords.slice((currentPage - 1) * PAGE_SIZE, currentPage * PAGE_SIZE);

  useEffect(() => { setCurrentPage(1); }, [searchQuery, filterType]);

  return (
    <div className="h-full overflow-hidden flex flex-col"
      style={{ padding: '12px var(--spacing-8)', width: '100%' }}>
      {/* search / filter / sort + stats + refresh — 固定在顶部，不参与滚动 */}
      <div className="flex items-center gap-2 flex-wrap flex-shrink-0"
        style={{ paddingBottom: '12px', borderBottom: '1px solid var(--border-color-row)' }}>
          {/* 与「应用管理」同一套规则：搜索与筛选按容器宽度按比例伸缩，各自带上下界 */}
          <div className="relative flex-1 min-w-[170px] max-w-[30%]">
            <Search className="absolute left-2 top-1/2 -translate-y-1/2 w-3.5 h-3.5" style={{ color: 'var(--text-tertiary)' }} />
            <input
              type="text" placeholder={uiText("搜索名称...")} value={searchQuery}
              onChange={e => setSearchQuery(e.target.value)}
              className="w-full h-8 pl-7 pr-7 text-[12px] rounded border outline-none transition-colors"
              style={{ background: 'var(--bg-input)', borderColor: 'var(--border-color-control)', color: 'var(--text-primary)' }}
              onFocus={(e) => { e.currentTarget.style.borderColor = 'var(--color-primary)'; }}
              onBlur={(e) => { e.currentTarget.style.borderColor = 'var(--border-color-control)'; }}
            />
            {searchQuery && (
              <button
                onClick={() => setSearchQuery('')}
                className="absolute right-1.5 top-1/2 -translate-y-1/2 w-4 h-4 flex items-center justify-center rounded-sm"
                style={{ color: 'var(--text-tertiary)' }}
                onMouseEnter={(e) => { (e.currentTarget as HTMLElement).style.color = 'var(--text-primary)'; }}
                onMouseLeave={(e) => { (e.currentTarget as HTMLElement).style.color = 'var(--text-tertiary)'; }}
              >
                <X className="w-3 h-3" />
              </button>
            )}
          </div>
          <FilterSelect value={filterType} onChange={setFilterType}
            options={[
              { value: 'all' as const, label: uiText("全部类型") },
              { value: 'App' as const, label: uiText("应用") },
              { value: 'LargeFolder' as const, label: uiText("文件夹") },
            ]}
            className="flex-1 min-w-[104px] max-w-[12%]" />
          <FilterSelect value={sortBy} onChange={setSortBy}
            options={[
              { value: 'date_desc' as const, label: uiText("最新优先") },
              { value: 'date_asc' as const, label: uiText("最早优先") },
              { value: 'name_asc' as const, label: uiText("名称 A-Z") },
              { value: 'name_desc' as const, label: uiText("名称 Z-A") },
              { value: 'path_asc' as const, label: uiText("路径 A-Z") },
              { value: 'path_desc' as const, label: uiText("路径 Z-A") },
              { value: 'size_desc' as const, label: uiText("体积最大") },
              { value: 'size_asc' as const, label: uiText("体积最小") },
            ]}
            className="flex-1 min-w-[104px] max-w-[12%]" />
          {/* stats — 原独立行移至此处，节省垂直空间 */}
          {records.length > 0 && (
            <div className="flex items-center gap-3 text-[12px] ml-2">
              <span style={{ color: 'var(--text-secondary)' }}>
                <History className="w-3.5 h-3.5 inline mr-1" style={{ color: 'var(--text-primary)' }} />
                <strong style={{ color: 'var(--text-primary)' }}>{records.length}</strong> {uiText("项")}
              </span>
              <span style={{ color: 'var(--text-secondary)' }}>
                {uiText("已释放")} <strong style={{ color: 'var(--color-success)' }}>{formatSize(totalSize)}</strong>
              </span>
              {brokenCount > 0 && (
                <span style={{ color: 'var(--color-danger)' }}>
                  <AlertTriangle className="w-3.5 h-3.5 inline mr-1" />
                  <strong>{brokenCount}</strong> {uiText("个异常")}
                </span>
              )}
              {filteredRecords.length !== records.length && (
                <span style={{ color: 'var(--text-tertiary)' }}>
                  {uiText("显示")} {filteredRecords.length}/{records.length}
                </span>
              )}
            </div>
          )}
          {missingSizeCount > 0 && (
            <button
              onClick={handleFillSizes}
              disabled={sizeScanRunning}
              className="btn h-8 text-[12px] flex-shrink-0"
              title={uiText("重新遍历目标目录，补全体积显示为 -- 的记录")}
            >
              {sizeScanRunning ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <HardDrive className="w-3.5 h-3.5" />}
              {uiText("补全大小 (")}{missingSizeCount})
            </button>
          )}
          <button
            onClick={() => setLinkRecoveryOpen(true)}
            className="btn h-8 text-[12px] flex-shrink-0"
            title={uiText("记录被误删后，扫描目录联接重建迁移记录")}
          >
            <Link2 className="w-3.5 h-3.5" />
            {uiText("恢复记录")}
          </button>
          <button onClick={loadHistory} disabled={loading} className="btn h-8 text-[12px] flex-shrink-0 ml-auto">
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
          </button>
        </div>

      {/* loading / 空态 */}
      {loading ? (
        <div className="flex-1 flex items-center justify-center">
          <Loader2 className="w-5 h-5 animate-spin" style={{ color: 'var(--color-primary)' }} />
        </div>
      ) : records.length === 0 ? (
        <EmptyState
          icon={<History />}
          title={uiText("暂无迁移记录")}
          description={uiText("迁移应用或文件夹后将在此显示；若记录被误删可从目录联接重建")}
          action={
            <button onClick={() => setLinkRecoveryOpen(true)} className="btn h-7 text-[12px]">
              <Link2 className="w-3.5 h-3.5" />
              {uiText("扫描恢复迁移记录")}
            </button>
          }
        />
      ) : (
        // 列表卡片：表头与行同属一张卡片，行在卡内滚动；普通模式下这些内容区原本平铺在页面上
        // relative 是分页浮层的定位基准
        <div className="relative flex-1 min-h-0 flex flex-col glass-surface">
          {/* column header — 固定，不参与滚动 */}
          <div className="flex items-center gap-3 flex-shrink-0 text-[10px] uppercase tracking-wider"
            style={{ padding: '0 8px', height: '24px', color: 'var(--text-tertiary)', borderBottom: '1px solid var(--border-color-divider)' }}>
            <div className="flex-shrink-0 w-7" />
            <SortHeader label={uiText("名称")} sortKey="name" sortBy={sortBy} onSort={handleColumnSort}
              style={{ width: '180px', flexShrink: 0 }} />
            <SortHeader label={uiText("原路径")} sortKey="path" sortBy={sortBy} onSort={handleColumnSort}
              style={{ flex: 1, minWidth: 0 }} />
            <div className="flex-shrink-0 w-5" />
            <SortHeader label={uiText("大小")} sortKey="size" sortBy={sortBy} onSort={handleColumnSort}
              style={{ width: '64px', textAlign: 'right', flexShrink: 0 }} />
            <span className="flex-shrink-0" style={{ width: '84px' }} />
          </div>

          {/* 列表 — 独立滚动容器，卡片与表头一同构成外层 */}
          <div className="flex-1 overflow-y-auto min-h-0"
            style={{ paddingBottom: totalPages > 1 ? PAGER_OVERLAY_RESERVE_PX : undefined }}>
            {pageRecords.length === 0 ? (
              <EmptyState icon={<Search />} title={uiText("无匹配记录")} description={uiText("尝试调整筛选条件或搜索关键词")} />
            ) : (
              pageRecords.map(record => (
                <HistoryRow key={record.id} record={record}
                  onRestore={handleRestore}
                  isRestoring={restoringId === record.id}
                  restoreProgress={restoreProgressMap[record.id]}
                  linkStatus={linkStatuses[record.id] || 'unknown'}
                  onCleanup={handleCleanupBroken}
                  onOpenPath={handleOpenPath}
                  onContextMenu={(record, position) => setRowMenu({ record, ...position, mode: 'context' })}
                  onMore={(record, position) => setRowMenu({ record, ...position, mode: 'more' })} />
              ))
            )}
          </div>

          {/* 分页浮层 — 绝对定位在卡片底部居中：不占布局行高，宽度随内容自适应，
              用 min/max 卡住上下界。两种主题共用同一套布局，不做主题区分。
              外层铺满整宽只负责居中，且 pointer-events-none，避免挡住列表的点击。 */}
          {pageRecords.length > 0 && totalPages > 1 && (
            <div className="absolute inset-x-0 z-10 flex justify-center pointer-events-none"
              style={{ bottom: 'var(--spacing-2)' }}>
              <div
                className="glass-popover flex flex-wrap items-center justify-center gap-1.5 px-3 py-1.5 pointer-events-auto"
                style={{
                  width: 'fit-content',
                  minWidth: '208px',
                  maxWidth: 'calc(100% - var(--spacing-6))',
                  background: 'var(--bg-modal)',
                  border: '1px solid var(--border-color)',
                  borderRadius: 'var(--radius-lg)',
                  boxShadow: 'var(--shadow-md)',
                }}
              >
                <button onClick={() => setCurrentPage(p => Math.max(1, p - 1))} disabled={currentPage === 1}
                  className="btn h-6 text-[11px] px-2">{uiText("上一页")}</button>
                {Array.from({ length: totalPages }, (_, i) => i + 1).map(p => (
                  <button key={p} onClick={() => setCurrentPage(p)}
                    className="h-6 min-w-[24px] text-[11px] rounded border transition-colors"
                    style={{
                      background: p === currentPage ? 'var(--color-primary)' : 'transparent',
                      borderColor: p === currentPage ? 'var(--color-primary)' : 'var(--border-color)',
                      color: p === currentPage ? 'var(--text-inverse)' : 'var(--text-secondary)',
                    }}>
                    {p}
                  </button>
                ))}
                <button onClick={() => setCurrentPage(p => Math.min(totalPages, p + 1))} disabled={currentPage === totalPages}
                  className="btn h-6 text-[11px] px-2">{uiText("下一页")}</button>
              </div>
            </div>
          )}
        </div>
      )}
      {/* 右键菜单：删除单条记录 */}
      {rowMenu && (
        <ContextMenu
          x={rowMenu.x}
          y={rowMenu.y}
          onClose={() => setRowMenu(null)}
          items={[
            // 「更多」按钮额外提供重新迁移；删除记录两条入口共用同一确认弹窗
            ...(rowMenu.mode === 'more' ? [{
              key: 'remigrate',
              label: uiText("重新迁移"),
              icon: <RefreshCw className="w-3 h-3" />,
              onSelect: () => handleRemigrate(rowMenu.record.id),
            }] : []),
            {
              key: 'delete',
              label: uiText("删除记录"),
              icon: <Trash2 className="w-3 h-3" />,
              danger: true,
              onSelect: () => setDeleteTarget(rowMenu.record),
            },
          ]}
        />
      )}

      {/* 删除二次确认：默认保留自动备份，勾选后才一并删除 */}
      <Modal
        isOpen={deleteTarget !== null}
        onClose={() => { if (!deleting) { setDeleteTarget(null); setDeleteBackupToo(false); } }}
        title={uiText("删除迁移记录")}
      >
        {deleteTarget && (
          <div className="flex flex-col gap-3">
            <div className="rounded border px-3 py-2 text-[12px]" style={{ borderColor: 'var(--border-color)', background: 'var(--bg-row)' }}>
              <p style={{ color: 'var(--text-primary)' }}>{deleteTarget.app_name}</p>
              <p className="mt-1 break-all" style={{ color: 'var(--text-tertiary)' }}>{deleteTarget.original_path}</p>
              <p className="break-all" style={{ color: 'var(--text-tertiary)' }}>→ {deleteTarget.target_path}</p>
            </div>

            <p className="text-[12px]" style={{ color: 'var(--text-secondary)' }}>
              {uiText("删除记录")}<strong style={{ color: 'var(--text-primary)' }}>{uiText("不会删除任何文件")}</strong>{uiText("： 原路径仍是链接，目标位置的数据也保持原样。如果之后需要这条记录，可以在「恢复迁移记录」里重新扫描出来。")}
            </p>

            <label className="flex items-start gap-2 cursor-pointer text-[12px]" style={{ color: 'var(--text-secondary)' }}>
              <Checkbox
                size="sm"
                checked={deleteBackupToo}
                onChange={setDeleteBackupToo}
                className="mt-0.5"
              />
              <span>
                {uiText("同时从自动备份中删除这条记录")}
                <span className="block text-[11px]" style={{ color: 'var(--text-tertiary)' }}>
                  {uiText("不勾选（默认）：备份里仍保留这条记录，之后可从备份导入找回")}
                </span>
              </span>
            </label>

            <div className="flex items-center justify-end gap-2 pt-1">
              <button
                className="btn h-8 text-[12px]"
                onClick={() => { setDeleteTarget(null); setDeleteBackupToo(false); }}
                disabled={deleting}
              >
                {uiText("取消")}
              </button>
              <button
                className="btn h-8 text-[12px]"
                style={{ color: 'var(--color-danger)', borderColor: 'var(--color-danger)' }}
                onClick={handleConfirmDeleteRecord}
                disabled={deleting}
              >
                {deleting ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Trash2 className="w-3.5 h-3.5" />}
                {deleting ? uiText("删除中...") : uiText("确认删除")}
              </button>
            </div>
          </div>
        )}
      </Modal>

      {/* 迁移记录重建弹窗：数据目录被误删后从原路径联接反推记录 */}
      <LinkRecoveryModal
        isOpen={linkRecoveryOpen}
        onClose={() => setLinkRecoveryOpen(false)}
        onImported={() => { loadHistory(); }}
      />

      {/* Toast 根据通知类型自动选择停留时间，错误提示默认更久。 */}
      <Toast message={toast.message} type={toast.type} visible={toast.visible} duration={toast.duration} onClose={hideToast} />
    </div>
  );
}
