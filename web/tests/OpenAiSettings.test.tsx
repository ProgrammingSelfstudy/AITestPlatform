import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import OpenAiSettings from "../src/OpenAiSettings";

const fetchMock = vi.fn<typeof fetch>();
const role = { id: "r1", name: "中转评审", slot: "judge", model: "some-model", effort: "low", input_usd_per_m: 10, output_usd_per_m: 40, max_output_tokens: 4000, check_status: "ok", check_detail: "调用成功", checked_at: null };
const overview = (over: object = {}) => ({ key_configured: true, key_problem: null, endpoint: "https://example.test/v1", monthly_cap_usd: 1000, month_spent_usd: 0.07, by_user: [], roles: [role], summary_role_id: null, summary_cap_usd: 1, can_write: true, ...over });

beforeEach(() => vi.stubGlobal("fetch", fetchMock));
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); });

test("不是管理员：能看角色和 Key 状态，不能改", async () => {
  fetchMock.mockImplementation(async () => Response.json(overview({ can_write: false })));
  render(<OpenAiSettings userName="张三" />);
  expect(await screen.findByText("中转评审")).toBeInTheDocument();
  expect(screen.getByText(/Key：已配置/)).toBeInTheDocument();
  for (const name of ["修改中转评审", "检测中转评审", "删除中转评审"]) expect(screen.getByRole("button", { name })).toBeDisabled();
  expect(screen.getByRole("button", { name: /^新\s?增$/ })).toBeDisabled();
});

test("管理员新增角色：按填的内容提交，页面上没有填 Key 的地方", async () => {
  fetchMock.mockImplementation(async (_url, init) => (init?.method === "POST" ? Response.json({ id: "r2" }, { status: 201 }) : Response.json(overview())));
  const user = userEvent.setup();
  render(<OpenAiSettings userName="admin" />);
  await screen.findByText("中转评审");
  await user.click(screen.getByRole("button", { name: /^新\s?增$/ }));
  const drawer = await screen.findByRole("dialog");
  expect(within(drawer).queryByLabelText(/Key/)).not.toBeInTheDocument();
  await user.type(within(drawer).getByLabelText("名称"), "新角色");
  await user.type(within(drawer).getByLabelText("模型名"), "m-1");
  await user.type(within(drawer).getByLabelText(/输入价格/), "2");
  await user.type(within(drawer).getByLabelText(/输出价格/), "8");
  await user.click(within(drawer).getByRole("button", { name: /保\s?存/ }));
  await waitFor(() => expect(fetchMock.mock.calls.some(([url, init]) => String(url) === "/api/openai/roles" && init?.method === "POST")).toBe(true));
  const [, init] = fetchMock.mock.calls.find(([url, i]) => String(url) === "/api/openai/roles" && i?.method === "POST")!;
  expect(JSON.parse(String(init?.body))).toEqual({ name: "新角色", slot: "judge", model: "m-1", effort: null, input_usd_per_m: 2, output_usd_per_m: 8, max_output_tokens: 4000 });
});

test("需求摘要：选角色、改每份上限，一起提交", async () => {
  fetchMock.mockImplementation(async (_url, init) => (init?.method === "POST" ? new Response(null, { status: 204 }) : Response.json(overview())));
  const user = userEvent.setup();
  render(<OpenAiSettings userName="admin" />);
  await user.click(await screen.findByRole("combobox", { name: "需求摘要用的角色" }));
  await user.click(await screen.findByText(`${role.name}（${role.model}）`));
  await user.clear(screen.getByRole("spinbutton", { name: "每份摘要上限" }));
  await user.type(screen.getByRole("spinbutton", { name: "每份摘要上限" }), "2");
  await user.click(screen.getAllByRole("button", { name: /^保\s?存$/ })[0]);
  await waitFor(() => {
    const call = fetchMock.mock.calls.find(([url, init]) => String(url) === "/api/openai/summary" && init?.method === "POST");
    expect(call && JSON.parse(String(call[1]?.body))).toEqual({ role_id: role.id, cap_usd: 2 });
  });
});
