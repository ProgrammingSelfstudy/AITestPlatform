// 当前项目：记在本机浏览器里，右上角切换。没选过就用 hafa（平台原来唯一的项目）。
// 切换后整个页面区域重新挂载（App 里按项目做 key），各页面在渲染时读 currentProject()。
export const DEFAULT_PROJECT = "hafa";
const KEY = "platform.project";
export const PROJECT_EVENT = "platform-project-change";

export function currentProject(): string {
  try {
    const v = window.localStorage.getItem(KEY)?.trim();
    return v || DEFAULT_PROJECT;
  } catch {
    return DEFAULT_PROJECT;
  }
}

export function setCurrentProject(name: string): void {
  try {
    window.localStorage.setItem(KEY, name);
  } catch {
    /* 存不了就只在本次页面里生效 */
  }
  window.dispatchEvent(new Event(PROJECT_EVENT));
}
