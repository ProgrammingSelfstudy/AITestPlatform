import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import FeishuSettings from "../src/FeishuSettings";

const fetchMock = vi.fn<typeof fetch>();
const status = (over: object = {}) => ({ configured: true, problem: null, mirror_all: false, robots: ["default"], module_robots: {}, modules: [{ id: "m1", project: "hafa", name: "语聊房" }], recent_error: null, can_write: true, ...over });

beforeEach(() => vi.stubGlobal("fetch", fetchMock));
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); });

test("不是管理员：能看到哪些岗位配了，不能改", async () => {
  fetchMock.mockImplementation(async () => Response.json(status({ can_write: false })));
  render(<FeishuSettings userName="张三" />);
  expect(await screen.findByText("已配置")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "更换默认机器人" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "填写组长" })).toBeDisabled();
  expect(screen.getByRole("switch", { name: "同步全部发言" })).toBeDisabled();
  for (const gone of ["登录测试员", "业务测试员", "评审员", "主席"]) expect(screen.queryByText(gone)).not.toBeInTheDocument();
});

test("管理员填机器人：发给对应岗位，保存后再打开是空的", async () => {
  fetchMock.mockImplementation(async (_url, init) => (init?.method === "POST" ? new Response(null, { status: 204 }) : Response.json(status())));
  const user = userEvent.setup();
  render(<FeishuSettings userName="admin" />);
  await screen.findByText("已配置");
  await user.click(screen.getByRole("button", { name: "填写组长" }));
  const dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText("Webhook 地址"), "https://open.feishu.cn/open-apis/bot/v2/hook/t");
  await user.type(within(dialog).getByLabelText("签名密钥"), "SECt");
  expect(within(dialog).getByLabelText("签名密钥")).toHaveAttribute("type", "password");
  await user.click(within(dialog).getByRole("button", { name: /保\s?存/ }));
  await waitFor(() => expect(fetchMock.mock.calls.some(([url, init]) => String(url) === "/api/feishu/robots/lead" && init?.method === "POST")).toBe(true));
  await waitFor(() => expect(screen.queryByDisplayValue("SECt")).not.toBeInTheDocument());
  await user.click(screen.getByRole("button", { name: "填写测试总监" }));
  // 测试环境里 antd 的 id 都是 test-id，弹窗按标题文字认
  const second = await screen.findByRole("dialog");
  expect(second).toHaveTextContent("测试总监：飞书机器人");
  expect(within(second).getByLabelText("签名密钥")).toHaveValue("");
});

test("选了模块：状态和提交都按这个模块，没有总监一行", async () => {
  fetchMock.mockImplementation(async (_url, init) => (init?.method === "POST" ? new Response(null, { status: 204 }) : Response.json(status({ module_robots: { m1: ["lead"] } }))));
  const user = userEvent.setup();
  render(<FeishuSettings userName="admin" />);
  await screen.findByText("已配置");
  await user.click(screen.getByRole("combobox", { name: "配置范围" }));
  await user.click(await screen.findByText("hafa / 语聊房（已单独配）"));
  expect(screen.getByRole("button", { name: "更换组长" })).toBeEnabled();
  expect(screen.queryByText("测试总监")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "填写本模块默认机器人" }));
  const dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText("Webhook 地址"), "https://open.feishu.cn/open-apis/bot/v2/hook/t");
  await user.type(within(dialog).getByLabelText("签名密钥"), "s");
  await user.click(within(dialog).getByRole("button", { name: /保\s?存/ }));
  await waitFor(() => expect(fetchMock.mock.calls.some(([url, init]) => String(url) === "/api/feishu/robots/default?module=m1" && init?.method === "POST")).toBe(true));
});
