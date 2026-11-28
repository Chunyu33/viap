import React from "react";
import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { setUiLanguage, uiLocale, type AppLanguage } from "./i18n";
import "./index.css";
import { applyFontSize } from "./utils/fontSize";
import { bootstrapUserSettings } from "./utils/userSettings";
import { applyGlass } from "./utils/glassEffect";
import { startWindowSizeTracking } from "./utils/windowState";

// Tauri 是桌面应用，不需要浏览器默认右键菜单，统一禁用避免露出 WebView 调试感。
document.addEventListener("contextmenu", (event) => {
  event.preventDefault();
});

async function bootstrapApplication() {
  // 先初始化便携版数据目录和旧安装版导入，再挂载页面避免读取到错误配置。
  const storage = await invoke<{ imported_legacy_data: boolean }>('initialize_storage')
    .catch(() => null);
  if (storage?.imported_legacy_data) {
    try {
      // 设置页可能稍后才挂载，用 sessionStorage 把一次性导入结果交给它展示。
      sessionStorage.setItem('viap_storage_imported', '1');
    } catch {
      // WebView 会话存储不可用时不影响数据导入本身。
    }
  }
  const settings = await bootstrapUserSettings();
  const language = await invoke<AppLanguage>('get_app_language').catch(() => settings.language ?? uiLocale());
  setUiLanguage(language);
  // Module-level menu and warning labels must be initialized in the selected language.
  const { default: App } = await import('./App');
  applyFontSize(settings.fontSizePx);
  // 在首帧渲染前应用玻璃外观，避免先按普通外观绘制一帧再切换产生的闪烁
  applyGlass(settings.glassEnabled);
  // 窗口尺寸由后端在显示前恢复，这里只负责在用户拖动后防抖回写
  void startWindowSizeTracking();
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <App />
    </React.StrictMode>,
  );
}

void bootstrapApplication();
