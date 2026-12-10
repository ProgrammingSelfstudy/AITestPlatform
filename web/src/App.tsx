import { Button, ConfigProvider, Empty, theme } from "antd";
import zhCN from "antd/locale/zh_CN";
import { useEffect, useState } from "react";
import AccountMenu from "./AccountMenu";
import ProjectSwitcher from "./ProjectSwitcher";
import ProjectsPage from "./ProjectsPage";
import { currentProject, PROJECT_EVENT } from "./project";
import LoginPage, { needsLogin, setViewOnly } from "./LoginPage";
import { sessionNames } from "./identity";
import NodesPage from "./NodesPage";
import ScriptsPage from "./ScriptsPage";
import RolesPage from "./RolesPage";
import ModulesPage from "./ModulesPage";
import { OpenAiPage } from "./OpenAiSettings";
import ConfigsPage from "./ConfigsPage";
import ConfigDetailPage from "./ConfigDetailPage";
import AccountsPage from "./AccountsPage";
import RecorderPage from "./RecorderPage";
import RecordedCasesPage from "./RecordedCasesPage";
import ModuleDetailPage from "./ModuleDetailPage";
import RunPage from "./RunPage";
import { TaskPage, TasksPage } from "./TasksPage";
import "./styles.css";
import "./configs.css";

type Mode = "light" | "dark";
type Route = { page: "nodes" | "tasks" | "scripts" | "roles" | "modules" | "configs" | "accounts" | "openai" | "projects" | "recorder" | "recorded" | "missing" } | { page: "task" | "run" | "module" | "config" | "account_identity"; id: string };

function readRoute(): Route {
  const hash = window.location.hash;
  if (!hash || hash === "#/nodes") return { page: "nodes" };
  if (hash === "#/tasks") return { page: "tasks" };
  if (hash === "#/scripts") return { page: "scripts" };
  if (hash === "#/modules") return { page: "modules" };
  if (hash === "#/recorder") return { page: "recorder" };
  if (hash === "#/recorded") return { page: "recorded" };
  if (hash === "#/configs") return { page: "configs" };
  if (hash === "#/configs/accounts") return { page: "accounts" };
  if (hash === "#/configs/openai") return { page: "openai" };
  if (hash === "#/configs/projects") return { page: "projects" };
  // 「#/roles」是挪进参数配置之前的地址，留着让旧书签能用
  if (hash === "#/configs/roles" || hash === "#/roles") return { page: "roles" };
  // 某个身份下的账号；「none」= 没选身份的账号
  const identityMatch = /^#\/configs\/accounts\/([A-Za-z0-9_-]+)$/.exec(hash);
  if (identityMatch) return { page: "account_identity", id: identityMatch[1] };
  // 旧的管理员入口已并进模块：项目级对话在模块列表页，模块自己的对话在模块详情的「管理员」标签页
  if (hash === "#/admin") return { page: "modules" };
  const configMatch = /^#\/configs\/([A-Za-z0-9_-]+)$/.exec(hash);
  if (configMatch) return { page: "config", id: configMatch[1] };
  const moduleMatch = /^#\/modules\/([a-z0-9-]+)$/i.exec(hash);
  if (moduleMatch) return { page: "module", id: moduleMatch[1] };
  const match = /^#\/(tasks|runs)\/([a-z0-9-]+)$/i.exec(hash);
  if (match) return { page: match[1] === "tasks" ? "task" : "run", id: match[2] };
  return { page: "missing" };
}

const THEME_KEY = "platform.theme";

// 主题偏好不是敏感信息，存本地；读写失败（隐私模式等）就退回跟随系统
function initialMode(): Mode {
  try {
    const saved = window.localStorage.getItem(THEME_KEY);
    if (saved === "light" || saved === "dark") return saved;
  } catch { /* 忽略 */ }
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

const BREADCRUMB: Record<Route["page"], string> = {
  nodes: "节点与设备",
  tasks: "测试任务",
  scripts: "脚本库",
  roles: "角色与模型",
  modules: "模块",
  configs: "参数配置",
  config: "配置详情",
  accounts: "账号",
  openai: "OpenAI 服务端角色",
  projects: "项目",
  recorder: "录制测试",
  recorded: "录制用例",
  account_identity: "用户类型下的账号",
  module: "模块详情",
  task: "任务详情",
  run: "运行详情",
  missing: "找不到这个页面",
};

export default function App() {
  const [mode, setMode] = useState<Mode>(initialMode);
  const dark = mode === "dark";

  useEffect(() => {
    document.documentElement.dataset.theme = mode;
    try { window.localStorage.setItem(THEME_KEY, mode); } catch { /* 忽略 */ }
  }, [mode]);

  return (
    <ConfigProvider
      locale={zhCN}
      theme={{
        algorithm: dark ? theme.darkAlgorithm : theme.defaultAlgorithm,
        token: {
          colorPrimary: dark ? "#3b82f6" : "#2563eb",
          borderRadius: 8,
          colorBgContainer: dark ? "#111114" : "#ffffff",
          colorBgElevated: dark ? "#18181b" : "#ffffff",
          colorBgLayout: dark ? "#09090b" : "#fafafa",
          colorBorder: dark ? "rgba(255, 255, 255, 0.10)" : "rgba(15, 23, 42, 0.10)",
          colorBorderSecondary: dark ? "rgba(255, 255, 255, 0.08)" : "rgba(15, 23, 42, 0.08)",
          colorText: dark ? "#fafafa" : "#09090b",
          colorTextSecondary: dark ? "#a1a1aa" : "#52525b",
          fontFamily: '-apple-system, BlinkMacSystemFont, "PingFang SC", "Hiragino Sans GB", "Inter", "Microsoft YaHei", sans-serif',
        },
        components: {
          Button: {
            primaryShadow: "none",
            defaultShadow: "none",
            defaultBg: dark ? "#111114" : "#ffffff",
            defaultBorderColor: dark ? "rgba(255, 255, 255, 0.10)" : "rgba(15, 23, 42, 0.10)",
          },
          Select: {
            optionSelectedBg: dark ? "rgba(59, 130, 246, 0.14)" : "rgba(37, 99, 235, 0.08)",
            optionSelectedColor: dark ? "#60a5fa" : "#2563eb",
            optionActiveBg: dark ? "#18181b" : "#f4f4f5",
          },
          Modal: {
            borderRadiusLG: 16,
            contentBg: dark ? "#111114" : "#ffffff",
            headerBg: dark ? "#111114" : "#ffffff",
          },
          Table: {
            headerBg: "transparent",
            headerSplitColor: "transparent",
            headerColor: dark ? "#8b8b94" : "#71717a",
            rowHoverBg: dark ? "#1c1c21" : "#f8fafc",
            borderColor: dark ? "rgba(255, 255, 255, 0.08)" : "rgba(15, 23, 42, 0.08)",
            cellPaddingBlock: 14,
            cellPaddingInline: 20,
          },
          Segmented: {
            trackBg: dark ? "#18181b" : "#f4f4f5",
            itemSelectedBg: dark ? "#111114" : "#ffffff",
          },
        },
      }}
    >
      <Shell mode={mode} onToggle={() => setMode(dark ? "light" : "dark")} />
    </ConfigProvider>
  );
}

function Shell({ mode, onToggle }: { mode: Mode; onToggle: () => void }) {
  const [route, setRoute] = useState(readRoute);
  // 右上角换了账号：当前页整个重新挂载，按新身份重读
  const [identityVersion, setIdentityVersion] = useState(0);
  // 只在打开页面和账号变化时判断要不要登录页
  const [loginRequired, setLoginRequired] = useState(needsLogin);
  const identityChanged = () => {
    // 退出了最后一个账号：回到登录页
    if (sessionNames().length === 0) setViewOnly(false);
    setLoginRequired(needsLogin());
    setIdentityVersion((v) => v + 1);
  };
  // 右上角切了项目：页面区域按项目重新挂载
  const [project, setProject] = useState(currentProject);
  useEffect(() => {
    const change = () => {
      setProject(currentProject());
      // 模块、任务、执行的详情属于原来的项目：切走后回到对应的列表页，不停在别的项目的详情上
      const current = readRoute();
      if (current.page === "module") window.location.hash = "#/modules";
      else if (current.page === "task" || current.page === "run") window.location.hash = "#/tasks";
    };
    window.addEventListener(PROJECT_EVENT, change);
    return () => window.removeEventListener(PROJECT_EVENT, change);
  }, []);
  useEffect(() => {
    const change = () => setRoute(readRoute());
    window.addEventListener("hashchange", change);
    return () => window.removeEventListener("hashchange", change);
  }, []);
  const nodes = route.page === "nodes";
  const scripts = route.page === "scripts";
  const modules = route.page === "modules" || route.page === "module";
  const configs = ["configs", "config", "accounts", "account_identity", "openai", "roles", "projects"].includes(route.page);
  const recorder = route.page === "recorder";
  const recorded = route.page === "recorded";
  const tasks = !nodes && !scripts && !modules && !configs && !recorder && !recorded && route.page !== "missing";

  if (loginRequired) return <LoginPage onDone={() => { setLoginRequired(false); setIdentityVersion((v) => v + 1); }} />;

  return (
    <div className="app-shell">
      <aside className="app-sidebar">
        <a className="app-brand" href="#/tasks">
          <span className="app-brand-mark" aria-hidden="true">AI</span>
          <span className="app-name">AI 测试平台</span>
        </a>
        <div className="app-nav-group">
          <div className="nav-label">核心工作台</div>
          <nav aria-label="主导航" className="app-nav">
            <a href="#/nodes" aria-current={nodes ? "page" : undefined}>
              <svg className="nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                <rect x="2" y="3" width="20" height="8" rx="2" />
                <rect x="2" y="13" width="20" height="8" rx="2" />
                <line x1="6" y1="7" x2="6.01" y2="7" />
                <line x1="6" y1="17" x2="6.01" y2="17" />
              </svg>
              <span>节点与设备</span>
            </a>
            <a href="#/modules" aria-current={modules ? "page" : undefined}>
              <svg className="nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                <rect x="3" y="3" width="7" height="7" rx="1" />
                <rect x="14" y="3" width="7" height="7" rx="1" />
                <rect x="3" y="14" width="7" height="7" rx="1" />
                <rect x="14" y="14" width="7" height="7" rx="1" />
              </svg>
              <span>模块</span>
            </a>
            <a href="#/tasks" aria-current={tasks ? "page" : undefined}>
              <svg className="nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                <path d="M9 11l3 3L22 4" />
                <path d="M21 12v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11" />
              </svg>
              <span>测试任务</span>
            </a>
            <a href="#/scripts" aria-current={scripts ? "page" : undefined}>
              <svg className="nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                <polyline points="16 18 22 12 16 6" />
                <polyline points="8 6 2 12 8 18" />
              </svg>
              <span>脚本库</span>
            </a>
            <a href="#/recorder" aria-current={recorder ? "page" : undefined}>
              <svg className="nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                <circle cx="12" cy="12" r="9" />
                <circle cx="12" cy="12" r="3" fill="currentColor" />
              </svg>
              <span>录制测试</span>
            </a>
            <a href="#/recorded" aria-current={recorded ? "page" : undefined}>
              <svg className="nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                <polygon points="6 4 20 12 6 20 6 4" />
              </svg>
              <span>录制用例</span>
            </a>
            <a href="#/configs" aria-current={configs ? "page" : undefined}>
              <svg className="nav-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                <line x1="4" y1="6" x2="20" y2="6" />
                <line x1="4" y1="12" x2="20" y2="12" />
                <line x1="4" y1="18" x2="20" y2="18" />
                <circle cx="9" cy="6" r="2" fill="currentColor" />
                <circle cx="15" cy="12" r="2" fill="currentColor" />
                <circle cx="8" cy="18" r="2" fill="currentColor" />
              </svg>
              <span>参数配置</span>
            </a>
          </nav>
        </div>
        <div className="sidebar-note">
          <div className="sidebar-note-title">执行隔离规则</div>
          <div>任务都在服务器这台电脑的节点上执行，凭据仅在节点运行时注入。</div>
        </div>
      </aside>
      <div className="app-body">
        <header className="app-topbar">
          <div className="breadcrumb" aria-label="当前位置">
            {route.page === "task" || route.page === "run" ? (
              <>
                <a href="#/tasks">测试任务</a>
                <span className="breadcrumb-sep" aria-hidden="true">/</span>
                <strong>
                  {route.page === "task" ? "任务" : "运行"}{" "}
                  <span className="mono">{route.id.slice(0, 8)}</span>
                </strong>
              </>
            ) : (
              <>
                <span>工作区</span>
                <span className="breadcrumb-sep" aria-hidden="true">/</span>
                <strong>{BREADCRUMB[route.page]}</strong>
              </>
            )}
          </div>
          <div className="topbar-actions">
            <ProjectSwitcher />
            <AccountMenu onChange={identityChanged} />
            <button type="button" className="theme-toggle" onClick={onToggle}>
              {mode === "dark" ? (
                <svg className="theme-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                  <circle cx="12" cy="12" r="4" />
                  <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
                </svg>
              ) : (
                <svg className="theme-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                  <path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" />
                </svg>
              )}
              <span>{mode === "dark" ? "浅色模式" : "深色模式"}</span>
            </button>
          </div>
        </header>
        <main className="app-main" key={`${identityVersion}:${project}`}>
          {route.page === "nodes" && <NodesPage />}
          {route.page === "tasks" && <TasksPage />}
          {route.page === "scripts" && <ScriptsPage />}
          {route.page === "recorder" && <RecorderPage />}
          {route.page === "recorded" && <RecordedCasesPage />}
          {route.page === "roles" && (
            <>
              <nav className="config-crumb" aria-label="配置层级">
                <a href="#/configs">参数配置</a>
                <span className="breadcrumb-sep" aria-hidden="true">/</span>
                <strong>角色与模型（roles）</strong>
              </nav>
              <RolesPage />
            </>
          )}
          {route.page === "modules" && <ModulesPage />}
          {route.page === "configs" && <ConfigsPage />}
          {route.page === "accounts" && <AccountsPage />}
          {route.page === "openai" && <OpenAiPage />}
          {route.page === "projects" && <ProjectsPage />}
          {route.page === "account_identity" && <AccountsPage identity={route.id} />}
          {route.page === "config" && <ConfigDetailPage key={route.id} code={route.id} />}
          {route.page === "module" && <ModuleDetailPage key={route.id} id={route.id} />}
          {route.page === "task" && <TaskPage key={route.id} id={route.id} />}
          {route.page === "run" && <RunPage key={route.id} id={route.id} />}
          {route.page === "missing" && (
            <div className="card empty-state">
              <Empty description="找不到这个页面" />
              <div className="missing-actions">
                <Button type="primary" href="#/tasks">返回任务列表</Button>
              </div>
            </div>
          )}
        </main>
      </div>
    </div>
  );
}
