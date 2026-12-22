import { uiText } from '../i18n';
// 卸载报告弹窗
//
// 卸载流程结束后给出"前后对比"：列表里已知的安装体积、本次实际释放的空间、
// 仍然残留的项目、以及需要用户自行处理的系统痕迹（服务/驱动/计划任务）。
// 报告文本可一键复制，方便用户留档或在反馈问题时提供现场信息。
//
// 布局按"概览 → 提示 → 对比 → 痕迹 → 原始文本"分层：概览把应用身份与三项体积
// 合到一张卡片里，其余信息各自成卡，底栏固定在面板底部，内容再长也不会把操作按钮顶走。

import { type ReactNode, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  AlertTriangle, Check, ClipboardCopy, FolderOpen, GitCompare, LoaderCircle, Save, Server,
} from 'lucide-react';
import Modal from './Modal';
import type {
  SaveReportOutcome, SnapshotDiffEntry, SystemTrace, UninstallReportData,
} from '../types';

interface UninstallReportModalProps {
  isOpen: boolean;
  onClose: () => void;
  data: UninstallReportData | null;
}

function formatBytes(bytes: number): string {
  if (bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  const index = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  return `${(bytes / 1024 ** index).toFixed(index === 0 ? 0 : 2)} ${units[index]}`;
}

/** 痕迹按类型分组统计，报告里只给数量与名称，避免刷屏 */
function summarizeTraces(traces: SystemTrace[]) {
  const groups: Record<string, SystemTrace[]> = { service: [], driver: [], task: [] };
  for (const trace of traces) {
    (groups[trace.kind] ??= []).push(trace);
  }
  return groups;
}

/**
 * 安装目录的真实体积变化
 *
 * 官方卸载器自己删除文件时我们拿不到"删了多少"，因此用卸载前后的体积差表示；
 * 没有快照（或安装目录不可用）时返回 null，由界面回退到列表中的估算值。
 */
function resolveDirectoryFootprint(data: UninstallReportData) {
  const diff = data.snapshotDiff;
  if (!diff?.has_snapshot || diff.install_dir_bytes_before <= 0) {
    return null;
  }
  const before = diff.install_dir_bytes_before;
  const after = diff.install_dir_bytes_after;
  return { before, after, released: Math.max(0, before - after) };
}

/** 组装可复制的纯文本报告 */
function buildReportText(data: UninstallReportData): string {
  const footprint = resolveDirectoryFootprint(data);
  const lines: string[] = [
    uiText("Viap 卸载报告"),
    uiText("应用：{0}", data.appName),
    uiText("安装目录：{0}", data.installLocation || uiText("未知")),
  ];

  if (footprint) {
    lines.push(
      uiText("安装目录：卸载前 {0} → 现在 {1}", formatBytes(footprint.before), formatBytes(footprint.after))
        + uiText("（已释放 {0}）", formatBytes(footprint.released)),
    );
  } else {
    lines.push(uiText("预计释放（安装目录）：{0}", formatBytes(data.estimatedBytes)));
  }
  if (data.cleanupFreedBytes > 0) {
    lines.push(
      uiText("残留清理另删除：{0}", formatBytes(data.cleanupFreedBytes))
        + uiText("（位于安装目录内的部分已计入上面的差值，不重复累加）"),
    );
  }

  if (data.storePackage) {
    lines.push(uiText("MS Store 包：{0}", data.storePackage.package_full_name));
  }
  if (data.scheduledForReboot.length > 0) {
    lines.push(uiText("重启后自动删除：{0} 项", data.scheduledForReboot.length));
    lines.push(...data.scheduledForReboot.map((item) => `  · ${item}`));
  }
  if (data.failedItems.length > 0) {
    lines.push(uiText("未能删除：{0} 项", data.failedItems.length));
    lines.push(...data.failedItems.map((item) => `  · ${item}`));
  }

  if (data.snapshotDiff?.has_snapshot) {
    const { appeared, disappeared, remaining } = data.snapshotDiff;
    lines.push(uiText("卸载前后对比："));
    lines.push(uiText("  消失 {0} 项（被卸载器删除）", disappeared.length));
    lines.push(uiText("  新增 {0} 项（卸载期间出现，需人工确认归属）", appeared.length));
    lines.push(uiText("  仍在 {0} 项（卸载前后都在，可能是历史残留或其它应用）", remaining.length));
    const describe = (entries: typeof appeared) => entries
      .slice(0, 15)
      .map((entry) => `    · [${entry.group}] ${entry.name}${entry.confidence === 'uncertain' ? uiText("（归属待确认）") : ''}`);
    if (appeared.length > 0) lines.push(...describe(appeared));
    if (disappeared.length > 0) lines.push(...describe(disappeared));
  }

  const groups = summarizeTraces(data.systemTraces);
  if (data.systemTraces.length > 0) {
    lines.push(uiText("系统痕迹（需手动处理，Viap 不会自动删除）："));
    if (groups.service.length > 0) {
      lines.push(uiText("  服务 {0} 个：{1}", groups.service.length, groups.service.map(t => t.name).join(uiText("、"))));
    }
    if (groups.driver.length > 0) {
      lines.push(uiText("  驱动 {0} 个：{1}", groups.driver.length, groups.driver.map(t => t.name).join(uiText("、"))));
    }
    if (groups.task.length > 0) {
      lines.push(uiText("  计划任务 {0} 个：{1}", groups.task.length, groups.task.map(t => t.name).join(uiText("、"))));
    }
  } else {
    lines.push(uiText("系统痕迹：未检测到服务 / 驱动 / 计划任务"));
  }

  return lines.join('\n');
}

/** 概览指标：数字统一用等宽数字，避免字数变化导致列跳动 */
function Metric({ label, value, tone = 'default' }: {
  label: string;
  value: string;
  tone?: 'default' | 'success';
}) {
  return (
    <div className="min-w-0">
      <p className="text-[11px] font-medium" style={{ color: 'var(--text-secondary)' }}>{label}</p>
      <p
        className="mt-1 font-semibold tabular-nums leading-tight break-words"
        style={{
          fontSize: 'calc(var(--font-size-base) + 5px)',
          color: tone === 'success' ? 'var(--color-success)' : 'var(--text-primary)',
        }}
      >
        {value}
      </p>
    </div>
  );
}

/** 对比卡片里的单格统计 */
function DiffStat({ label, value, tone }: {
  label: string;
  value: number;
  tone: 'success' | 'warning' | 'muted';
}) {
  const color = tone === 'success'
    ? 'var(--color-success)'
    : tone === 'warning'
      ? 'var(--color-warning)'
      : 'var(--text-primary)';
  return (
    <div className="report-well px-3 py-2">
      <p className="text-[11px]" style={{ color: 'var(--text-secondary)' }}>{label}</p>
      <p
        className="mt-0.5 font-semibold tabular-nums leading-tight"
        style={{ fontSize: 'calc(var(--font-size-base) + 3px)', color }}
      >
        {value}
      </p>
    </div>
  );
}

/** 提示条：半透明色底随主题变化，不破坏玻璃面板的一致性 */
function Notice({ tone, children }: {
  tone: 'warning' | 'danger' | 'info' | 'success';
  children: ReactNode;
}) {
  const palette = {
    warning: { color: 'var(--color-warning)', background: 'color-mix(in srgb, var(--color-warning) 14%, transparent)' },
    danger: { color: 'var(--color-danger)', background: 'color-mix(in srgb, var(--color-danger) 14%, transparent)' },
    info: { color: 'var(--text-secondary)', background: 'color-mix(in srgb, var(--color-primary) 14%, transparent)' },
    success: { color: 'var(--color-success)', background: 'color-mix(in srgb, var(--color-success) 14%, transparent)' },
  }[tone];
  return (
    <div className="rounded-lg px-3.5 py-2.5 text-[12px] leading-relaxed" style={palette}>
      {children}
    </div>
  );
}

/** 前后对比条目：分组名弱化、名称用正文色，长路径换行而不是截断 */
function EntryList({ entries, maxShown }: { entries: SnapshotDiffEntry[]; maxShown: number }) {
  return (
    <div className="report-well mt-2 max-h-[132px] overflow-y-auto py-1.5 text-[12px] leading-relaxed">
      {entries.slice(0, maxShown).map((entry, index) => (
        <div key={`${entry.group}-${entry.name}-${index}`} className="flex gap-2 px-3 py-0.5">
          <span className="flex-shrink-0 text-[11px]" style={{ color: 'var(--text-tertiary)' }}>[{entry.group}]</span>
          <span className="min-w-0 break-all" style={{ color: 'var(--text-primary)' }}>
            {entry.name}
            {entry.confidence === 'uncertain' && (
              <span style={{ color: 'var(--text-secondary)' }}>{uiText("（归属待确认）")}</span>
            )}
          </span>
        </div>
      ))}
    </div>
  );
}

export default function UninstallReportModal({ isOpen, onClose, data }: UninstallReportModalProps) {
  const [copied, setCopied] = useState(false);
  const [saving, setSaving] = useState(false);
  const [savedPath, setSavedPath] = useState('');
  const [saveError, setSaveError] = useState('');
  const reportText = useMemo(() => (data ? buildReportText(data) : ''), [data]);
  const groups = useMemo(() => summarizeTraces(data?.systemTraces ?? []), [data]);
  const diff = data?.snapshotDiff ?? null;
  const footprint = data ? resolveDirectoryFootprint(data) : null;

  /** 保存报告：把快照与差异一并写入数据目录，便于留档或反馈时附上 */
  async function handleSave() {
    if (!data) return;
    setSaving(true);
    setSaveError('');
    try {
      const outcome = await invoke<SaveReportOutcome>('save_uninstall_report', {
        input: {
          app_name: data.appName,
          install_location: data.installLocation,
          estimated_bytes: data.estimatedBytes,
          uninstall_freed_bytes: data.uninstallFreedBytes,
          cleanup_freed_bytes: data.cleanupFreedBytes,
          failed_items: data.failedItems,
          scheduled_for_reboot: data.scheduledForReboot,
        },
      });
      setSavedPath(outcome.path);
    } catch (error) {
      setSaveError(String(error));
    } finally {
      setSaving(false);
    }
  }

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(reportText);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      // 剪贴板不可用时保持按钮原状，用户仍可手动选中文本
    }
  }

  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      title={uiText("卸载报告")}
      width={600}
      panelClassName="uninstall-report-panel"
      bodyClassName="uninstall-report flex-1 overflow-y-auto px-5 py-4"
      footer={data ? (
        <div className="report-footer flex items-center justify-end gap-2 px-5 py-3">
          <button className="btn h-8 text-[12px]" onClick={handleCopy}>
            {copied ? <Check className="w-3.5 h-3.5" /> : <ClipboardCopy className="w-3.5 h-3.5" />}
            {copied ? uiText("已复制") : uiText("复制报告")}
          </button>
          <button className="btn h-8 text-[12px]" onClick={handleSave} disabled={saving}>
            {saving ? <LoaderCircle className="w-3.5 h-3.5 animate-spin" /> : <Save className="w-3.5 h-3.5" />}
            {saving ? uiText("保存中...") : uiText("保存报告")}
          </button>
          <button className="btn btn-primary h-8 text-[12px]" onClick={onClose}>{uiText("完成")}</button>
        </div>
      ) : undefined}
    >
      {data && (
        <div className="flex flex-col gap-3">
          {/* 概览：应用身份 + 三项体积指标合并展示，避免连续四个同权重小卡片 */}
          <section className="report-card px-4 py-3.5">
            <p className="text-[14px] font-semibold leading-snug break-all" style={{ color: 'var(--text-primary)' }}>
              {data.appName}
            </p>
            <p className="mt-1 flex items-start gap-1.5 text-[12px] leading-relaxed break-all" style={{ color: 'var(--text-secondary)' }}>
              <FolderOpen className="w-3.5 h-3.5 mt-[3px] flex-shrink-0" style={{ color: 'var(--text-tertiary)' }} />
              <span>{data.installLocation || uiText("未知安装目录")}</span>
            </p>
            <div className="report-divider my-3" />
            <div className="grid grid-cols-3 gap-3">
              <Metric
                label={uiText("卸载前占用")}
                value={formatBytes(footprint ? footprint.before : data.estimatedBytes)}
              />
              <Metric
                label={uiText("现在占用")}
                value={footprint ? formatBytes(footprint.after) : uiText("未知")}
              />
              <Metric
                label={uiText("已释放")}
                value={formatBytes(footprint ? footprint.released : data.uninstallFreedBytes + data.cleanupFreedBytes)}
                tone="success"
              />
            </div>
          </section>

          {/* 清理删除量单独说明：安装目录内的部分已经体现在上面的差值里，不能重复相加 */}
          {data.cleanupFreedBytes > 0 && (
            <p className="px-1 text-[12px] leading-relaxed" style={{ color: 'var(--text-secondary)' }}>
              {uiText("残留清理另删除")}{' '}
              <span className="font-medium" style={{ color: 'var(--text-primary)' }}>{formatBytes(data.cleanupFreedBytes)}</span>
              {uiText("（位于安装目录内的部分已计入差值）")}
            </p>
          )}

          {data.storePackage && (
            <Notice tone="info">
              <span className="font-medium" style={{ color: 'var(--text-primary)' }}>{uiText("MS Store 应用：")}</span>
              <span className="break-all">{data.storePackage.package_full_name}</span>
            </Notice>
          )}

          {data.scheduledForReboot.length > 0 && (
            <Notice tone="warning">
              <div className="flex items-start gap-2">
                <AlertTriangle className="w-4 h-4 mt-0.5 flex-shrink-0" />
                <span>{data.scheduledForReboot.length} {uiText("项文件被占用，已安排在下次重启时自动删除。")}</span>
              </div>
            </Notice>
          )}

          {data.failedItems.length > 0 && (
            <Notice tone="danger">
              <div className="flex items-start gap-2">
                <AlertTriangle className="w-4 h-4 mt-0.5 flex-shrink-0" />
                <span className="font-medium">{data.failedItems.length} {uiText("项未能删除（可尝试以管理员身份重试）：")}</span>
              </div>
              <div className="mt-1.5 max-h-[96px] overflow-y-auto pl-6 text-[12px] leading-relaxed">
                {data.failedItems.map((item, index) => (
                  <div key={index} className="break-all">· {item}</div>
                ))}
              </div>
            </Notice>
          )}

          {diff?.has_snapshot && (
            <section className="report-card px-4 py-3.5">
              <p className="flex items-center gap-1.5 text-[12px] font-semibold" style={{ color: 'var(--text-primary)' }}>
                <GitCompare className="w-4 h-4" style={{ color: 'var(--text-secondary)' }} />
                {uiText("卸载前后对比")}
              </p>
              <div className="mt-2.5 grid grid-cols-3 gap-2">
                <DiffStat label={uiText("消失")} value={diff.disappeared.length} tone="success" />
                <DiffStat label={uiText("新增")} value={diff.appeared.length} tone="warning" />
                <DiffStat label={uiText("仍在")} value={diff.remaining.length} tone="muted" />
              </div>

              {diff.appeared.length > 0 && (
                <div className="mt-3">
                  <p className="text-[12px]" style={{ color: 'var(--text-secondary)' }}>
                    {uiText("卸载期间新出现（可作残留线索，归属需人工确认）：")}
                  </p>
                  <EntryList entries={diff.appeared} maxShown={20} />
                </div>
              )}

              {diff.disappeared.length > 0 && (
                <details className="mt-2.5">
                  <summary className="cursor-pointer select-none text-[12px]" style={{ color: 'var(--text-secondary)' }}>
                    {uiText("查看被删除的 {0} 项", diff.disappeared.length)}
                  </summary>
                  <EntryList entries={diff.disappeared} maxShown={30} />
                </details>
              )}

              {diff.appeared.length === 0 && diff.disappeared.length === 0 && (
                <p className="mt-2.5 text-[12px]" style={{ color: 'var(--text-secondary)' }}>
                  {uiText("标准位置与安装目录均无变化")}
                </p>
              )}
            </section>
          )}

          <section className="report-card px-4 py-3.5">
            <p className="flex items-center gap-1.5 text-[12px] font-semibold" style={{ color: 'var(--text-primary)' }}>
              <Server className="w-4 h-4" style={{ color: 'var(--text-secondary)' }} />
              {uiText("系统痕迹（需手动处理）")}
            </p>
            {data.systemTraces.length === 0 ? (
              <p className="mt-2 text-[12px]" style={{ color: 'var(--text-secondary)' }}>
                {uiText("未检测到服务 / 驱动 / 计划任务")}
              </p>
            ) : (
              <div className="mt-2 flex flex-col gap-1.5 text-[12px] leading-relaxed">
                {(['service', 'driver', 'task'] as const).map((kind) => {
                  const items = groups[kind];
                  if (!items || items.length === 0) return null;
                  const label = kind === 'service' ? uiText("服务") : kind === 'driver' ? uiText("驱动") : uiText("计划任务");
                  return (
                    <div key={kind} className="flex gap-2">
                      <span className="flex-shrink-0 font-medium" style={{ color: 'var(--text-primary)' }}>
                        {label} {items.length} {uiText("个：")}
                      </span>
                      <span className="min-w-0 break-all" style={{ color: 'var(--text-secondary)' }}>
                        {items.map(trace => trace.name).join(uiText("、"))}
                      </span>
                    </div>
                  );
                })}
              </div>
            )}
          </section>

          <details className="report-card px-4 py-3">
            <summary className="cursor-pointer select-none text-[12px] font-medium" style={{ color: 'var(--text-secondary)' }}>
              {uiText("查看可复制报告")}
            </summary>
            <pre
              className="report-well mt-2.5 max-h-[200px] overflow-auto px-3 py-2.5 text-[11px] leading-[1.7] whitespace-pre-wrap break-all select-text"
              style={{
                fontFamily: "'Cascadia Mono', Consolas, 'SFMono-Regular', monospace",
                color: 'var(--text-secondary)',
              }}
            >
              {reportText}
            </pre>
          </details>

          {savedPath && (
            <Notice tone="success">
              {uiText("报告已保存：")}<span className="break-all">{savedPath}</span>
            </Notice>
          )}
          {saveError && (
            <Notice tone="danger">
              {uiText("保存报告失败：")}<span className="break-all">{saveError}</span>
            </Notice>
          )}
        </div>
      )}
    </Modal>
  );
}
