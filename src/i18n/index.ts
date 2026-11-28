import englishMessages from './en.json';

export type AppLanguage = 'en' | 'zh-CN';
let language: AppLanguage = navigator.language.toLowerCase().startsWith('zh') ? 'zh-CN' : 'en';

export function setUiLanguage(value: AppLanguage) {
  language = value;
  document.documentElement.lang = value;
}

export function uiLocale(): AppLanguage {
  return language;
}

export function uiText(message: keyof typeof englishMessages, ...values: unknown[]): string {
  const text = language === 'en' ? englishMessages[message] : message;
  return values.length ? text.replace(/\{(\d+)\}/g, (_, index: string) => String(values[Number(index)])) : text;
}
