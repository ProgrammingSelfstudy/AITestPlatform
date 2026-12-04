import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import DingtalkSettings from "../src/DingtalkSettings";

const fetchMock = vi.fn<typeof fetch>();
const status = (over: object = {}) => ({ configured: true, problem: null, mirror_all: false, robots: ["default"], recent_error: null, can_write: true, ...over });

beforeEach(() => vi.stubGlobal("fetch", fetchMock));
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); });

test("不是管理员：能看到哪些岗位配了，不能改", async () => {
  fetchMock.mockImplementation(async () => Response.json(status({ can_write: false })));
  render(<DingtalkSettings userName="张三" />);
  expect(await screen.findByText("已配置")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "更换默认机器人" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "填写组长" })).toBeDisabled();
  expect(screen.getByRole("switch", { name: "同步全部发言" })).toBeDisabled();
});

test("管理员填机器人：发给对应岗位，保存后再打开是空的", async () => {
  fetchMock.mockImplementation(async (_url, init) => (init?.method === "POST" ? new Response(null, { status: 204 }) : Response.json(status())));
  const user = userEvent.setup();
  render(<DingtalkSettings userName="admin" />);
  await screen.findByText("已配置");
  await user.click(screen.getByRole("button", { name: "填写组长" }));
  const dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText("Webhook 地址"), "https://oapi.dingtalk.com/robot/send?access_token=t");
  await user.type(within(dialog).getByLabelText("加签密钥"), "SECt");
  expect(within(dialog).getByLabelText("加签密钥")).toHaveAttribute("type", "password");
  await user.click(within(dialog).getByRole("button", { name: /保\s?存/ }));
  await waitFor(() => expect(fetchMock.mock.calls.some(([url, init]) => String(url) === "/api/dingtalk/robots/lead" && init?.method === "POST")).toBe(true));
  await waitFor(() => expect(screen.queryByDisplayValue("SECt")).not.toBeInTheDocument());
  await user.click(screen.getByRole("button", { name: "填写评审员" }));
  expect(within(await screen.findByRole("dialog", { name: /评审员/ })).getByLabelText("加签密钥")).toHaveValue("");
});
