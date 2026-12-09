import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { GroupView } from "../src/api";
import Decisions from "../src/Decisions";
import GroupChat from "../src/GroupChat";
import { rememberUserName } from "../src/identity";

const fetchMock = vi.fn<typeof fetch>();
const posts = () => fetchMock.mock.calls.filter(([, init]) => init?.method === "POST").map(([path, init]) => [String(path), JSON.parse(String(init?.body))] as const);

function view(over: Partial<GroupView> = {}): GroupView {
  const member = (id: string, kind: "human" | "ai", name: string, post: string, label: string) => ({ id, kind, name, post, post_label: label, duty: "", node_role_id: null, server_role_id: null });
  return {
    id: "g1", module_id: "m1", creator: "小明", stage: "walkthrough", status: "paused", pause_reason: "发言轮数到上限", budget_turns: 10, used_turns: 10,
    budget_walkthroughs: 0, used_walkthroughs: 0, budget_casegen: 2, used_casegen: 0, budget_api_usd: 5, api_spent_usd: 0.25, speaking: null,
    members: [member("c", "human", "小明", "chair", "主席"), member("l", "ai", "组长", "lead", "组长")],
    messages: [{ id: "x1", author_kind: "ai", author_id: "l", text: "邮箱还是手机号？", mentions: ["c"], evidence: ["REQ-02"], is_error: false, created_at: "2026-12-03T10:00:00Z" }],
    actions: [{ id: "a1", message_id: "x1", member_id: "l", kind: "ask_chairman", args: { question: "用哪种登录？", blocking: true }, why: "", status: "pending", result: "" }],
    dossier: { version: 2, content: { 登录流程: "首页点邮箱登录" }, disputed: { 登录流程: "x" } },
    dossier_history: [{ version: 2, note: "走查得出", author_id: "l", created_at: "2026-12-03T09:00:00Z" }],
    summaries: [], tasks: [{ no: 1, assignee: "l", kind: "cases", title: "登录用例", status: "open", result: "" }], walkthroughs: [],
    ...over,
  };
}

function serve(group: GroupView | null) {
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input);
    if (init?.method === "POST") return new Response("{}", { status: 201 });
    if (path === "/api/groups") return Response.json(group ? [{ id: group.id, module_id: group.module_id, module: "语聊房", project: "hafa", creator: group.creator, status: group.status }] : []);
    if (path === "/api/groups/g1") return Response.json(group);
    if (path === "/api/nodes") return Response.json([]);
    if (path === "/api/openai") return Response.json({ roles: [] });
    if (path === "/api/decisions") return Response.json({ count: 1, items: [{ kind: "question", group_id: "g1", module: "语聊房", action_id: "a1", text: "用哪种登录？", blocking: true }] });
    return new Response("没有这个接口", { status: 404 });
  });
}

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  rememberUserName("小明");
});
afterEach(() => {
  vi.unstubAllGlobals();
  fetchMock.mockReset();
});

test("没有群时可以组建", async () => {
  serve(null);
  const user = userEvent.setup();
  render(<GroupChat moduleId="m1" />);
  await user.click(await screen.findByRole("button", { name: "组建模块群" }));
  expect(posts()).toEqual([["/api/groups", { module_id: "m1" }]]);
});

test("建群人能看到阶段、预算、档案争议，回答问题、发言和继续推进", async () => {
  serve(view());
  const user = userEvent.setup();
  render(<GroupChat moduleId="m1" />);
  expect(await screen.findByText("邮箱还是手机号？")).toBeInTheDocument();
  expect(screen.getByText("走查", { selector: "li" })).toHaveAttribute("aria-current", "step");
  expect(screen.getByText("已停住：发言轮数到上限")).toHaveAttribute("role", "status");
  expect(screen.getByText("10 / 10")).toBeInTheDocument();
  expect(screen.getByText("未给预算")).toBeInTheDocument();
  expect(screen.getByText("有争议")).toBeInTheDocument();
  expect(screen.getByText("证据：REQ-02")).toBeInTheDocument();
  expect(screen.getByText("@小明")).toBeInTheDocument();
  expect(screen.getByText("等主席回答（阻塞）")).toBeInTheDocument();

  await user.type(screen.getByLabelText("回答"), "邮箱");
  await user.click(screen.getByRole("button", { name: /回\s*答/ }));
  await waitFor(() => expect(posts()).toContainEqual(["/api/groups/g1/actions/a1/answer", { text: "邮箱" }]));

  await user.type(screen.getByLabelText("在群里说"), "开始吧");
  await user.click(screen.getByRole("button", { name: /发\s*送/ }));
  await waitFor(() => expect(posts()).toContainEqual(["/api/groups/g1/messages", { text: "开始吧", mentions: [] }]));

  const turns = screen.getByRole("spinbutton", { name: "发言轮数上限" });
  await user.clear(turns);
  await user.type(turns, "20");
  await user.click(screen.getByRole("button", { name: "继续推进" }));
  await waitFor(() => expect(posts()).toContainEqual(["/api/groups/g1/control", { budget_turns: 20, run: true }]));
});

test("别人建的群只能看", async () => {
  serve(view({ creator: "别人" }));
  render(<GroupChat moduleId="m1" />);
  expect(await screen.findByText("这个群是 别人 建的")).toBeInTheDocument();
  expect(screen.getByLabelText("在群里说")).toBeDisabled();
  expect(screen.queryByRole("button", { name: "保存并推进" })).not.toBeInTheDocument();
  expect(screen.queryByLabelText("回答")).not.toBeInTheDocument();
});

test("待你决定列出阻塞问题", async () => {
  serve(null);
  render(<Decisions />);
  const panel = await screen.findByRole("region", { name: "待你决定" });
  expect(within(panel).getByText("问你（阻塞）")).toBeInTheDocument();
  expect(within(panel).getByText("模块「语聊房」")).toBeInTheDocument();
});

test("AI 的提议等建群人确认：确认执行、忽略，生成用例确认后打开预填表单", async () => {
  const proposals = view({
    actions: [
      { id: "p1", message_id: "x1", member_id: "l", kind: "run_tests", args: { module: "语聊房", case_codes: ["GEN-aaaaaa-01"] }, why: "", status: "pending", result: "" },
      { id: "p2", message_id: "x1", member_id: "l", kind: "generate_cases", args: { module: "语聊房" }, why: "", status: "pending", result: "" },
    ],
  });
  serve(proposals);
  const base = fetchMock.getMockImplementation()!;
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input);
    if (path === "/api/groups/g1/actions/p2/confirm") return Response.json({ result: "请在表单里补上「语聊房」的 UI 链接和区域截图后提交", next: { open_generate: { module: "语聊房" } } });
    if (path === "/api/groups/g1/actions/p1/dismiss") return new Response(null, { status: 204 });
    return base(input, init);
  });
  const user = userEvent.setup();
  render(<GroupChat moduleId="m1" />);
  expect(await screen.findAllByText("等主席确认")).toHaveLength(2);
  const [runTests, generate] = screen.getAllByRole("listitem").filter((li) => within(li).queryByText("等主席确认"));
  await user.click(within(runTests).getByRole("button", { name: /忽\s*略/ }));
  await waitFor(() => expect(posts()).toContainEqual(["/api/groups/g1/actions/p1/dismiss", {}]));
  await user.click(within(generate).getByRole("button", { name: "确认执行" }));
  await waitFor(() => expect(posts()).toContainEqual(["/api/groups/g1/actions/p2/confirm", {}]));
  expect(await screen.findByText("新建任务（生成用例）")).toBeInTheDocument();
});

test("别人建的群只显示等主席确认，看不到确认按钮", async () => {
  serve(view({ creator: "别人", actions: [{ id: "p1", message_id: "x1", member_id: "l", kind: "generate_cases", args: { module: "语聊房" }, why: "", status: "pending", result: "" }] }));
  render(<GroupChat moduleId="m1" />);
  expect(await screen.findByText("等主席确认")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "确认执行" })).not.toBeInTheDocument();
});
