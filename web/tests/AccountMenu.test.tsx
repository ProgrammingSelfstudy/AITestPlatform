import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import AccountMenu from "../src/AccountMenu";
import App from "../src/App";
import { readUserName, readUserToken, rememberUserName, rememberUserToken } from "../src/identity";

const fetchMock = vi.fn<typeof fetch>();
beforeEach(() => { window.localStorage.clear(); window.sessionStorage.clear(); vi.stubGlobal("fetch", fetchMock); });
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); window.localStorage.clear(); });

test("登录一次：记住账号和会话，密码不落在浏览器存储里", async () => {
  fetchMock.mockImplementation(async () => Response.json({ name: "boss", token: "session-1" }));
  const changed = vi.fn();
  const user = userEvent.setup();
  render(<AccountMenu onChange={changed} />);
  await user.click(screen.getByRole("button", { name: /登\s?录/ }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByLabelText("账号")).toHaveAttribute("autocomplete", "username");
  expect(within(dialog).getByLabelText("密码")).toHaveAttribute("autocomplete", "current-password");
  await user.type(within(dialog).getByLabelText("账号"), "boss");
  await user.type(within(dialog).getByLabelText("密码"), "typed-value");
  await user.click(within(dialog).getByRole("button", { name: /登\s?录/ }));
  expect(await screen.findByRole("button", { name: "boss" })).toBeInTheDocument();
  expect(changed).toHaveBeenCalled();
  expect(readUserName()).toBe("boss");
  expect(readUserToken("boss")).toBe("session-1");
  expect(JSON.stringify({ ...window.localStorage })).not.toContain("typed-value");
});

test("登录过的账号直接切换，不再请求密码", async () => {
  rememberUserToken("boss", "s-boss");
  rememberUserToken("worker", "s-worker");
  rememberUserName("worker");
  const user = userEvent.setup();
  render(<AccountMenu onChange={() => {}} />);
  await user.click(screen.getByRole("button", { name: "worker" }));
  await user.click(await screen.findByText("切换到 boss"));
  await waitFor(() => expect(readUserName()).toBe("boss"));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(fetchMock.mock.calls.some(([url]) => String(url) === "/api/login")).toBe(false);
});

test("只有管理员在账号菜单里看到「创建账号」；请求带管理员会话，建完不切换账号", async () => {
  rememberUserToken("worker", "s-worker");
  rememberUserToken("boss", "s-boss");
  rememberUserName("worker");
  fetchMock.mockImplementation(async (url, init) => {
    if (String(url) === "/api/users") return Response.json({ name: "新人" }, { status: 201 });
    const who = (init?.headers as Record<string, string>)?.["x-user-name"];
    return Response.json({ can_write: who === "boss", total: 0, page: 1, page_size: 1, rows: [] });
  });
  const user = userEvent.setup();
  render(<AccountMenu onChange={() => {}} />);
  await user.click(screen.getByRole("button", { name: "worker" }));
  await waitFor(() => expect(fetchMock).toHaveBeenCalled());
  expect(screen.queryByText("创建账号")).not.toBeInTheDocument();
  await user.click(await screen.findByText("切换到 boss"));
  await user.click(await screen.findByRole("button", { name: "boss" }));
  await user.click(await screen.findByText("创建账号"));
  const dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText("新账号"), "新人");
  await user.type(within(dialog).getByLabelText("密码"), "typed-value");
  await user.click(within(dialog).getByRole("button", { name: "创建账号" }));
  expect(await screen.findByText("账号「新人」已创建")).toBeInTheDocument();
  const [, init] = fetchMock.mock.calls.find(([url]) => String(url) === "/api/users")!;
  expect((init?.headers as Record<string, string>)["x-user-token"]).toBe("s-boss");
  expect(readUserName()).toBe("boss");
  expect(JSON.stringify({ ...window.localStorage })).not.toContain("typed-value");
});

test("没有登录的账号时打开平台先看到登录页；登录后进平台，会话和名字记 1 年", async () => {
  fetchMock.mockImplementation(async (url) => (String(url) === "/api/login" ? Response.json({ name: "boss", token: "session-1" }) : Response.json([])));
  const user = userEvent.setup();
  render(<App />);
  expect(screen.getByRole("region", { name: "登录" })).toBeInTheDocument();
  expect(screen.queryByRole("navigation", { name: "主导航" })).not.toBeInTheDocument();
  await user.type(screen.getByLabelText("账号"), "boss");
  await user.type(screen.getByLabelText("密码"), "typed-value");
  await user.click(screen.getByRole("button", { name: /^登\s?录$/ }));
  expect(await screen.findByRole("navigation", { name: "主导航" })).toBeInTheDocument();
  const year = 365 * 24 * 60 * 60 * 1000;
  expect(readUserToken("boss", Date.now() + year - 60_000)).toBe("session-1");
  expect(readUserName(Date.now() + year - 60_000)).toBe("boss");
});

test("可以不登录只查看", async () => {
  fetchMock.mockImplementation(async () => Response.json([]));
  const user = userEvent.setup();
  render(<App />);
  await user.click(screen.getByRole("button", { name: "先不登录，只查看" }));
  expect(screen.getByRole("navigation", { name: "主导航" })).toBeInTheDocument();
});
