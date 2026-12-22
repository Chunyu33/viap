import { uiText } from '../i18n';
// 残留清理弹窗组件
// 极简风格：半透明背景 + 高对比风险操作按钮

import { useMemo } from 'react';
import { AlertTriangle, Check, LoaderCircle, ScanSearch, Server, Trash2, X } from 'lucide-react';
import Modal from './Modal';
import { AppProcessInfo, LeftoverItem, SystemTrace } from '../types';

/** 残留类型展示名：后端用稳定标识（Folder/File/Registry/RegistryValue/Service/Driver/Task），本地化放在展示层 */
const LEFTOVER_TYPE_LABELS: Record<string, string> = {
  Folder: uiText("文件夹"),
  File: uiText("文件"),
  Registry: uiText("注册表"),
  RegistryValue: uiText("启动项"),
  Service: uiText("服务"),
  Driver: uiText("驱动"),
  Task: uiText("计划任务"),
};

function formatLeftoverType(itemType: string): string {
  return LEFTOVER_TYPE_LABELS[itemType] ?? itemType;
}

/** 把清理标识转换成可读路径：痕迹标识只显示名称，注册表值用箭头分隔键与值名 */
function formatLeftoverPath(path: string): string {
  if (path.startsWith('viap-trace://')) {
    const rest = path.slice('viap-trace://'.length);
    const slash = rest.indexOf('/');
    return slash >= 0 ? rest.slice(slash + 1) : path;
  }
  const valueSeparator = path.indexOf('::');
  return valueSeparator > 0 ? `${path.slice(0, valueSeparator)} → ${path.slice(valueSeparator + 2)}` : path;
}

interface CleanupModalProps {
  isOpen: boolean;
  appName: string;
  items: LeftoverItem[];
  loading: boolean;
  scanning: boolean;
  onClose: () => void;
  onToggleItem: (path: string) => void;
  onConfirm: () => void;
  /** 正在运行的相关进程：删除前提示用户先结束它们，否则文件会删不掉 */
  appProcesses?: AppProcessInfo[];
  onKillProcesses?: () => void;
  killingProcesses?: boolean;
  /** 残留的服务 / 驱动 / 计划任务：只提示，Viap 不会自动删除 */
  systemTraces?: SystemTrace[];
}

function formatItemSize(sizeMb: number): string {
  if (sizeMb <= 0) return '-';
  if (sizeMb < 1024) return `${sizeMb.toFixed(2)} MB`;
  return `${(sizeMb / 1024).toFixed(2)} GB`;
}

export default function CleanupModal({
  isOpen,
  appName,
  items,
  loading,
  scanning,
  onClose,
  onToggleItem,
  onConfirm,
  appProcesses = [],
  onKillProcesses,
  killingProcesses = false,
  systemTraces = [],
}: CleanupModalProps) {
  const selectedCount = useMemo(() => items.filter((item) => item.selected).length, [items]);
  // 已进入清理列表的强证据痕迹无需重复展示提示；剩余未进入列表的痕迹仍提示手动处理
  const hintTraces = useMemo(() => {
    const itemPaths = new Set(items.map((item) => item.path));
    return systemTraces.filter((trace) => !itemPaths.has(`viap-trace://${trace.kind}/${trace.name}`));
  }, [items, systemTraces]);

  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      width={640}
      // 扫描或删除进行中不允许点遮罩 / 按 Esc 退出，避免用户在写盘过程中关掉弹窗
      closeOnOverlay={!loading && !scanning}
      bodyClassName="flex-1 overflow-y-auto px-5 py-3"
      // 提示块放在头部槽位而不是内容槽位：它们必须固定在顶部不参与滚动，
      // 否则列表一长，用户就看不到「有进程占用，删除会失败」这条关键提示。
      header={
        <>
          <div
            className="flex items-start justify-between flex-shrink-0 px-5 pt-4 pb-3"
            style={{ borderBottom: '1px solid var(--border-color)' }}
          >
            <div className="pr-4 min-w-0">
              <h2 className="text-base font-semibold" style={{ color: 'var(--text-primary)' }}>
                {scanning ? uiText("残留扫描") : uiText("残留清理")}
              </h2>
              <p className="text-xs mt-1" style={{ color: 'var(--text-secondary)' }}>
                {scanning
                  ? uiText("正在检测 {0} 的残留文件...", appName)
                  : uiText("{0} · 共 {1} 项残留，已默认全部选中", appName, items.length)}
              </p>
            </div>
            <button
              onClick={onClose}
              disabled={loading || scanning}
              className="btn btn-ghost btn-icon flex-shrink-0"
              aria-label={uiText("关闭弹窗")}
            >
              <X className="w-4 h-4" />
            </button>
          </div>

          {/* 相关进程：仍在运行的程序会导致删除失败，先让用户处理掉 */}
          {appProcesses.length > 0 && (
            <div className="mx-5 mt-3 rounded-lg px-3 py-2.5" style={{ background: 'var(--color-warning-light)' }}>
              <p className="text-[12px] font-medium" style={{ color: 'var(--color-warning)' }}>
                <AlertTriangle className="w-3.5 h-3.5 inline mr-1" />
                {uiText("检测到")} {appProcesses.length} {uiText("个相关进程正在运行，删除会失败")}
              </p>
              <p className="mt-1 text-[11px] truncate" style={{ color: 'var(--text-secondary)' }} title={appProcesses.map(p => `${p.name} (${p.pid})`).join(uiText("、"))}>
                {appProcesses.map(p => `${p.name} (${p.pid})`).join(uiText("、"))}
              </p>
              {onKillProcesses && (
                <button
                  onClick={onKillProcesses}
                  disabled={killingProcesses || loading}
                  className="btn h-7 text-[11px] mt-2"
                >
                  {killingProcesses ? <LoaderCircle className="w-3 h-3 animate-spin" /> : <X className="w-3 h-3" />}
                  {killingProcesses ? uiText("结束中...") : uiText("结束这些进程")}
                </button>
              )}
            </div>
          )}

          {/* 系统痕迹：强证据项已在下方清理列表里可勾选；这里只提示仍无法自动处理的项 */}
          {hintTraces.length > 0 && (
            <div className="mx-5 mt-3 rounded-lg px-3 py-2.5" style={{ background: 'var(--bg-panel-block)' }}>
              <p className="text-[12px] font-medium" style={{ color: 'var(--text-secondary)' }}>
                <Server className="w-3.5 h-3.5 inline mr-1" />
                {uiText("检测到")} {hintTraces.length} {uiText("项系统痕迹（需手动处理）")}
              </p>
              <div className="mt-1 max-h-[72px] overflow-y-auto text-[11px]" style={{ color: 'var(--text-tertiary)' }}>
                {hintTraces.map((trace) => (
                  <div key={`${trace.kind}-${trace.name}`} className="break-all">
                    · [{trace.kind === 'service' ? uiText("服务") : trace.kind === 'driver' ? uiText("驱动") : uiText("计划任务")}] {trace.name}
                  </div>
                ))}
              </div>
            </div>
          )}
        </>
      }
      footer={!scanning ? (
        <div
          className="flex items-center justify-between px-5 py-3"
          style={{
            borderTop: '1px solid var(--border-color)',
            background: 'var(--bg-modal-footer)',
          }}
        >
          <div className="flex items-center gap-2">
            <span style={{ color: 'var(--text-secondary)', fontSize: 'var(--font-size-sm)' }}>
              {uiText("已选")} {selectedCount}/{items.length}
            </span>
            {items.length > 0 && (
              <span
                className="cursor-pointer"
                style={{ color: 'var(--color-warning)', fontSize: 'var(--font-size-xs)' }}
                title={uiText("删除后不可恢复")}
              >
                <AlertTriangle className="w-3 h-3 inline" />
              </span>
            )}
          </div>
          <div className="flex items-center" style={{ gap: 'var(--spacing-2)' }}>
            <button className="btn btn-sm" onClick={onClose} disabled={loading}>
              {items.length === 0 ? uiText("关闭") : uiText("取消")}
            </button>
            {items.length > 0 && (
              <button
                onClick={onConfirm}
                disabled={loading || selectedCount === 0}
                className="btn btn-sm"
                style={{
                  background: 'var(--color-danger)',
                  color: 'var(--text-inverse)',
                  borderColor: 'var(--color-danger)',
                }}
              >
                {loading ? (
                  <>
                    <LoaderCircle className="w-3.5 h-3.5 animate-spin" />
                    {uiText("清理中...")}
                  </>
                ) : (
                  <>
                    <Trash2 className="w-3.5 h-3.5" />
                    {uiText("确认清理")}
                  </>
                )}
              </button>
            )}
          </div>
        </div>
      ) : undefined}
    >
      {scanning ? (
        <div className="py-10 px-4 flex flex-col items-center justify-center text-center">
          {/* 扫描等待态：外层涟漪 + 图标上的扫描线 + 不确定进度条，
              在拿不到具体扫描进度时持续给出“仍在工作”的视觉反馈 */}
          <div className="cleanup-scan-visual" aria-hidden="true">
            <span className="cleanup-scan-ring" />
            <span className="cleanup-scan-ring cleanup-scan-ring-delay" />
            <span className="cleanup-scan-core">
              <ScanSearch className="w-7 h-7" />
            </span>
          </div>
          <p className="mt-4 text-[13px] font-medium flex items-center justify-center" style={{ color: 'var(--text-primary)' }}>
            {uiText("正在扫描残留文件")}
            <span className="cleanup-scan-dots" aria-hidden="true"><i /><i /><i /></span>
          </p>
          <p className="mt-1.5 text-[12px] leading-relaxed" style={{ color: 'var(--text-secondary)' }}>
            {uiText("检测 AppData / LocalAppData / ProgramData 及注册表")}
          </p>
          <div
            className="cleanup-scan-bar mt-4"
            role="progressbar"
            aria-label={uiText("正在扫描残留文件...")}
          >
            <span />
          </div>
        </div>
      ) : items.length === 0 ? (
        <div className="py-10 text-center">
          <p style={{ color: 'var(--text-tertiary)', fontSize: 'var(--font-size-sm)' }}>{uiText("未发现可清理残留")}</p>
        </div>
      ) : (
        <div className="flex flex-col" style={{ gap: 'var(--spacing-2)' }}>
          {items.map((item) => (
            <label
              key={item.path}
              className={`flex items-center rounded-lg border transition-all ${loading ? 'cursor-default' : 'cursor-pointer'}`}
              style={{
                padding: '8px 12px',
                borderColor: item.selected ? 'var(--color-primary)' : 'var(--border-color)',
                background: item.selected ? 'var(--color-primary-light)' : 'var(--bg-panel-block)',
              }}
            >
              <div className="relative flex-shrink-0 w-4 h-4">
                {/* 保留原生 checkbox 的键盘/辅助功能，只替换视觉层以跟随首页主题色。 */}
                <input
                  type="checkbox"
                  checked={item.selected}
                  onChange={() => onToggleItem(item.path)}
                  disabled={loading}
                  aria-label={`${item.selected ? uiText("取消选择") : uiText("选择")} ${item.path}`}
                  className="peer absolute inset-0 z-10 m-0 h-4 w-4 cursor-pointer opacity-0 disabled:cursor-default"
                />
                <span
                  aria-hidden="true"
                  className={`absolute inset-0 flex items-center justify-center rounded-sm border transition-colors ${
                    item.selected ? '' : 'opacity-60 peer-hover:opacity-100'
                  }`}
                  style={{
                    background: item.selected ? 'var(--color-primary)' : 'transparent',
                    borderColor: item.selected ? 'var(--color-primary)' : 'var(--border-color-strong)',
                  }}
                >
                  {item.selected && <Check className="w-3 h-3 text-white" strokeWidth={3} />}
                </span>
              </div>
              <div className="min-w-0 flex-1 ml-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="badge badge-primary" style={{ fontSize: '10px' }}>{formatLeftoverType(item.item_type)}</span>
                  <span style={{ color: 'var(--text-tertiary)', fontSize: '11px', flexShrink: 0 }}>
                    {formatItemSize(item.size_mb)}
                  </span>
                </div>
                <p
                  className="mt-1 truncate"
                  style={{ color: 'var(--text-primary)', fontSize: '12px' }}
                  title={formatLeftoverPath(item.path)}
                >
                  {formatLeftoverPath(item.path)}
                </p>
              </div>
            </label>
          ))}
        </div>
      )}
    </Modal>
  );
}
