import { uiText, uiLocale, type AppLanguage } from '../i18n';
// 设置页面 — 桌面工具风格
// 克制配色，紧凑布局

import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open, confirm } from '@tauri-apps/plugin-dialog';
import { relaunch } from '@tauri-apps/plugin-process';
import { openUrl } from '@tauri-apps/plugin-opener';
import { getVersion } from '@tauri-apps/api/app';
import { PORTABLE_UPDATE_URL, useUpdater } from '../hooks/useUpdater';
import AppIconSvg from '../assets/icon.svg';
import {
  FolderCog, ChevronRight, Copy, Check,
  FolderArchive, Trash2, RefreshCw,
  AppWindow, Loader2, Sun, Moon, Monitor, Database,
  Github, ExternalLink, BookOpen, Heart, Rocket,
  Video, Users, MessageSquare, Activity,
  ShieldCheck, FileCog, DatabaseBackup, Sparkles, Languages,
} from 'lucide-react';
import { useThemeContext } from '../App';
import type { ThemeMode } from '../hooks/useTheme';
import Toast, { useToast } from '../components/Toast';
import UserManual from '../components/UserManual';
import DonateModal from '../components/DonateModal';
import ProjectPromoModal from '../components/ProjectPromoModal';
import Modal from '../components/Modal';
import FilterSelect from '../components/FilterSelect';
import Switch from '../components/Switch';
import type { ConfigFileEntry, DataDirConfig, DataDirSwitchResult, GhostLinkPreview, MirrorBackupInfo } from '../types';
import {
  applyFontSize,
  MAX_FONT_SIZE_PX,
  MIN_FONT_SIZE_PX,
  normalizeFontSizePx,
} from '../utils/fontSize';
import { applyGlass } from '../utils/glassEffect';
import {
  DEFAULT_USER_SETTINGS,
  persistUserSettings,
  readLocalUserSettings,
} from '../utils/userSettings';

interface MigrationStats {
  total_space_saved: number;
  active_migrations: number;
  restored_count: number;
  app_migrations: number;
  folder_migrations: number;
}

interface CleanupResult {
  cleaned_count: number;
  cleaned_size: number;
  errors: string[];
}

// 完整性校验（原「设置 → 安全」）暂时从界面移除：线上发布资产的签名覆盖仍不稳定，
// 用户点了也大概率只看到报错，不如先隐藏。后端 `verify_file_integrity` 命令与
// src-tauri/src/integrity/ 的实现都保留，方案确定后按 git 历史接回界面即可。

/** 配置文件展示文案：与后端返回的 id 一一对应，界面文案不写进后端 */
const CONFIG_FILE_COPY: Record<string, { label: string; description: string; missingDescription: string }> = {
  pointer: {
    label: uiText("配置文件"),
    description: uiText("指向数据存储目录；必须放在数据目录之外，删掉后程序会回到默认目录"),
    missingDescription: uiText("尚未生成，当前使用默认数据存储目录"),
  },
  ui_settings: {
    label: uiText("界面设置"),
    description: uiText("主题、字号、默认迁移目录等偏好；位于数据目录内，随数据目录一起迁移"),
    missingDescription: uiText("尚未生成，当前使用默认界面设置"),
  },
};

function formatSize(bytes: number): string {
  if (bytes === 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

const APP_INFO = {
  name: 'Viap',
  description: uiText("Windows 应用管理与存储重定向工具"),
  email: 'evanlau.hh@qq.com',
};

// 默认目标路径初始为空，由用户手动配置；仅允许选择 C 盘以外的目录。
const DEFAULT_SETTINGS = DEFAULT_USER_SETTINGS;

function loadSettings() {
  return readLocalUserSettings();
}

function saveSettings(s: typeof DEFAULT_SETTINGS) {
  // localStorage 由工具函数同步为兼容缓存，Rust 文件作为便携版可携带的主配置。
  persistUserSettings(s).catch(() => undefined);
}

const FONT_SIZE_PRESETS = [
  { label: uiText("标准"), value: 13 },
  { label: uiText("适中"), value: 14 },
  { label: uiText("较大"), value: 15 },
  { label: uiText("大屏"), value: 18 },
];

/** 字号下拉里的「自定义」项：选中后才允许逐像素编辑 */
const CUSTOM_FONT_SIZE_VALUE = 'custom';

function Toggle({ active, onChange }: { active: boolean; onChange: () => void }) {
  return (
    <button
      onClick={onChange}
      className="relative flex-shrink-0 rounded-full cursor-pointer transition-colors"
      style={{ width: '36px', height: '20px', background: active ? 'var(--color-primary)' : 'var(--color-gray-300)' }}
    >
      <span className="absolute top-0.5 w-4 h-4 bg-white rounded-full shadow-sm transition-all"
        style={{ left: active ? '18px' : '2px' }} />
    </button>
  );
}

function ThemeButton({ mode, currentMode, onClick, icon, label }: {
  mode: ThemeMode; currentMode: ThemeMode; onClick: () => void; icon: React.ReactNode; label: string;
}) {
  const isActive = mode === currentMode;
  return (
    <button onClick={onClick} title={label}
      className={`flex items-center justify-center w-8 h-6 rounded border-none cursor-pointer transition-all ${
        isActive ? '' : 'opacity-50 hover:opacity-100'
      }`}
      style={{
        color: isActive ? 'var(--color-primary)' : 'var(--text-tertiary)',
        background: isActive ? 'var(--color-primary-light)' : 'transparent',
      }}>
      {icon}
    </button>
  );
}

// section header
function SectionHeader({ label }: { label: string }) {
  return (
    <div className="text-[10px] uppercase tracking-wider font-medium mb-2 px-1"
      style={{ color: 'var(--text-tertiary)' }}>{label}</div>
  );
}

/** 问题反馈弹窗 — 复用 Modal 组件，展示邮箱/GitHub Issues/QQ群 */
function FeedbackModal({ isOpen, onClose, email, copiedLabel, onCopy }: {
  isOpen: boolean;
  onClose: () => void;
  email: string;
  copiedLabel: string | null;
  onCopy: (text: string, label: string) => void;
}) {
  const ISSUES_URL = 'https://github.com/Chunyu33/viap/issues';
  const QQ_GROUP = '834582563';

  // 弹窗内复制的样式：左侧标签 + 右侧值 + 复制/打开按钮
  const rowStyle: React.CSSProperties = {
    display: 'flex', alignItems: 'center', justifyContent: 'space-between',
    padding: '12px 0', borderBottom: '1px solid var(--border-color)',
  };
  const labelStyle: React.CSSProperties = {
    fontSize: '13px', fontWeight: 500, color: 'var(--text-primary)',
  };
  const valueStyle: React.CSSProperties = {
    fontSize: '12px', color: 'var(--text-tertiary)', fontFamily: 'monospace',
  };

  return (
    <Modal isOpen={isOpen} onClose={onClose} title={uiText("反馈/建议")} width={480}>
      {/* 邮箱 */}
      <div style={rowStyle}>
        <span style={labelStyle}>{uiText("📧 邮箱")}</span>
        <div className="flex items-center gap-2">
          <span style={valueStyle}>{email}</span>
          <button
            onClick={() => onCopy(email, 'email')}
            className="flex items-center gap-1 text-[11px] transition-colors cursor-pointer border-none bg-transparent"
            style={{ color: copiedLabel === 'email' ? 'var(--color-primary)' : 'var(--text-tertiary)' }}
          >
            {copiedLabel === 'email'
              ? <Check className="w-3 h-3" style={{ color: 'var(--color-primary)' }} />
              : <Copy className="w-3 h-3" />
            }
            {copiedLabel === 'email' ? uiText("已复制") : uiText("复制")}
          </button>
        </div>
      </div>

      {/* GitHub Issues */}
      <div style={rowStyle}>
        <span style={labelStyle}>🔗 GitHub Issues</span>
        <div className="flex items-center gap-2">
          <button
            onClick={() => { openUrl(ISSUES_URL).catch(() => undefined); }}
            className="flex items-center gap-1 text-[11px] no-underline transition-colors cursor-pointer border-none bg-transparent"
            style={{ color: 'var(--text-secondary)', fontFamily: 'inherit' }}
          >
            {uiText("打开")} <ExternalLink className="w-3 h-3" />
          </button>
          <span style={{ color: 'var(--border-color)', fontSize: '11px' }}>|</span>
          <button
            onClick={() => onCopy(ISSUES_URL, 'issues')}
            className="flex items-center gap-1 text-[11px] transition-colors cursor-pointer border-none bg-transparent"
            style={{ color: copiedLabel === 'issues' ? 'var(--color-primary)' : 'var(--text-tertiary)' }}
          >
            {copiedLabel === 'issues'
              ? <Check className="w-3 h-3" style={{ color: 'var(--color-primary)' }} />
              : <Copy className="w-3 h-3" />
            }
            {copiedLabel === 'issues' ? uiText("已复制") : uiText("复制")}
          </button>
        </div>
      </div>

      {/* QQ 交流群 */}
      <div style={{ ...rowStyle, borderBottom: 'none' }}>
        <span style={labelStyle}>{uiText("💬 QQ交流群")}</span>
        <div className="flex items-center gap-2">
          <span style={valueStyle}>{QQ_GROUP}</span>
          <button
            onClick={() => onCopy(QQ_GROUP, 'feedback-qq')}
            className="flex items-center gap-1 text-[11px] transition-colors cursor-pointer border-none bg-transparent"
            style={{ color: copiedLabel === 'feedback-qq' ? 'var(--color-primary)' : 'var(--text-tertiary)' }}
          >
            {copiedLabel === 'feedback-qq'
              ? <Check className="w-3 h-3" style={{ color: 'var(--color-primary)' }} />
              : <Copy className="w-3 h-3" />
            }
            {copiedLabel === 'feedback-qq' ? uiText("已复制") : uiText("复制")}
          </button>
        </div>
      </div>
    </Modal>
  );
}

export default function Settings({ visible: _visible }: { visible: boolean }) {
  const [settings, setSettings] = useState(DEFAULT_SETTINGS);
  const [stats, setStats] = useState<MigrationStats | null>(null);
  const [cleaning, setCleaning] = useState(false);
  const [cleanResult, setCleanResult] = useState<CleanupResult | null>(null);
  const [ghostPreview, setGhostPreview] = useState<GhostLinkPreview | null>(null);
  const [ghostScanning, setGhostScanning] = useState(false);
  const [manualOpen, setManualOpen] = useState(false);
  const [donateModalOpen, setDonateModalOpen] = useState(false);
  const [promoModalOpen, setPromoModalOpen] = useState(false);
  const [feedbackModalOpen, setFeedbackModalOpen] = useState(false);
  const [appVersion, setAppVersion] = useState('...');
  const [dataDir, setDataDir] = useState('');
  const [dataDirLoading, setDataDirLoading] = useState(false);
  const [configFiles, setConfigFiles] = useState<ConfigFileEntry[]>([]);
  // 字号当前是否处于「自定义」：初值由已保存字号是否命中预设决定
  const [customFontSizeMode, setCustomFontSizeMode] = useState(
    () => !FONT_SIZE_PRESETS.some(preset => preset.value === loadSettings().fontSizePx),
  );
  const [customFontSizeDraft, setCustomFontSizeDraft] = useState(() => String(loadSettings().fontSizePx));
  const [backupInfo, setBackupInfo] = useState<MirrorBackupInfo | null>(null);
  const [backupRunning, setBackupRunning] = useState(false);
  const [copiedLabel, setCopiedLabel] = useState<string | null>(null);
  const [showLanguageRestartModal, setShowLanguageRestartModal] = useState(false);
  const currentYear = new Date().getFullYear();

  /** 一键复制到剪贴板，成功后短暂显示已复制状态 */
  async function handleCopy(text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedLabel(label);
      setTimeout(() => setCopiedLabel(null), 1500);
    } catch { /* 剪贴板不可用则静默忽略 */ }
  }

  const { toast, showToast, hideToast } = useToast();
  const themeState = useThemeContext();
  const {
    status: updateStatus, updateInfo, downloadProgress,
    isPortable, checkForUpdate, downloadAndInstall,
  } = useUpdater();

  // 字号可能在别处被改（例如导入旧配置），输入框与预设状态需要跟着同步
  useEffect(() => {
    setCustomFontSizeDraft(String(settings.fontSizePx));
    setCustomFontSizeMode(!FONT_SIZE_PRESETS.some(preset => preset.value === settings.fontSizePx));
  }, [settings.fontSizePx]);

  useEffect(() => {
    setSettings(loadSettings());
    loadStats();
    loadDataDir();
    invoke<ConfigFileEntry[]>('get_config_files')
      .then(setConfigFiles)
      .catch(() => setConfigFiles([]));
    loadBackupInfo();
    getVersion().then(setAppVersion).catch(() => setAppVersion('1.0.0'));
  }, []);

  useEffect(() => {
    try {
      if (sessionStorage.getItem('viap_storage_imported') === '1') {
        showToast(uiText("已从安装版导入用户数据，原安装版数据未被删除"), 'info', 8000);
        sessionStorage.removeItem('viap_storage_imported');
      }
    } catch {
      // 会话存储不可用时跳过提示，数据初始化仍已完成。
    }
  }, [showToast]);

  async function loadStats() {
    try { setStats(await invoke<MigrationStats>('get_migration_stats')); }
    catch { /* ignore */ }
  }
  async function loadDataDir() {
    try { const info = await invoke<DataDirConfig>('get_data_dir_info'); setDataDir(info.data_dir); }
    catch { /* ignore */ }
  }

  async function loadBackupInfo() {
    try { setBackupInfo(await invoke<MirrorBackupInfo>('get_mirror_backup_info')); }
    catch { setBackupInfo(null); }
  }

  /** 手动备份当前迁移数据（不受自动备份开关影响） */
  async function handleBackupNow() {
    setBackupRunning(true);
    try {
      const info = await invoke<MirrorBackupInfo>('backup_now');
      setBackupInfo(info);
      showToast(uiText("迁移记录已备份"), 'success');
    } catch (error) {
      showToast(uiText("备份失败: {0}", error), 'error');
    } finally {
      setBackupRunning(false);
    }
  }

  /** 打开备份目录：目录不存在时由后端先创建 */
  async function handleOpenBackupDir() {
    try {
      await invoke('open_mirror_dir');
    } catch (error) {
      showToast(uiText("打开备份目录失败: {0}", error), 'error');
    }
  }

  /** 切换自动备份开关：与其它界面设置一起落到 ui_settings.json */
  function handleToggleAutoBackup() {
    const enabled = !settings.autoBackupEnabled;
    updateSetting('autoBackupEnabled', enabled);
    showToast(enabled ? uiText("已开启自动备份") : uiText("已关闭自动备份，仅保留手动备份"), 'info');
  }

  /** 打开配置文件所在目录：文件存在时在资源管理器中选中它，未生成时退回到父目录 */
  async function handleOpenConfigFile(entry: ConfigFileEntry) {
    try {
      const targetPath = entry.exists ? entry.path : entry.path.replace(/[\\/][^\\/]+$/, '');
      await invoke('open_folder', { path: targetPath || entry.path });
    } catch (error) {
      showToast(uiText("打开配置文件失败: {0}", error), 'error');
    }
  }

  async function handleChangeDataDir() {
    const selected = await open({ directory: true, multiple: false, title: uiText("选择新的数据存储目录") });
    if (!selected || typeof selected !== 'string') return;
    const confirmed = await confirm(
      uiText("数据目录将从:\n{0}\n\n迁移到:\n{1}\n\n所有数据将自动复制到新位置。", dataDir, selected),
      { title: uiText("确认迁移数据目录"), kind: 'warning', okLabel: uiText("确认迁移"), cancelLabel: uiText("取消") }
    );
    if (!confirmed) return;
    setDataDirLoading(true);
    try {
      const result = await invoke<DataDirSwitchResult>('set_data_dir', { newPath: selected });
      setDataDir(result.data_dir);
      const summary = uiText("数据目录已切换（复制 {0} 个文件，清理旧目录 {1} 项）", result.copied_files, result.removed_entries);
      if (result.warning) showToast(`${summary}\n${result.warning}`, 'info', 8000);
      else showToast(summary, 'success');
      loadBackupInfo();
      invoke<ConfigFileEntry[]>('get_config_files').then(setConfigFiles).catch(() => setConfigFiles([]));
    } catch (e) { showToast(uiText("迁移失败: {0}", e), 'error'); }
    finally { setDataDirLoading(false); }
  }

  async function handleOpenDataDir() {
    try { await invoke('open_data_dir'); }
    catch (e) { showToast(uiText("打开失败: {0}", e), 'error'); }
  }

  async function handlePreviewGhostLinks() {
    try {
      setGhostScanning(true); setGhostPreview(null); setCleanResult(null);
      const result = await invoke<GhostLinkPreview>('preview_ghost_links');
      setGhostPreview(result);
      if (result.entries.length === 0) {
        showToast(uiText("未发现无效记录"), 'info');
      }
    } catch { /* ignore */ }
    finally { setGhostScanning(false); }
  }

  async function handleCleanGhostLinks() {
    try {
      setCleaning(true); setCleanResult(null);
      const result = await invoke<CleanupResult>('clean_ghost_links');
      setCleanResult(result); setGhostPreview(null);
      await loadStats();
    } catch { /* ignore */ }
    finally { setCleaning(false); }
  }

  const updateSetting = <K extends keyof typeof DEFAULT_SETTINGS>(k: K, v: typeof DEFAULT_SETTINGS[K]) => {
    const nextValue = k === 'fontSizePx' ? normalizeFontSizePx(v) : v;
    const ns = { ...settings, [k]: nextValue };
    setSettings(ns);
    saveSettings(ns);
    // 字号是外观设置，保存后立即写入 CSS 变量，四个模块无需刷新即可生效。
    if (k === 'fontSizePx') applyFontSize(nextValue);
    // 玻璃外观同属外观设置：切换根节点 class 即整窗生效，关闭时立即回到原样。
    if (k === 'glassEnabled') applyGlass(nextValue === true);
  };

  /** 字号下拉切换：选预设立即生效，选「自定义」只切换编辑态 */
  function handleFontSizeSelect(value: string) {
    if (value === CUSTOM_FONT_SIZE_VALUE) {
      setCustomFontSizeMode(true);
      setCustomFontSizeDraft(String(settings.fontSizePx));
      return;
    }
    setCustomFontSizeMode(false);
    updateSetting('fontSizePx', Number(value));
  }

  /** 语言下拉切换：只持久化偏好，当前会话保持原语言；
   *  确有变化时弹窗询问是否立即重启，避免用户困惑「为什么没生效」。 */
  function handleLanguageChange(value: AppLanguage) {
    const previous = settings.language ?? uiLocale();
    updateSetting('language', value);
    if (value !== previous) {
      setShowLanguageRestartModal(true);
    }
  }

  /** 提交自定义字号：非法或越界输入回退到合法值，避免把界面撑破 */
  function commitCustomFontSize() {
    const normalized = normalizeFontSizePx(Number(customFontSizeDraft));
    setCustomFontSizeDraft(String(normalized));
    if (normalized !== settings.fontSizePx) {
      updateSetting('fontSizePx', normalized);
    }
  }

  /** 选择默认应用迁移目录（C 盘以外的目录） */
  const handleSelectAppTargetPath = async () => {
    const selected = await open({ directory: true, multiple: false, title: uiText("选择默认应用迁移目录文件夹") });
    if (selected && typeof selected === 'string') updateSetting('defaultAppTargetPath', selected);
  };

  /** 选择默认数据迁移目录（C 盘以外的目录） */
  const handleSelectDataTargetPath = async () => {
    const selected = await open({ directory: true, multiple: false, title: uiText("选择默认数据迁移目录文件夹") });
    if (selected && typeof selected === 'string') updateSetting('defaultDataTargetPath', selected);
  };

  return (
    <div className="h-full overflow-auto" style={{ padding: '16px 20px' }}>
      {/* 单列居中：宽度按窗口比例（并给窄窗口留最小可用宽度），不做分栏 */}
      <div className="flex flex-col gap-4" style={{ width: 'max(560px, 62%)', margin: '0 auto' }}>

        {/* stats summary — 绿色强调分隔线；底色走 .stats-card，
            液态玻璃外观下由 glass.css 换成玻璃底叠品牌色，避免实色色块格格不入 */}
        {stats && stats.active_migrations > 0 && (
          <div className="relative rounded-lg overflow-hidden glass-card stats-card">
            {/* 左侧强调线 */}
            <div className="absolute left-0 top-0 bottom-0 w-1" style={{ background: 'var(--color-primary)' }} />
            <div className="flex items-center gap-6 py-4 px-5 text-[12px]">
              <div className="flex items-baseline gap-1.5">
                <span style={{ color: 'var(--text-secondary)' }}>{uiText("已节省")}</span>
                <strong style={{ color: 'var(--color-primary)', fontSize: '22px', fontWeight: 600, lineHeight: 1 }}>
                  {formatSize(stats.total_space_saved)}
                </strong>
              </div>
              <div className="flex items-center gap-4 ml-auto">
                <span className="text-[11px]" style={{ color: 'var(--text-tertiary)' }}>
                  {stats.active_migrations} {uiText("次迁移")}
                </span>
                {stats.app_migrations > 0 && (
                  <span className="text-[11px] flex items-center gap-1" style={{ color: 'var(--text-secondary)' }}>
                    <AppWindow className="w-3.5 h-3.5" style={{ color: 'var(--color-primary)' }} />
                    {stats.app_migrations} {uiText("应用")}
                  </span>
                )}
                {stats.folder_migrations > 0 && (
                  <span className="text-[11px] flex items-center gap-1" style={{ color: 'var(--text-secondary)' }}>
                    <FolderArchive className="w-3.5 h-3.5" style={{ color: 'var(--color-warning)' }} />
                    {stats.folder_migrations} {uiText("文件夹")}
                  </span>
                )}
              </div>
            </div>
          </div>
        )}

        {/* appearance */}
        <section>
          <SectionHeader label={uiText("外观")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)' }}>
            <div className="setting-item" style={{ padding: '10px 14px' }}>
              {/* 与其他设置行统一的三段式结构：左侧图标块 + 标题/描述 + 右侧控件 */}
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <Languages className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div>
                  <label className="setting-label">{uiText("界面语言")}</label>
                  <p className="setting-desc">{uiText("下次打开 Viap 时生效")}</p>
                </div>
              </div>
              <FilterSelect
                className="w-[130px]"
                value={settings.language ?? uiLocale()}
                onChange={handleLanguageChange}
                options={[
                  { value: 'en', label: 'English' },
                  { value: 'zh-CN', label: '简体中文' },
                ]}
              />
            </div>
              <div className="setting-item" style={{ padding: '10px 14px' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  {themeState.isDark ? <Moon className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                    : <Sun className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />}
                </div>
                <div>
                  <p className="setting-label">{uiText("主题模式")}</p>
                  <p className="setting-desc">{uiText("浅色、深色或跟随系统")}</p>
                </div>
              </div>
              <div className="flex items-center rounded p-0.5 gap-0.5" style={{ background: 'var(--bg-row-hover)' }}>
                <ThemeButton mode="light" currentMode={themeState.mode} onClick={() => themeState.setTheme('light')}
                  icon={<Sun className="w-4 h-4" />} label={uiText("浅色")} />
                <ThemeButton mode="dark" currentMode={themeState.mode} onClick={() => themeState.setTheme('dark')}
                  icon={<Moon className="w-4 h-4" />} label={uiText("深色")} />
                <ThemeButton mode="system" currentMode={themeState.mode} onClick={() => themeState.setTheme('system')}
                  icon={<Monitor className="w-4 h-4" />} label={uiText("系统")} />
              </div>
            </div>
            {/* 液态玻璃外观：默认关闭，打开后整窗切换为半透明玻璃风格（外观设置，与主题独立） */}
            <div className="setting-item" style={{ padding: '10px 14px', borderTop: '1px solid var(--border-color)' }}>
              <div className="flex items-center gap-3 min-w-0">
                <div className="w-8 h-8 rounded flex items-center justify-center flex-shrink-0" style={{ background: 'var(--bg-row-hover)' }}>
                  <Sparkles className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div className="min-w-0">
                  <p className="setting-label">{uiText("液态玻璃")}</p>
                  <p className="setting-desc">{uiText("半透明玻璃质感，可与浅色、深色主题搭配")}</p>
                </div>
              </div>
              <Switch
                checked={settings.glassEnabled}
                onChange={(next) => updateSetting('glassEnabled', next)}
                title={uiText("液态玻璃")}
              />
            </div>
            <div className="setting-item" style={{ padding: '10px 14px', borderTop: '1px solid var(--border-color)' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <AppWindow className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div>
                  <p className="setting-label">{uiText("字体大小")}</p>
                  <p className="setting-desc">{uiText("调整应用内文字大小，范围")} {MIN_FONT_SIZE_PX}-{MAX_FONT_SIZE_PX}{uiText("px。")}</p>
                </div>
              </div>
              <div className="flex items-center gap-2 flex-shrink-0">
                <FilterSelect
                  className="w-[110px]"
                  value={customFontSizeMode ? CUSTOM_FONT_SIZE_VALUE : String(settings.fontSizePx)}
                  onChange={handleFontSizeSelect}
                  options={[
                    ...FONT_SIZE_PRESETS.map(preset => ({
                      value: String(preset.value),
                      label: `${preset.label} ${preset.value}`,
                    })),
                    { value: CUSTOM_FONT_SIZE_VALUE, label: uiText("自定义") },
                  ]}
                />
                {/* 只有选了「自定义」才允许逐像素编辑，避免预设与输入框同时抢焦点 */}
                {customFontSizeMode && (
                  <input
                    type="number"
                    min={MIN_FONT_SIZE_PX}
                    max={MAX_FONT_SIZE_PX}
                    value={customFontSizeDraft}
                    onChange={(e) => setCustomFontSizeDraft(e.target.value)}
                    onBlur={commitCustomFontSize}
                    onKeyDown={(e) => { if (e.key === 'Enter') commitCustomFontSize(); }}
                    className="h-8 w-16 rounded-md border px-2 text-[12px] outline-none"
                    style={{
                      borderColor: 'var(--border-color)',
                      background: 'var(--bg-input)',
                      color: 'var(--text-primary)',
                    }}
                    title={uiText("自定义字号（{0}-{1}px）", MIN_FONT_SIZE_PX, MAX_FONT_SIZE_PX)}
                  />
                )}
              </div>
            </div>
          </div>
        </section>

        {/* migration settings */}
        <section>
          <SectionHeader label={uiText("迁移设置")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)' }}>
            {/* 默认应用迁移目录 */}
            <button onClick={handleSelectAppTargetPath}
              className="setting-item setting-item-clickable w-full text-left"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)', cursor: 'pointer' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <FolderCog className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div>
                  <p className="setting-label">{uiText("默认应用迁移目录")}</p>
                  <p className="setting-desc">
                    {settings.defaultAppTargetPath
                      ? settings.defaultAppTargetPath.startsWith('C:') || settings.defaultAppTargetPath.startsWith('c:')
                        ? uiText("⚠ 请选择 C 盘以外的目录")
                        : settings.defaultAppTargetPath
                      : uiText("未设置，迁移时将提示选择目录")}
                  </p>
                </div>
              </div>
              <ChevronRight className="w-3.5 h-3.5 flex-shrink-0" style={{ color: 'var(--text-tertiary)' }} />
            </button>
            {/* 默认数据迁移目录 */}
            <button onClick={handleSelectDataTargetPath}
              className="setting-item setting-item-clickable w-full text-left"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)', cursor: 'pointer' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <FolderArchive className="w-4 h-4" style={{ color: 'var(--color-warning)' }} />
                </div>
                <div>
                  <p className="setting-label">{uiText("默认数据迁移目录")}</p>
                  <p className="setting-desc">
                    {settings.defaultDataTargetPath
                      ? settings.defaultDataTargetPath.startsWith('C:') || settings.defaultDataTargetPath.startsWith('c:')
                        ? uiText("⚠ 请选择 C 盘以外的目录")
                        : settings.defaultDataTargetPath
                      : uiText("未设置，迁移时将提示选择目录")}
                  </p>
                </div>
              </div>
              <ChevronRight className="w-3.5 h-3.5 flex-shrink-0" style={{ color: 'var(--text-tertiary)' }} />
            </button>
            <div className="setting-item" style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)' }}>
              <div className="flex items-center gap-3 min-w-0">
                <div className="w-8 h-8 rounded flex items-center justify-center flex-shrink-0" style={{ background: 'var(--bg-row-hover)' }}>
                  <Trash2 className="w-4 h-4" style={{ color: 'var(--text-secondary)' }} />
                </div>
                <div className="min-w-0">
                  <p className="setting-label">{uiText("删除文件移入回收站")}</p>
                  <p className="setting-desc">{uiText("关闭后直接彻底删除")}</p>
                </div>
              </div>
              <Toggle active={settings.useRecycleBin} onChange={() => updateSetting('useRecycleBin', !settings.useRecycleBin)} />
            </div>

            <div className="setting-item" style={{ padding: '10px 14px' }}>
              <div className="flex items-center gap-3 min-w-0">
                <div className="w-8 h-8 rounded flex items-center justify-center flex-shrink-0" style={{ background: 'var(--bg-row-hover)' }}>
                  <ShieldCheck className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div className="min-w-0">
                  <p className="setting-label">{uiText("迁移前检测文件占用")}</p>
                  <p className="setting-desc">{uiText("关闭后跳过逐文件检测，大目录迁移更快；占用问题会在复制阶段才发现")}</p>
                </div>
              </div>
              <Toggle active={!settings.skipLockCheck} onChange={() => updateSetting('skipLockCheck', !settings.skipLockCheck)} />
            </div>
          </div>
        </section>

        {/* data management */}
        <section>
          <SectionHeader label={uiText("数据管理")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)' }}>
            <div className="setting-item" style={{ padding: '10px 14px' }}>
              <div className="flex items-center gap-3 flex-1 min-w-0">
                <div className="w-8 h-8 rounded flex items-center justify-center flex-shrink-0" style={{ background: 'var(--bg-row-hover)' }}>
                  <Database className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div className="min-w-0 flex-1">
                  <p className="setting-label">{uiText("数据存储目录")}</p>
                  <p className="setting-desc">{isPortable === true ? uiText("便携版数据目录，随程序目录携带") : uiText("安装版数据目录")}</p>
                  {dataDir && <p className="text-[11px] truncate font-mono" style={{ color: 'var(--text-tertiary)' }} title={dataDir}>{dataDir}</p>}
                </div>
              </div>
              <div className="flex items-center gap-1.5 flex-shrink-0">
                <button onClick={handleChangeDataDir} disabled={dataDirLoading} className="btn h-7 text-[11px]">
                  {dataDirLoading ? <Loader2 className="w-3 h-3 animate-spin" /> : <FolderCog className="w-3 h-3" />}
                  {dataDirLoading ? uiText("迁移中") : uiText("更改")}
                </button>
                <button onClick={handleOpenDataDir} className="btn h-7 text-[11px]">
                  <FolderArchive className="w-3 h-3" />
                  {uiText("前往")}
                </button>
              </div>
            </div>

            {/* 配置文件：位置隐蔽且容易被误删，单独提供打开入口（后端只给路径，文案在前端） */}
            {configFiles.map((entry) => {
              const copy = CONFIG_FILE_COPY[entry.id] ?? { label: entry.id, description: '', missingDescription: uiText("尚未生成") };
              return (
                <div
                  key={entry.id}
                  className="setting-item"
                  style={{ padding: '10px 14px', borderTop: '1px solid var(--border-color)' }}
                >
                  <div className="flex items-center gap-3 flex-1 min-w-0">
                    <div className="w-8 h-8 rounded flex items-center justify-center flex-shrink-0" style={{ background: 'var(--bg-row-hover)' }}>
                      <FileCog className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                    </div>
                    <div className="min-w-0 flex-1">
                      <p className="setting-label">{copy.label}</p>
                      <p className="setting-desc">{entry.exists ? copy.description : copy.missingDescription}</p>
                      <p className="text-[11px] truncate font-mono" style={{ color: 'var(--text-tertiary)' }} title={entry.path}>
                        {entry.path}
                      </p>
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5 flex-shrink-0">
                    <button onClick={() => handleOpenConfigFile(entry)} className="btn h-7 text-[11px]">
                      <FolderArchive className="w-3 h-3" />
                      {uiText("打开所在目录")}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </section>

        {/* other settings */}
        <section>
          <SectionHeader label={uiText("其他设置")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)' }}>
            <div className="setting-item" style={{ padding: '10px 14px' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <Activity className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div>
                  <p className="setting-label">{uiText("显示扫描耗时")}</p>
                  <p className="setting-desc">{uiText("开启后在应用管理页右上角显示加载耗时，反馈问题时可截图排查。")}</p>
                </div>
              </div>
              <Toggle active={settings.showScanDebug} onChange={() => updateSetting('showScanDebug', !settings.showScanDebug)} />
            </div>
          </div>
        </section>

        {/* maintenance */}
        <section>
          <SectionHeader label={uiText("存储维护")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)' }}>
            {/* 自动备份：数据目录被误删时的兜底；动作按钮统一放在右侧，信息按行堆叠在左侧 */}
            <div className="setting-item" style={{ padding: '10px 14px' }}>
              <div className="flex items-start gap-3 flex-1 min-w-0">
                <div className="w-8 h-8 rounded flex items-center justify-center flex-shrink-0" style={{ background: 'var(--bg-row-hover)' }}>
                  <DatabaseBackup className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div className="min-w-0 flex-1">
                  <p className="setting-label">{uiText("迁移记录备份")}</p>
                  {/* 只备份记录、不备份应用文件：复制应用数据与「释放空间」的定位正好相反 */}
                  <p className="setting-desc">
                    {settings.autoBackupEnabled
                      ? uiText("只备份迁移记录（不含应用文件），存在数据目录之外，数据目录被误删时可一键导回。默认与应用数据在同一块磁盘，建议定期复制到其他磁盘。")
                      : uiText("已关闭：仅在手动点击「立即备份」时备份记录。")}
                  </p>
                  {backupInfo?.exists && (
                    <p className="text-[11px] truncate" style={{ color: 'var(--text-tertiary)' }}>
                      {backupInfo.history_count} {uiText("条记录 · 最近备份")}{' '}
                      {backupInfo.saved_at > 0 ? new Date(backupInfo.saved_at).toLocaleString(uiLocale()) : uiText("未知")}
                    </p>
                  )}
                  {backupInfo && (
                    <p className="text-[11px] truncate font-mono" style={{ color: 'var(--text-tertiary)' }} title={backupInfo.path}>
                      {backupInfo.path}
                    </p>
                  )}
                </div>
              </div>
              <div className="flex items-center gap-1.5 flex-shrink-0">
                <button onClick={handleBackupNow} disabled={backupRunning} className="btn h-7 text-[11px]">
                  {backupRunning ? <Loader2 className="w-3 h-3 animate-spin" /> : <DatabaseBackup className="w-3 h-3" />}
                  {backupRunning ? uiText("备份中...") : uiText("立即备份")}
                </button>
                <button onClick={handleOpenBackupDir} className="btn h-7 text-[11px]" title={uiText("打开备份目录")}>
                  <FolderArchive className="w-3 h-3" />
                  {uiText("前往")}
                </button>
                <button
                  onClick={handleToggleAutoBackup}
                  className="btn h-7 text-[11px]"
                  title={settings.autoBackupEnabled ? uiText("关闭后不再自动备份") : uiText("开启自动备份")}
                >
                  {settings.autoBackupEnabled ? uiText("关闭自动备份") : uiText("开启自动备份")}
                </button>
              </div>
            </div>

            <div className="flex items-start gap-3" style={{ padding: '10px 14px', borderTop: '1px solid var(--border-color)' }}>
              <div className="w-8 h-8 rounded flex items-center justify-center flex-shrink-0" style={{ background: 'var(--color-danger-light)' }}>
                <Trash2 className="w-4 h-4" style={{ color: 'var(--color-danger)' }} />
              </div>
              <div className="flex-1 min-w-0">
                <p className="setting-label">{uiText("清理无效记录")}</p>
                <p className="setting-desc" style={{ marginBottom: '12px' }}>
                  {uiText("扫描并清理目标丢失、链接断裂或已消失的无效记录。先预览，再确认清理。")}
                </p>

                <button onClick={handlePreviewGhostLinks} disabled={ghostScanning} className="btn h-7 text-[12px]">
                  {ghostScanning ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Trash2 className="w-3.5 h-3.5" />}
                  {ghostScanning ? uiText("扫描中...") : uiText("扫描幽灵链接")}
                </button>

                {ghostPreview && ghostPreview.entries.length > 0 && (
                  <div className="mt-3">
                    <div className="rounded border p-3 mb-3 text-[11px]" style={{ borderColor: 'var(--border-color-strong)', maxHeight: '200px', overflowY: 'auto' }}>
                      <p className="font-medium mb-2" style={{ color: 'var(--color-warning)' }}>
                        {uiText("发现")} {ghostPreview.entries.length} {uiText("条幽灵链接（")}{formatSize(ghostPreview.total_size)}{uiText("）")}
                      </p>
                      {ghostPreview.entries.map(e => (
                        <div key={e.record_id} className="py-1 border-b last:border-0" style={{ borderColor: 'var(--border-color)' }}>
                          <div className="flex items-center gap-2">
                            <span style={{ color: 'var(--text-primary)' }}>{e.app_name}</span>
                            <span className="badge text-[10px]" style={{
                              background: e.damage_type === 'target_missing'
                                ? 'var(--color-danger-light)'
                                : 'var(--color-warning-light)',
                              color: e.damage_type === 'target_missing'
                                ? 'var(--color-danger)'
                                : 'var(--color-warning)',
                            }}>
                              {e.damage_type === 'target_missing' && uiText("目标丢失")}
                              {e.damage_type === 'junction_broken' && uiText("链接断裂")}
                              {e.damage_type === 'original_missing' && uiText("源路径消失")}
                            </span>
                          </div>
                          <p className="text-[10px] mt-0.5" style={{ color: 'var(--text-tertiary)' }}>
                            {e.damage_type === 'target_missing'
                              ? uiText("目标: {0}", e.target_path)
                              : e.damage_type === 'junction_broken'
                              ? uiText("原路径不再是链接: {0}", e.original_path)
                              : uiText("原链接已消失: {0}", e.original_path)
                            }
                          </p>
                        </div>
                      ))}
                    </div>
                    <div className="flex items-center gap-2">
                      <button onClick={handleCleanGhostLinks} disabled={cleaning} className="btn btn-danger h-7 text-[11px]">
                        {cleaning ? <Loader2 className="w-3 h-3 animate-spin" /> : <Trash2 className="w-3 h-3" />}
                        {cleaning ? uiText("清理中...") : uiText("确认清理")}
                      </button>
                      <button onClick={() => setGhostPreview(null)} disabled={cleaning} className="btn btn-ghost h-7 text-[11px]">{uiText("取消")}</button>
                    </div>
                  </div>
                )}

                {cleanResult && (
                  <div className="rounded p-2 text-[11px]" style={{
                    background: cleanResult.cleaned_count > 0 ? 'var(--color-success-light)' : 'var(--bg-row-hover)',
                    color: cleanResult.cleaned_count > 0 ? 'var(--color-success)' : 'var(--text-tertiary)',
                  }}>
                    {cleanResult.cleaned_count > 0
                      ? uiText("已清理 {0} 条记录（{1}）\n", cleanResult.cleaned_count, formatSize(cleanResult.cleaned_size))
                      : uiText("未发现无效记录")}
                    {cleanResult.errors.length > 0 && (
                      <div style={{ color: 'var(--color-danger)', marginTop: '4px', whiteSpace: 'pre-line' }}>
                        {cleanResult.errors.map((err, i) => <div key={i}>{err}</div>)}
                      </div>
                    )}
                  </div>
                )}

                {/* export/import */}
                <div className="mt-3 pt-3" style={{ borderTop: '1px solid var(--border-color)' }}>
                  <p className="text-[11px] mb-2" style={{ color: 'var(--text-tertiary)' }}>{uiText("导入/导出历史记录")}</p>
                  <div className="flex items-center gap-2">
                    <button onClick={async () => {
                      try {
                        const sel = await open({ directory: true, multiple: false, title: uiText("选择导出目录") });
                        if (!sel || typeof sel !== 'string') return;
                        await invoke('export_history', { destPath: `${sel}\\migration_history.json` });
                        showToast(uiText("历史记录已导出"), 'success');
                      } catch (e) { showToast(uiText("导出失败: {0}", e), 'error'); }
                    }} className="btn h-7 text-[11px]">
                      <Database className="w-3 h-3" />{uiText("导出")}
                    </button>
                    <button onClick={async () => {
                      try {
                        const sel = await open({ multiple: false, title: uiText("选择历史记录文件"), filters: [{ name: 'JSON', extensions: ['json'] }] });
                        if (!sel || typeof sel !== 'string') return;
                        const added = await invoke<number>('import_history', { srcPath: sel });
                        showToast(uiText("已导入 {0} 条新记录", added), 'success'); await loadStats();
                      } catch (e) { showToast(uiText("导入失败: {0}", e), 'error'); }
                    }} className="btn h-7 text-[11px]">
                      <Database className="w-3 h-3" />{uiText("导入")}
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* 更新 */}
        <section>
          <SectionHeader label={uiText("更新")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)', padding: '10px 14px' }}>
            <div className="flex items-center gap-3">
              <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                <RefreshCw className={`w-4 h-4 ${updateStatus === 'checking' || updateStatus === 'downloading' ? 'animate-spin' : ''}`}
                  style={{ color: updateStatus === 'available' ? 'var(--color-primary)' : 'var(--text-secondary)' }} />
              </div>
              <div className="flex-1 min-w-0">
                <p className="setting-label">
                  {isPortable === true ? uiText("便携版更新") : isPortable === null ? uiText("准备更新服务...") : updateStatus === 'idle' && uiText("检查更新")}
                  {updateStatus === 'checking' && uiText("检测中...")}
                  {updateStatus === 'up-to-date' && uiText("已是最新版本")}
                  {updateStatus === 'available' && updateInfo && uiText("发现新版本 v{0}", updateInfo.version)}
                  {updateStatus === 'downloading' && uiText("正在下载 {0}%", downloadProgress)}
                  {updateStatus === 'installing' && uiText("安装中...")}
                  {updateStatus === 'error' && uiText("更新失败")}
                </p>
                <p className="setting-desc">
                  {isPortable === true
                    ? uiText("便携版不自动更新，请手动下载最新版本")
                    : isPortable === null
                      ? uiText("正在确认当前发行模式")
                    : <>{uiText("当前版本：v")}{appVersion}{updateStatus === 'available' && updateInfo?.notes && ` — ${updateInfo.notes}`}</>}
                </p>
              </div>
              <div className="flex items-center gap-1.5 flex-shrink-0">
                {isPortable === true ? (
                  <button
                    onClick={() => { openUrl(PORTABLE_UPDATE_URL).catch(() => undefined); }}
                    className="btn btn-primary h-7 text-[11px]"
                  >
                    {uiText("打开下载页")}
                  </button>
                ) : isPortable === null ? (
                  <button disabled className="btn h-7 text-[11px]">{uiText("准备中...")}</button>
                ) : updateStatus === 'idle' || updateStatus === 'error' || updateStatus === 'up-to-date' ? (
                  <button onClick={() => checkForUpdate()}
                    className="btn h-7 text-[11px]">
                    <RefreshCw className="w-3 h-3" />
                    {updateStatus === 'up-to-date' ? uiText("重新检测") : uiText("检测更新")}
                  </button>
                ) : updateStatus === 'available' ? (
                  <button onClick={() => downloadAndInstall()} className="btn btn-primary h-7 text-[11px]">
                    <RefreshCw className="w-3 h-3" />
                    {uiText("立即更新")}
                  </button>
                ) : null}
              </div>
            </div>
          </div>
        </section>

        {/* help */}
        <section>
          <SectionHeader label={uiText("帮助")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)' }}>
            <button onClick={() => setManualOpen(true)}
              className="setting-item setting-item-clickable w-full text-left"
              style={{ padding: '10px 14px', cursor: 'pointer' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--color-primary-light)' }}>
                  <BookOpen className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div>
                  <p className="setting-label">{uiText("用户手册")}</p>
                  <p className="setting-desc">{uiText("了解功能原理、软链接机制及使用协议")}</p>
                </div>
              </div>
              <ChevronRight className="w-3.5 h-3.5" style={{ color: 'var(--text-tertiary)' }} />
            </button>
          </div>
        </section>

        {/* about */}
        <section>
          <SectionHeader label={uiText("关于")} />
          <div className="rounded border glass-card" style={{ borderColor: 'var(--border-color)' }}>
            {/* Viap 官网 — 整行可点，右侧保留版本号并补一个外链图标，与下方 GitHub / 更新日志一致 */}
            {/* WebView 里 <a target="_blank"> 不会打开任何东西，外链一律走 opener 插件（见 ProjectPromoModal 同款修复） */}
            <button onClick={() => { openUrl('https://viap.evan666.cc/').catch(() => undefined); }}
              title={uiText("前往 Viap 官网")}
              className="setting-item no-underline w-full cursor-pointer border-none bg-transparent text-left"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)', cursor: 'pointer', fontFamily: 'inherit' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center overflow-hidden">
                  <img src={AppIconSvg} alt="" className="w-8 h-8" />
                </div>
                <div>
                  <p className="setting-label">{APP_INFO.name}</p>
                  <p className="setting-desc">{APP_INFO.description}</p>
                </div>
              </div>
              <div className="flex items-center gap-1.5 flex-shrink-0">
                <span className="badge badge-primary">v{appVersion}</span>
                <ExternalLink className="w-3 h-3" style={{ color: 'var(--text-tertiary)' }} />
              </div>
            </button>
            {/* GitHub */}
            <button onClick={() => { openUrl('https://github.com/Chunyu33/viap').catch(() => undefined); }}
              className="setting-item no-underline w-full cursor-pointer border-none bg-transparent text-left"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)', cursor: 'pointer', fontFamily: 'inherit' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <Github className="w-4 h-4" style={{ color: 'var(--text-tertiary)' }} />
                </div>
                <span className="text-[12px]" style={{ color: 'var(--text-primary)' }}>GitHub</span>
              </div>
              <div className="flex items-center gap-1.5">
                <span className="text-[12px]" style={{ color: 'var(--text-tertiary)' }}>Chunyu33</span>
                <ExternalLink className="w-3 h-3" style={{ color: 'var(--text-tertiary)' }} />
              </div>
            </button>
            {/* 更新日志 */}
            <button onClick={() => { openUrl('https://github.com/Chunyu33/viap/blob/main/CHANGELOG.md').catch(() => undefined); }}
              className="setting-item no-underline w-full cursor-pointer border-none bg-transparent text-left"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)', cursor: 'pointer', fontFamily: 'inherit' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <BookOpen className="w-4 h-4" style={{ color: 'var(--text-tertiary)' }} />
                </div>
                <span className="text-[12px]" style={{ color: 'var(--text-primary)' }}>{uiText("更新日志")}</span>
              </div>
              <div className="flex items-center gap-1.5">
                <span className="text-[12px]" style={{ color: 'var(--text-tertiary)' }}>CHANGELOG.md</span>
                <ExternalLink className="w-3 h-3" style={{ color: 'var(--text-tertiary)' }} />
              </div>
            </button>
            {/* B站/抖音同名 */}
            <div className="setting-item"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <Video className="w-4 h-4" style={{ color: 'var(--text-tertiary)' }} />
                </div>
                <span className="text-[12px]" style={{ color: 'var(--text-primary)' }}>{uiText("B站/抖音同名")}</span>
              </div>
              <button
                onClick={() => handleCopy('Evan的像素空间', 'bilibili')}
                className="flex items-center gap-1.5 text-[12px] transition-colors cursor-pointer border-none bg-transparent"
                style={{ color: copiedLabel === 'bilibili' ? 'var(--color-primary)' : 'var(--text-tertiary)' }}
              >
                <span>Evan的像素空间</span>
                {copiedLabel === 'bilibili'
                  ? <Check className="w-3 h-3" style={{ color: 'var(--color-primary)' }} />
                  : <Copy className="w-3 h-3" />
                }
              </button>
            </div>
            {/* QQ交流群 */}
            <div className="setting-item"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <Users className="w-4 h-4" style={{ color: 'var(--text-tertiary)' }} />
                </div>
                <span className="text-[12px]" style={{ color: 'var(--text-primary)' }}>{uiText("QQ交流群")}</span>
              </div>
              <button
                onClick={() => handleCopy('834582563', 'qq')}
                className="flex items-center gap-1.5 text-[12px] transition-colors cursor-pointer border-none bg-transparent"
                style={{ color: copiedLabel === 'qq' ? 'var(--color-primary)' : 'var(--text-tertiary)' }}
              >
                <span>834582563</span>
                {copiedLabel === 'qq'
                  ? <Check className="w-3 h-3" style={{ color: 'var(--color-primary)' }} />
                  : <Copy className="w-3 h-3" />
                }
              </button>
            </div>
            {/* 问题反馈 */}
            <button onClick={() => setFeedbackModalOpen(true)}
              className="setting-item setting-item-clickable w-full text-left"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)', cursor: 'pointer' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--bg-row-hover)' }}>
                  <MessageSquare className="w-4 h-4" style={{ color: 'var(--text-tertiary)' }} />
                </div>
                <span className="text-[12px]" style={{ color: 'var(--text-primary)' }}>{uiText("反馈/建议")}</span>
              </div>
              <ChevronRight className="w-3.5 h-3.5" style={{ color: 'var(--text-tertiary)' }} />
            </button>
            {/* 更多实用工具 */}
            <button
              onClick={() => setPromoModalOpen(true)}
              className="setting-item setting-item-clickable w-full text-left"
              style={{ padding: '10px 14px', borderBottom: '1px solid var(--border-color)', cursor: 'pointer' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--color-primary-light)' }}>
                  <Rocket className="w-4 h-4" style={{ color: 'var(--color-primary)' }} />
                </div>
                <div>
                  <p className="setting-label">{uiText("更多实用工具")}</p>
                  <p className="setting-desc">{uiText("LightC × BinlockX — Windows 本地痛点一站式解决方案")}</p>
                </div>
              </div>
              <ChevronRight className="w-3.5 h-3.5" style={{ color: 'var(--text-tertiary)' }} />
            </button>
            {/* 支持作者 */}
            <button
              onClick={() => setDonateModalOpen(true)}
              className="setting-item setting-item-clickable w-full text-left"
              style={{ padding: '10px 14px', cursor: 'pointer' }}>
              <div className="flex items-center gap-3">
                <div className="w-8 h-8 rounded flex items-center justify-center" style={{ background: 'var(--color-danger-light)' }}>
                  <Heart className="w-4 h-4" style={{ color: 'var(--color-danger)' }} />
                </div>
                <div>
                  <p className="setting-label">{uiText("支持作者")}</p>
                  <p className="setting-desc">{uiText("如果 Viap 帮到了你，欢迎请我喝杯咖啡")}</p>
                </div>
              </div>
              <ChevronRight className="w-3.5 h-3.5" style={{ color: 'var(--text-tertiary)' }} />
            </button>
          </div>
        </section>

        {/* copyright */}
        <div className="text-center py-3 text-[11px]" style={{ color: 'var(--text-tertiary)' }}>
          &copy; {currentYear} {APP_INFO.name} · All Right reserved.
        </div>
      </div>

      <UserManual isOpen={manualOpen} onClose={() => setManualOpen(false)} />
      <ProjectPromoModal isOpen={promoModalOpen} onClose={() => setPromoModalOpen(false)} />
      <DonateModal isOpen={donateModalOpen} onClose={() => setDonateModalOpen(false)} />
      <FeedbackModal
        isOpen={feedbackModalOpen}
        onClose={() => setFeedbackModalOpen(false)}
        email={APP_INFO.email}
        copiedLabel={copiedLabel}
        onCopy={handleCopy}
      />
      {/* 语言只在启动时决定：切换后询问是否立即重启，避免用户等「下次打开」才见效 */}
      <Modal isOpen={showLanguageRestartModal} onClose={() => setShowLanguageRestartModal(false)} title={uiText("重启以应用新语言")} width={420}>
        {/* 正文用主文字色——setting-desc 的三级色是行内提示用的，在弹窗里两套主题都偏淡 */}
        <p className="text-sm font-medium" style={{ color: 'var(--text-primary)', margin: 0 }}>{uiText("语言偏好已保存，重启 Viap 后界面将切换为新语言。要现在重启吗？")}</p>
        <div className="flex justify-end gap-2" style={{ marginTop: 16 }}>
          <button className="btn" onClick={() => setShowLanguageRestartModal(false)}>{uiText("稍后")}</button>
          <button className="btn btn-primary" onClick={() => { void relaunch(); }}>{uiText("立即重启")}</button>
        </div>
      </Modal>
      {/* Toast 根据通知类型自动选择停留时间，错误提示默认更久。 */}
      <Toast message={toast.message} type={toast.type} visible={toast.visible} duration={toast.duration} onClose={hideToast} />
    </div>
  );
}
