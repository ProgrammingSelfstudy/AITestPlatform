import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { fetchModules } from "../src/api";
import ProjectSwitcher from "../src/ProjectSwitcher";
import { currentProject, PROJECT_EVENT, setCurrentProject } from "../src/project";

const fetchMock = vi.fn<typeof fetch>();
beforeEach(() => { window.localStorage.clear(); vi.stubGlobal("fetch", fetchMock); });
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); window.localStorage.clear(); });

test("没选过项目时用 hafa；切换后记在本机并广播", () => {
  expect(currentProject()).toBe("hafa");
  const heard = vi.fn();
  window.addEventListener(PROJECT_EVENT, heard);
  setCurrentProject("需求29");
  window.removeEventListener(PROJECT_EVENT, heard);
  expect(currentProject()).toBe("需求29");
  expect(heard).toHaveBeenCalledTimes(1);
});

test("各页面按当前项目请求：项目名进地址前要编码", async () => {
  setCurrentProject("需求29");
  fetchMock.mockImplementation(async () => Response.json([]));
  await fetchModules(currentProject());
  expect(String(fetchMock.mock.calls[0][0])).toBe(`/api/projects/${encodeURIComponent("需求29")}/modules`);
});

test("新建项目：提交到 /api/projects，成功后切到新项目", async () => {
  let created = false;
  fetchMock.mockImplementation(async (input, init) => {
    const url = String(input);
    if (url === "/api/projects" && init?.method === "POST") {
      expect(JSON.parse(String(init.body))).toEqual({ name: "需求29" });
      created = true;
      return new Response(null, { status: 201 });
    }
    return Response.json(created ? [{ name: "hafa", cases: 0 }, { name: "需求29", cases: 0 }] : [{ name: "hafa", cases: 0 }]);
  });
  const user = userEvent.setup();
  render(<ProjectSwitcher />);
  await user.click(screen.getByRole("combobox", { name: "当前项目" }));
  await user.click(await screen.findByText("＋ 新建项目"));
  const dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText("项目名"), " 需求29 ");
  await user.click(within(dialog).getByRole("button", { name: /新建并切换/ }));
  await waitFor(() => expect(currentProject()).toBe("需求29"));
});

test("新建失败（比如不是管理员）：显示服务端原因，不切换", async () => {
  fetchMock.mockImplementation(async (input, init) => {
    if (String(input) === "/api/projects" && init?.method === "POST") return new Response("只有管理员能做这件事", { status: 403 });
    return Response.json([{ name: "hafa", cases: 0 }]);
  });
  const user = userEvent.setup();
  render(<ProjectSwitcher />);
  await user.click(screen.getByRole("combobox", { name: "当前项目" }));
  await user.click(await screen.findByText("＋ 新建项目"));
  const dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText("项目名"), "需求29");
  await user.click(within(dialog).getByRole("button", { name: /新建并切换/ }));
  await waitFor(() => expect(document.body.textContent).toContain("只有管理员能做这件事"));
  expect(currentProject()).toBe("hafa");
});

test("参数配置 → 项目：列出全部项目，标出当前项目；不是管理员不能新建；设为当前会切换", async () => {
  const { default: ProjectsPage } = await import("../src/ProjectsPage");
  fetchMock.mockImplementation(async (input) => {
    const url = String(input);
    if (url.startsWith("/api/projects")) {
      return Response.json([
        { name: "hafa", cases: 0, modules: 4, web_url: null, created_at: "2026-11-20T23:10:55Z" },
        { name: "需求29", cases: 38, modules: 1, web_url: "https://test.example.com", created_at: "2026-12-08T07:00:00Z" },
      ]);
    }
    if (url.startsWith("/api/configs")) return Response.json({ total: 0, page: 1, page_size: 1, rows: [], can_write: false });
    return Response.json({});
  });
  const user = userEvent.setup();
  render(<ProjectsPage />);
  expect(await screen.findByText("需求29")).toBeInTheDocument();
  expect(screen.getByText("https://test.example.com")).toBeInTheDocument();
  expect(screen.getByText("当前")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /新建项目/ })).toBeDisabled();
  expect(screen.getByRole("button", { name: "切换到hafa" })).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "切换到需求29" }));
  expect(currentProject()).toBe("需求29");
});

test("别处新建或切换了项目：下拉列表跟着刷新，不漏掉新项目", async () => {
  let names = ["hafa"];
  fetchMock.mockImplementation(async () => Response.json(names.map((name) => ({ name, cases: 0 }))));
  render(<ProjectSwitcher />);
  await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
  // 别的页面新建了项目并广播（当前项目仍是 hafa）：只有列表真的重新读了，下拉里才会出现新项目
  names = ["hafa", "需求30"];
  window.dispatchEvent(new Event(PROJECT_EVENT));
  await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2));
  const user = userEvent.setup();
  await user.click(screen.getByRole("combobox", { name: "当前项目" }));
  expect(await screen.findByText("项目：需求30（0 条用例）")).toBeTruthy();
});
