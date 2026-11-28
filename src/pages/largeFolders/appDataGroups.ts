import { uiText } from '../../i18n';
import type { LargeFolder } from '../../types';
import type { AppDataGroup, AppDataGroupId } from './types';

const GROUP_DEFINITIONS: Array<Pick<AppDataGroup, 'id' | 'title'>> = [
  { id: 'social', title: uiText("社交软件") },
  { id: 'browser', title: uiText("浏览器与缓存") },
  { id: 'developer', title: uiText("开发环境") },
  { id: 'creative', title: uiText("创意设计") },
  { id: 'ai', title: uiText("AI 工具") },
  { id: 'other', title: uiText("其他应用数据") },
];

/** 只维护模板 ID 与分类的映射，避免显示名称变化导致分类失效。 */
const GROUP_ID_BY_FOLDER_ID: Record<string, AppDataGroupId> = {
  wechat: 'social',
  wxwork: 'social',
  qq: 'social',
  dingtalk: 'social',
  feishu: 'social',
  telegram: 'social',
  chrome_cache: 'browser',
  edge_cache: 'browser',
  vscode_extensions: 'developer',
  vscode_user_data: 'developer',
  cursor_appdata: 'developer',
  cursor_extensions: 'developer',
  npm_global: 'developer',
  npm_cache: 'developer',
  yarn_cache: 'developer',
  gradle_cache: 'developer',
  maven_repository: 'developer',
  cargo_home: 'developer',
  rustup_home: 'developer',
  pip_cache: 'developer',
  uv_cache: 'developer',
  nuget_packages: 'developer',
  docker_data: 'developer',
  dotnet_data: 'developer',
  adobe_appdata: 'creative',
  adobe_localdata: 'creative',
  jianying_appdata: 'creative',
  jianying_localdata: 'creative',
  claude_code: 'ai',
  codex_data: 'ai',
  devin_data: 'ai',
  ollama_data: 'ai',
  comfyui_data: 'ai',
  gemini_data: 'ai',
  workbuddy_data: 'ai',
  dsh_data: 'ai',
  kimi_code: 'ai',
  kimi_code_app: 'ai',
  kimi_desktop: 'ai',
  kimi_work: 'ai',
  opencode_data: 'ai',
  openai_desktop: 'ai',
  yuanbao_data: 'ai',
  zcode_data: 'ai',
  cherry_studio: 'ai',
  chatbox_data: 'ai',
  jan_data: 'ai',
  anythingllm_data: 'ai',
  dify_data: 'ai',
  lmstudio_models: 'ai',
  lmstudio_cache: 'ai',
  hf_cache: 'ai',
  modelscope_cache: 'ai',
  dsh_desktop_app: 'ai',
  codebuddy_local: 'ai',
  codeium_local: 'ai',
  continue_local: 'ai',
  kimi_webbridge: 'ai',
  devin_shared: 'ai',
  agent_browser_cache: 'ai',
};

/** 按条目 ID 反查所在分组的标题：内置条目被重复添加时，提示需要告诉用户去哪个分组找它。 */
export function appDataGroupTitle(folderId: string): string | null {
  const groupId = GROUP_ID_BY_FOLDER_ID[folderId];
  if (!groupId) return null;
  return GROUP_DEFINITIONS.find((definition) => definition.id === groupId)?.title ?? null;
}

/** 按 ID 一次性建索引，避免每个分类重复遍历完整列表。 */
export function groupAppDataFolders(folders: LargeFolder[]): AppDataGroup[] {
  const foldersByGroup = new Map<AppDataGroupId, LargeFolder[]>();
  for (const folder of folders) {
    const groupId = GROUP_ID_BY_FOLDER_ID[folder.id] ?? 'other';
    const groupFolders = foldersByGroup.get(groupId);
    if (groupFolders) {
      groupFolders.push(folder);
    } else {
      foldersByGroup.set(groupId, [folder]);
    }
  }

  return GROUP_DEFINITIONS
    .map((definition) => ({ ...definition, folders: foldersByGroup.get(definition.id) ?? [] }))
    .filter((group) => group.folders.length > 0);
}
