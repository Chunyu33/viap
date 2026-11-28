import { uiText } from '../i18n';
// 迁移进度弹窗组件
// 桌面工具风格：紧凑、克制，与 AppList/CleanupModal 保持一致的视觉语言

import {
  X,
  CheckCircle2,
  AlertTriangle,
  LoaderCircle,
  AlertCircle,
  Ban,
} from 'lucide-react';
import Modal from './Modal';
import { MigrationStep } from '../types';

interface MigrationModalProps {
  isOpen: boolean;
  step: MigrationStep;
  appName: string;
  message: string;
  lockedProcesses: string[];
  progress: number;
  /** 弹窗标题，默认 "应用迁移" */
  title?: string;
  onCancel?: () => void;
  /** 批量迁移进程占用时：跳过此应用继续批量 */
  onForceContinue?: () => void;
  onClose: () => void;
  /** 迁移进行中点击 X 的二次确认回调（由父组件处理 confirm + cancel） */
  onRequestClose: () => void;
}

const stepLabel: Record<MigrationStep, string> = {
  idle: uiText("准备中"),
  checking: uiText("检查进程占用"),
  counting: uiText("扫描文件列表"),
  copying: uiText("复制文件中"),
  verifying: uiText("校验完整性"),
  linking: uiText("创建目录链接"),
  success: uiText("迁移完成"),
  error: uiText("迁移失败"),
};

export default function MigrationModal({
  isOpen,
  step,
  appName,
  message,
  lockedProcesses,
  progress,
  title = uiText("应用迁移"),
  onCancel,
  onForceContinue,
  onClose,
  onRequestClose,
}: MigrationModalProps) {
  const stepText = stepLabel[step] || stepLabel.idle;
  // 进程占用视为终止状态：非 loading，可关闭，无需确认
  const hasProcessLocks = lockedProcesses.length > 0 && step === 'checking';
  const isLoading = !hasProcessLocks && ['checking', 'counting', 'copying', 'verifying', 'linking'].includes(step);
  // 进度条只在数据操作阶段显示，不在进程检查阶段显示（避免用户误以为已经开始复制）
  const showProgressBar = !hasProcessLocks && ['counting', 'copying', 'verifying', 'linking'].includes(step);
  const canClose = step === 'success' || step === 'error' || hasProcessLocks;
  const isSuccess = step === 'success';
  const isError = step === 'error';
  const displayProgress = progress >= 0 && progress <= 100 ? progress : 0;
  // 后端会在扫描/复制阶段持续推送体积信息，这里单独展示，避免用户误以为进度卡住。
  const showProgressDetail = isLoading && !hasProcessLocks && Boolean(message);

  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      width={400}
      // maxHeight 用默认值（640px / 视口余量）：之前传 90vh，迁移失败的长错误信息
      // 会把弹窗撑到几乎占满整屏；默认值足够展示内容，超出部分由 body 内部滚动
      // 迁移进行中不允许点遮罩或按 Esc 直接关闭：那条路径没有二次确认，
      // 必须走标题栏 X（迁移中会先弹确认）才能取消，避免误触中断迁移。
      closeOnOverlay={canClose}
      header={
        <div
          className="flex items-center justify-between flex-shrink-0 px-5 pt-3.5 pb-3"
          style={{ borderBottom: '1px solid var(--border-color)' }}
        >
          <h2 className="text-sm font-semibold" style={{ color: 'var(--text-primary)' }}>
            {title}
          </h2>
          {/* X 始终可见：可关闭时直接关，迁移中则交给父组件做二次确认 */}
          <button
            onClick={canClose ? onClose : onRequestClose}
            className="btn btn-ghost btn-icon"
            aria-label={canClose ? uiText("关闭弹窗") : uiText("取消迁移")}
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      }
      footer={(isLoading || hasProcessLocks || canClose) ? (
        <div
          className="flex items-center justify-center gap-2 px-5 py-3"
          style={{
            borderTop: '1px solid var(--border-color)',
            background: 'var(--bg-modal-footer)',
          }}
        >
          {/* 迁移进行中：取消按钮 */}
          {isLoading && onCancel && !hasProcessLocks && (
            <button
              onClick={onCancel}
              className="btn btn-sm inline-flex items-center gap-1.5"
              style={{
                background: 'var(--color-danger)',
                color: 'var(--text-inverse)',
                borderColor: 'var(--color-danger)',
              }}
            >
              <Ban className="w-3.5 h-3.5" />
              {uiText("取消迁移")}
            </button>
          )}

          {/* 批量迁移进程占用：显示"跳过此应用继续"按钮 */}
          {hasProcessLocks && onForceContinue && (
            <button
              onClick={onForceContinue}
              className="btn btn-sm"
              style={{
                background: 'var(--color-warning)',
                color: 'var(--text-inverse)',
                borderColor: 'var(--color-warning)',
              }}
            >
              {uiText("跳过此应用，继续批量")}
            </button>
          )}

          {/* 关闭 / 停止批量 / 我知道了 */}
          {canClose && (
            <button
              onClick={
                hasProcessLocks && onForceContinue && onCancel
                  ? onCancel
                  : onClose
              }
              className="btn btn-sm"
              style={{
                background:
                  hasProcessLocks && onForceContinue
                    ? 'var(--color-danger)'
                    : 'var(--color-primary)',
                color: 'var(--text-inverse)',
                borderColor:
                  hasProcessLocks && onForceContinue
                    ? 'var(--color-danger)'
                    : 'var(--color-primary)',
              }}
            >
              {hasProcessLocks && onForceContinue
                ? uiText("停止批量迁移")
                : isSuccess
                ? uiText("完成")
                : uiText("我知道了")}
            </button>
          )}
        </div>
      ) : undefined}
    >
      {/* 目标应用名称 */}
      <p
        className="truncate text-center text-sm font-medium mb-4"
        style={{ color: 'var(--text-secondary)' }}
      >
        {appName}
      </p>

      {/* 当前步骤标识 */}
      <div className="flex items-center justify-center gap-2 mb-3">
        {hasProcessLocks && <AlertTriangle className="h-3.5 w-3.5" style={{ color: 'var(--color-warning)' }} />}
        {isLoading && <LoaderCircle className="h-3.5 w-3.5 animate-spin" style={{ color: 'var(--color-primary)' }} />}
        {isSuccess && <CheckCircle2 className="h-3.5 w-3.5" style={{ color: 'var(--color-success)' }} />}
        {isError && <AlertCircle className="h-3.5 w-3.5" style={{ color: 'var(--color-danger)' }} />}
        <span
          className="text-xs font-medium"
          style={{
            color: hasProcessLocks
              ? 'var(--color-warning)'
              : isSuccess
              ? 'var(--color-success)'
              : isError
              ? 'var(--color-danger)'
              : 'var(--text-secondary)',
          }}
        >
          {hasProcessLocks ? uiText("检测到进程占用") : stepText}
        </span>
      </div>

      {/* checking 阶段说明：让用户明确知道还没开始复制 */}
      {!hasProcessLocks && step === 'checking' && (
        <p
          className="text-center text-xs mb-3"
          style={{ color: 'var(--text-tertiary)' }}
        >
          {uiText("正在检测进程占用，检测完成后才会开始复制文件...")}
        </p>
      )}

      {/* 迁移阶段详情：展示已扫描/已复制体积，让磁盘忙碌时 UI 也有明确反馈 */}
      {showProgressDetail && (
        <p
          className="text-center text-xs mb-3"
          style={{ color: 'var(--text-tertiary)' }}
        >
          {message}
        </p>
      )}

      {/* 进度条 */}
      {showProgressBar && (
        <div className="mb-3">
          <div
            className="h-1 rounded-full overflow-hidden"
            style={{ background: 'var(--color-gray-200)' }}
          >
            <div
              className="h-full rounded-full transition-all duration-300 ease-out"
              style={{
                width: `${displayProgress}%`,
                background: 'var(--color-primary)',
              }}
            />
          </div>
          <p
            className="mt-1.5 text-center"
            style={{ color: 'var(--text-tertiary)', fontSize: 'var(--font-size-xs)' }}
          >
            {displayProgress.toFixed(0)}%
          </p>
        </div>
      )}

      {/* 完成提示 */}
      {isSuccess && (
        <div
          className="rounded-lg px-3 py-2 text-center"
          style={{ background: 'var(--color-success-light)' }}
        >
          <p className="text-xs" style={{ color: 'var(--color-success)' }}>
            {uiText("应用已从新位置正常运行")}
          </p>
        </div>
      )}

      {/* 错误详情：长 Windows 路径必须允许断行，避免失败提示撑出横向滚动条。 */}
      {isError && message && (
        <div className="text-center mb-1">
          <p
            className="text-xs leading-relaxed whitespace-pre-line break-all"
            style={{ color: 'var(--text-secondary)' }}
          >
            {message}
          </p>
        </div>
      )}

      {/* 进程锁警告 */}
      {hasProcessLocks && (
        <div
          className="rounded-lg p-3 mb-1"
          style={{ background: 'var(--color-warning-light)' }}
        >
          <div className="flex items-start gap-2">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 flex-shrink-0" style={{ color: 'var(--color-warning)' }} />
            <div className="flex-1 min-w-0">
              <p className="text-xs font-medium mb-1" style={{ color: 'var(--text-primary)' }}>
                {uiText("检测到进程占用")}
              </p>
              {/* 批量模式：显示操作引导，确保用户注意到底部按钮 */}
              {onForceContinue && (
                <p className="text-xs mb-1.5" style={{ color: 'var(--text-secondary)' }}>
                  {uiText("请关闭以下进程后点击「跳过」继续批量，或点击「停止」结束批量迁移。")}
                </p>
              )}
              {/* 进程列表最大高度限制：超过 120px 时可滚动，确保底部按钮始终可见 */}
              <ul className="space-y-0.5 overflow-y-auto" style={{ maxHeight: '120px' }}>
                {lockedProcesses.map((proc, i) => (
                  <li key={i} className="text-xs flex items-center gap-1.5" style={{ color: 'var(--text-secondary)' }}>
                    <span className="h-1 w-1 rounded-full flex-shrink-0" style={{ background: 'var(--color-warning)' }} />
                    {proc}
                  </li>
                ))}
              </ul>
            </div>
          </div>
        </div>
      )}
    </Modal>
  );
}
