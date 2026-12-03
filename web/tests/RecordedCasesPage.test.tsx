import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { NodeView, RecordedCase, TrialRun } from "../src/api";
import { rememberUserName } from "../src/identity";
import RecordedCasesPage from "../src/RecordedCasesPage";
import { appendAssertion, appendExpected } from "../src/recorderLogic";

const fetchMock = vi.fn<typeof fetch>();
const NODE = "aaaaaaaa-0000-0000-0000-000000000001";

const trial = (over: Partial<TrialRun> = {}): TrialRun => ({
  id: "t1", case_version: 1, node_id: NODE, serial: "RF8Y406QHZX", account_mode: "identity", account_identity: "voice_host", account_nickname: "主播甲",
  start_state: "logged_out", status: "failed", detail: "脚本失败（退出码 1）：等待超时", output: "…AssertionError", duration_ms: 42000,
  requested_by: "测试员", requested_at: "2026-11-27T08:00:00Z", finished_at: "2026-11-27T08:01:00Z", ...over,
});

const recorded = (over: Partial<RecordedCase> = {}): RecordedCase => ({
  id: "c1", code: "TC-REC-01", title: "邮箱登录", preconditions: ["停在欢迎页"], steps: ["点击「Email Login」"], expected: [{ idx: 1, text: "页面出现「Recommend」" }],
  script: 'import pytest\n\n@pytest.mark.case("TC-REC-01")\ndef test_x(ui):\n    ui.type_hint("Password", "{{account.password}}")', start_state: "logged_out",
  version: 2, updated_by: "测试员", updated_at: "2026-11-27T07:00:00Z", last_trial: null, ...over,
});

const nodes: NodeView[] = [{
  node_id: NODE, online: true, owner: "测试员", caps: { node_version: "t", os: "macos", model_sources: [] }, last_seen: "2026-11-27T08:00:00Z",
  devices: [{ serial: "RF8Y406QHZX", platform: "android", model: "SM_A165F", os_version: "16", screen_w: 1080, screen_h: 2340, status: "idle" }],
}];

function serve(cases: RecordedCase[], trials: TrialRun[] = []) {
  const posts: { path: string; body: unknown; headers: Headers }[] = [];
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input);
    if (init?.method === "POST") {
      posts.push({ path, body: JSON.parse(String(init.body)), headers: new Headers(init.headers) });
      if (path.endsWith("/trials")) return Response.json({ id: "t-new" }, { status: 201 });
      if (path === "/api/projects/hafa/recorded-cases") return Response.json({ id: "c1", version: 3 });
      if (path.endsWith("/restore")) return Response.json({ version: 4 });
      return new Response(null, { status: 204 });
    }
    if (path === "/api/projects/hafa/recorded-cases") return Response.json(cases);
    if (path.endsWith("/versions")) return Response.json([{ version: 1, title: "邮箱登录", preconditions: [], steps: [], expected: [], script: "旧脚本", start_state: "logged_out", saved_by: "测试员", saved_at: "2026-11-27T07:00:00Z" }]);
    if (path.startsWith("/api/recorded-cases/")) return Response.json({ case: cases[0], trials });
    if (path === "/api/nodes") return Response.json(nodes);
    if (path === "/api/projects/hafa/trial-accounts") return Response.json([{ id: "acc-1", nickname: "主播甲", identities: ["voice_host"], status: "idle", device_serial: null }]);
    if (path.startsWith("/api/configs/account_identity")) {
      return Response.json({ type: { status: "normal" }, can_write: false, items: { rows: [{ code: "voice_host", name: "语聊主播", group_name: "", status: "normal", sort: 1 }] } });
    }
    return new Response("没有这个接口", { status: 404 });
  });
  return posts;
}

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  rememberUserName("测试员");
});
afterEach(() => {
  fetchMock.mockReset();
  vi.unstubAllGlobals();
});

test("列表显示编号、起始状态、最近试跑", async () => {
  serve([recorded({ last_trial: trial({ status: "passed" }) }), recorded({ id: "c2", code: "TC-REC-02", title: "进主播中心", start_state: "logged_in" })]);
  render(<RecordedCasesPage />);
  expect(await screen.findByText("TC-REC-01")).toBeInTheDocument();
  const row1 = screen.getByText("TC-REC-01").closest("tr")!;
  expect(within(row1).getByText("未登录")).toBeInTheDocument();
  expect(within(row1).getByText("通过")).toBeInTheDocument();
  expect(within(screen.getByText("TC-REC-02").closest("tr")!).getByText("还没试跑过")).toBeInTheDocument();
});

test("查看：试跑记录只显示账号昵称，失败原因和原始输出都在", async () => {
  serve([recorded()], [trial()]);
  render(<RecordedCasesPage />);
  await userEvent.click(await screen.findByRole("button", { name: /查\s*看/ }));
  expect(await screen.findByText("TC-REC-01：邮箱登录（版本 2）")).toBeInTheDocument();
  expect(screen.getByText(/按用户类型 voice_host 「主播甲」/)).toBeInTheDocument();
  expect(screen.getByText(/脚本失败（退出码 1）/)).toBeInTheDocument();
  expect(screen.getByText("原始输出（已脱敏）")).toBeInTheDocument();
  expect(screen.getByText(/耗时 42.0 秒/)).toBeInTheDocument();
});

test("试跑：要账号的用例不能选「不用账号」；选手机和用户类型后带上「我是谁」提交", async () => {
  const posts = serve([recorded()]);
  render(<RecordedCasesPage />);
  await userEvent.click(await screen.findByRole("button", { name: /试\s*跑/ }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByRole("radio", { name: "不用账号" })).toBeDisabled();
  // 自己只有一个在线节点：自动选上
  await waitFor(() => expect(within(dialog).getByText(/测试员 的节点/)).toBeInTheDocument());
  await userEvent.click(within(dialog).getByLabelText("手机"));
  await userEvent.click(await screen.findByText(/SM_A165F · RF8Y406QHZX · 空闲/));
  await userEvent.click(within(dialog).getByLabelText("用户类型"));
  await userEvent.click(await screen.findByText("语聊主播（voice_host）"));
  await userEvent.click(within(dialog).getByRole("button", { name: /开始试跑/ }));
  await waitFor(() => expect(posts.find((p) => p.path === "/api/recorded-cases/c1/trials")).toBeTruthy());
  const sent = posts.find((p) => p.path === "/api/recorded-cases/c1/trials")!;
  expect(sent.body).toEqual({ node_id: NODE, serial: "RF8Y406QHZX", account_mode: "identity", account_identity: "voice_host" });
  expect(decodeURIComponent(sent.headers.get("x-user-name") ?? "")).toBe("测试员");
});

test("没选手机就点开始：提示原因，不发请求", async () => {
  const posts = serve([recorded()]);
  render(<RecordedCasesPage />);
  await userEvent.click(await screen.findByRole("button", { name: /试\s*跑/ }));
  const dialog = await screen.findByRole("dialog");
  await userEvent.click(within(dialog).getByRole("button", { name: /开始试跑/ }));
  expect(await within(dialog).findByText("请选择手机")).toBeInTheDocument();
  expect(posts).toHaveLength(0);
});


test("加断言：先等再显式 assert，引号会被转义，预期编号接着排", () => {
  const out = appendAssertion('def test_x(ui):\n    ui.tap("Login")\n\n', 'Say "hi"');
  expect(out).toBe('def test_x(ui):\n    ui.tap("Login")\n    # 预期：页面出现「Say "hi"」\n    ui.wait_text("Say \\"hi\\"", timeout=15)\n    assert ui.has("Say \\"hi\\""), "页面没有出现「Say \\"hi\\"」"\n');
  expect(appendExpected([{ idx: 1, text: "a" }], "Recommend")).toEqual([{ idx: 1, text: "a" }, { idx: 2, text: "页面出现「Recommend」" }]);
  expect(() => appendAssertion("x", "  ")).toThrow();
});

test("查看里加断言：按同一编号保存，脚本末尾多了断言，预期多一条", async () => {
  const posts = serve([recorded({ expected: [] })]);
  render(<RecordedCasesPage />);
  await userEvent.click(await screen.findByRole("button", { name: /查\s*看/ }));
  await userEvent.type(await screen.findByLabelText("断言文字"), "Recommend");
  await userEvent.click(screen.getByRole("button", { name: /加到脚本末尾/ }));
  expect(await screen.findByText("已加断言「Recommend」，已存为版本 3")).toBeInTheDocument();
  const sent = posts.find((p) => p.path === "/api/projects/hafa/recorded-cases")!.body as { code: string; script: string; expected: unknown[]; start_state: string };
  expect(sent.code).toBe("TC-REC-01");
  expect(sent.script).toContain('assert ui.has("Recommend")');
  expect(sent.expected).toEqual([{ idx: 1, text: "页面出现「Recommend」" }]);
  expect(sent.start_state).toBe("logged_out");
});

test("编辑脚本：改完保存，带上原来的起始状态和预期", async () => {
  const posts = serve([recorded()]);
  render(<RecordedCasesPage />);
  await userEvent.click(await screen.findByRole("button", { name: /查\s*看/ }));
  await userEvent.click(await screen.findByRole("button", { name: /编辑脚本/ }));
  const box = screen.getByLabelText("脚本内容");
  expect(box).toHaveAccessibleDescription(/import pytest.*test_.*@pytest.mark.case\("TC-REC-01"\).*assert ui.has/);
  const updated = `${recorded().script}\n    assert ui.has("Recommend")\n`;
  fireEvent.change(box, { target: { value: updated } });
  await userEvent.click(screen.getByRole("button", { name: /保存脚本/ }));
  expect(await screen.findByText(/脚本已保存/)).toBeInTheDocument();
  const sent = posts.find((p) => p.path === "/api/projects/hafa/recorded-cases")!.body as { script: string; expected: unknown[] };
  expect(sent.script).toBe(updated);
  expect(sent.expected).toEqual([{ idx: 1, text: "页面出现「Recommend」" }]);
});


test("历史版本：能看到被覆盖的旧版本，确认后恢复", async () => {
  const posts = serve([recorded({ title: "退出登录账号", version: 2, start_state: "logged_in" })]);
  render(<RecordedCasesPage />);
  await userEvent.click(await screen.findByRole("button", { name: /查\s*看/ }));
  expect(await screen.findByText("历史版本")).toBeInTheDocument();
  expect(screen.getByText("邮箱登录")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: /恢复成这个版本/ }));
  await userEvent.click(await screen.findByRole("button", { name: /^恢\s*复$/ }));
  expect(await screen.findByText("已恢复，存为版本 4")).toBeInTheDocument();
  expect(posts.find((p) => p.path === "/api/recorded-cases/c1/restore")?.body).toEqual({ version: 1 });
});
