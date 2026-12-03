import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import RecorderPage from "../src/RecorderPage";
import { deviceProblem, deviceState, elapsed, pickElement, platformStatusMap, serviceBase, toPhone } from "../src/recorderLogic";
import type { PhoneDevice, ScreenElement, StepView } from "../src/recorderLogic";

const fetchMock = vi.fn<typeof fetch>();
const BASE = "http://127.0.0.1:8765";
const el = (d: string, b: ScreenElement["b"], extra: Partial<ScreenElement> = {}): ScreenElement => ({ d, t: "", c: true, b, ...extra });
const OPPO: PhoneDevice = { serial: "15064060", state: "device", model: "CPH2631" };

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  // jsdom 没有 createObjectURL：实时画面用它把每一帧变成图片地址
  URL.createObjectURL = vi.fn(() => "blob:frame");
  URL.revokeObjectURL = vi.fn();
  // jsdom 默认把页面当成在后台（document.hidden 为真），实时画面在后台时不取帧；测试里当作页面可见
  Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
});
afterEach(() => {
  fetchMock.mockReset();
  vi.unstubAllGlobals();
});

test("录制服务地址只能是本机 http", () => {
  expect(serviceBase(" http://127.0.0.1:8765/x ")).toEqual({ base: BASE });
  expect(serviceBase("http://localhost:9000")).toEqual({ base: "http://localhost:9000" });
  expect(serviceBase("http://evil.example.com:8765")).toHaveProperty("error");
  expect(serviceBase("https://127.0.0.1:8765")).toHaveProperty("error");
  expect(serviceBase("不是地址")).toHaveProperty("error");
});

test("设备状态：只有 device 能录，其它说清楚原因", () => {
  expect(deviceProblem(OPPO)).toBeNull();
  expect(deviceProblem({ ...OPPO, state: "unauthorized" })).toMatch(/允许 USB 调试/);
  expect(deviceProblem({ ...OPPO, state: "offline" })).toMatch(/离线/);
});

test("认控件：带任意标签的最小控件，铺满屏幕的容器不算", () => {
  const s = { w: 720, h: 1600 };
  const els = [el("整页", [0, 100, 720, 1600]), el("Hafa Center", [40, 1300, 680, 1420]), el("", [100, 1320, 200, 1400], { t: "文字" })];
  expect(pickElement(els, 150, 1350, s)?.t).toBe("文字");   // 带标签的最小控件：里面只有文字的那个
  expect(pickElement(els, 600, 1350, s)?.d).toBe("Hafa Center");
  expect(pickElement([els[0]], 300, 800, s)).toBeNull();
  // 只有提示文字的输入框也能认出来（优先级在文字之后、纯可点击之前）
  const field = el("", [129, 673, 951, 821], { h: "Enter your email" });
  expect(pickElement([el("", [0, 600, 1000, 900]), field], 400, 750, { w: 1080, h: 2340 })?.h).toBe("Enter your email");
  expect(toPhone(150, 300, { left: 50, top: 100, width: 360, height: 800 }, s)).toEqual([200, 400]);
});

test("设备状态：录制中 > 未授权/离线 > 节点执行中 > 空闲 > 未登记", () => {
  expect(deviceState(OPPO, "busy", "15064060").key).toBe("recording");
  expect(deviceState({ ...OPPO, state: "offline" }, "idle", null)).toMatchObject({ key: "blocked", canRecord: false });
  expect(deviceState(OPPO, "busy", null)).toMatchObject({ key: "busy", label: "执行任务中", canRecord: false });
  expect(deviceState(OPPO, "idle", null)).toMatchObject({ key: "idle", canRecord: true });
  expect(deviceState(OPPO, undefined, null)).toMatchObject({ key: "free", canRecord: true });
});

test("平台状态：只看在线节点，busy 优先；时长格式", () => {
  const nodes = [
    { online: false, devices: [{ serial: "A", status: "busy" as const }] },
    { online: true, devices: [{ serial: "A", status: "idle" as const }, { serial: "B", status: "idle" as const }] },
    { online: true, devices: [{ serial: "B", status: "busy" as const }] },
  ];
  expect(platformStatusMap(nodes)).toEqual({ A: "idle", B: "busy" });
  expect(elapsed(100, 165_000)).toBe("01:05");
  expect(elapsed(0, 3_725_000)).toBe("1:02:05");
});

type Opts = { down?: boolean; devices?: PhoneDevice[]; current?: PhoneDevice | null; act?: () => Response; platform?: Record<string, "idle" | "busy" | "offline">;
  platformCases?: { code: string; title: string }[] };

function serve(opts: Opts = {}) {
  const calls: { path: string; marker: string | null; body: unknown }[] = [];
  let current = opts.current ?? null;
  let recorded: { steps: unknown[]; summary: unknown } = { steps: [], summary: { total: 0, by_desc: 0, by_coord: 0 } };
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input).replace(BASE, "");
    if (path === "/api/nodes") {   // 平台接口（只读）
      const devices = Object.entries(opts.platform ?? {}).map(([serial, status]) => ({ serial, status }));
      return Response.json([{ node_id: "n1", online: true, devices }, { node_id: "old", online: false, devices: [{ serial: "15064060", status: "busy" }] }]);
    }
    if (opts.down) throw new TypeError("Failed to fetch");
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    calls.push({ path, marker: new Headers(init?.headers).get("X-Recorder"), body });
    if (path === "/api/devices") return Response.json({ devices: opts.devices ?? [OPPO], current: current && { ...current, since: Math.floor(Date.now() / 1000) - 65, activity: "idle", steps: 0 } });
    if (path === "/api/connect") { current = OPPO; return Response.json({ device: OPPO }); }
    if (path === "/api/disconnect") { current = null; return Response.json({}); }
    if (path === "/api/recordings") return Response.json({ recordings: ["TC-REC-01"] });
    if (path === "/api/frame") return new Response(new Uint8Array([0xff, 0xd8, 0xff]), { headers: { "Content-Type": "image/jpeg" } });
    // 和真的录制服务一样：控件树接口带回当前已录的步骤（不然页面每 2 秒刷新一次会把刚录的步骤冲掉）
    if (path === "/api/tree") return Response.json({ w: 720, h: 1600, elements: [el("Hafa Center", [40, 1300, 680, 1420])], ...recorded });
    if (path === "/api/act") {
      const r = opts.act?.() ?? Response.json({ steps: [{ kind: "tap", code: "x", text: "点击「Hafa Center」", level: "desc", warns: [] }], summary: { total: 1, by_desc: 1, by_coord: 0 } });
      if (r.ok) recorded = await r.clone().json();
      return r;
    }
    if (path === "/api/replay") return Response.json({ ok: true, message: "回放通过" });
    if (path === "/api/save") return Response.json({ script: "/x/recordings/TC-REC-01/test_tc_rec_01.py", case: "/x/case.json" });
    if (path === "/api/projects/hafa/recorded-cases") return Response.json(body ? { id: "c1", version: 3 } : opts.platformCases ?? []);
    if (path.startsWith("/api/recording?code=")) return Response.json({ code: "TC-REC-01", dir: "/x/recordings/TC-REC-01", script_path: "/x/recordings/TC-REC-01/test_tc_rec_01.py",
      script: 'ui.tap("Email Login", xy=(517, 1736))', case: { title: "邮箱登录", preconditions: [], steps: ["点击「Email Login」"], expected: [] } });
    return new Response("{}", { status: 404 });
  });
  return calls;
}

test("录制服务没开：提示启动命令，不报一堆错", async () => {
  serve({ down: true });
  render(<RecorderPage />);
  expect(await screen.findByText("录制服务没有运行")).toBeInTheDocument();
  expect(screen.getByText(/python -m hafa_automation.recorder/)).toBeInTheDocument();
});

test("页面列出手机，状态不对的不能选；选一台就进入录制", async () => {
  const calls = serve({ devices: [OPPO, { serial: "ABC", state: "unauthorized", model: "" }] });
  render(<RecorderPage />);
  expect(await screen.findByText("CPH2631")).toBeInTheDocument();
  expect(screen.getByText(/还没允许 USB 调试/)).toBeInTheDocument();
  const buttons = screen.getAllByRole("button", { name: /用这台录制/ });
  expect(buttons[1]).toBeDisabled();
  await userEvent.click(buttons[0]);
  expect(await screen.findByText("设备 15064060（CPH2631）")).toBeInTheDocument();
  expect(calls.find((c) => c.path === "/api/connect")?.body).toEqual({ serial: "15064060" });
  // 发给录制服务的请求都带 X-Recorder；平台接口（/api/nodes、/api/projects/…）不带
  expect(calls.filter((c) => !c.path.startsWith("/api/nodes") && !c.path.startsWith("/api/projects")).every((c) => c.marker === "1")).toBe(true);
  // 换手机：回到选手机
  await userEvent.click(screen.getByRole("button", { name: /换手机/ }));
  expect(await screen.findByText("选择手机")).toBeInTheDocument();
});

test("录制：点手机画面发送坐标，步骤和识别统计显示出来；回放结果显示", async () => {
  const calls = serve({ current: OPPO });
  render(<RecorderPage />);
  const img = await screen.findByAltText("手机画面");
  vi.spyOn(img, "getBoundingClientRect").mockReturnValue({ left: 0, top: 0, width: 360, height: 800, right: 360, bottom: 800, x: 0, y: 0, toJSON: () => ({}) });
  fireEvent.mouseDown(img, { clientX: 0, clientY: 0, button: 0 });
  fireEvent.mouseUp(img, { clientX: 2, clientY: 1, button: 0 });   // 几乎没动：算点击
  expect(await screen.findByText(/点击「Hafa Center」/)).toBeInTheDocument();
  expect(screen.getByText(/共 1 步：按描述 1/)).toBeInTheDocument();
  expect(calls.find((c) => c.path === "/api/act")?.body).toMatchObject({ action: "tap", x: 0, y: 0 });
  expect(img).toHaveAttribute("draggable", "false");
  // 拖动：发滑动，带起点终点
  fireEvent.mouseDown(img, { clientX: 180, clientY: 600, button: 0 });
  fireEvent.mouseUp(img, { clientX: 185, clientY: 200, button: 0 });
  await waitFor(() => expect(calls.filter((c) => c.path === "/api/act").at(-1)?.body).toMatchObject({ action: "drag", x: 360, y: 1200, x2: 370, y2: 400 }));
  await userEvent.click(await screen.findByRole("button", { name: /回放\s*TC-REC-01/ }));
  expect(await screen.findByText("TC-REC-01：回放通过")).toBeInTheDocument();
});

test("录制服务报错时原样显示，不吞掉", async () => {
  serve({ current: OPPO, act: () => Response.json({ error: "设备命令失败：device offline" }, { status: 500 }) });
  render(<RecorderPage />);
  await userEvent.click(await screen.findByRole("button", { name: "返回键" }));
  await waitFor(() => expect(screen.getByText("设备命令失败：device offline")).toBeInTheDocument());
});


test("节点正在用的手机显示「执行任务中」，不能选", async () => {
  serve({ platform: { "15064060": "busy" } });
  render(<RecorderPage />);
  expect(await screen.findByText("执行任务中")).toBeInTheDocument();
  expect(screen.getByText(/等任务跑完再录/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /用这台录制/ })).toBeDisabled();
});

test("录制状态栏：显示正在做什么、步数、时长；节点开始用这台手机时暂停，不再动手机", async () => {
  const calls = serve({ current: OPPO, platform: { "15064060": "busy" } });
  render(<RecorderPage />);
  const bar = await screen.findByRole("status", { name: "录制状态" });
  await waitFor(() => expect(bar).toHaveTextContent("已暂停"));
  expect(bar).toHaveTextContent("正在：等待操作");
  expect(bar).toHaveTextContent(/时长 01:0\d/);
  expect(bar).toHaveTextContent("节点状态：执行任务中");
  expect(screen.getByText(/录制已暂停/)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "返回键" }));
  expect(calls.some((c) => c.path === "/api/act")).toBe(false);
});

test("手机拔掉了：录制暂停", async () => {
  serve({ current: OPPO, devices: [] });
  render(<RecorderPage />);
  expect(await screen.findByText(/手机已断开/)).toBeInTheDocument();
});


test("实时画面：连续取帧并显示帧率；暂停时不再取帧", async () => {
  const calls = serve({ current: OPPO });
  render(<RecorderPage />);
  expect(await screen.findByAltText("手机画面")).toHaveAttribute("src", "blob:frame");
  await waitFor(() => expect(calls.filter((c) => c.path === "/api/frame").length).toBeGreaterThan(2));
  expect(await screen.findByText(/实时 · .* 帧\/秒/)).toBeInTheDocument();
});

test("节点占用时画面暂停：不取帧", async () => {
  const calls = serve({ current: OPPO, platform: { "15064060": "busy" } });
  render(<RecorderPage />);
  expect(await screen.findByText("画面已暂停")).toBeInTheDocument();
  const n = calls.filter((c) => c.path === "/api/frame").length;
  await new Promise((r) => setTimeout(r, 700));
  expect(calls.filter((c) => c.path === "/api/frame").length).toBe(n);
});


test("调试遮罩挡住控件树：显示提示，不高亮", async () => {
  fetchMock.mockImplementation(async (input) => {
    const path = String(input).replace(BASE, "");
    if (path === "/api/devices") return Response.json({ devices: [OPPO], current: { ...OPPO, since: 1, activity: "idle", steps: 0 } });
    if (path === "/api/tree") return Response.json({ w: 720, h: 1604, blocked: true, elements: [el("Close", [0, 0, 720, 1604]), el("Welcome to Hafa", [195, 702, 525, 750])], steps: [], summary: { total: 0, by_desc: 0, by_coord: 0 } });
    if (path === "/api/frame") return new Response(new Uint8Array([0xff, 0xd8]), { headers: { "Content-Type": "image/jpeg" } });
    if (path === "/api/recordings") return Response.json({ recordings: [] });
    return new Response("{}", { status: 404 });
  });
  render(<RecorderPage />);
  expect(await screen.findByText(/调试面板遮罩挡住了控件树/)).toBeInTheDocument();
  const img = await screen.findByAltText("手机画面");
  vi.spyOn(img, "getBoundingClientRect").mockReturnValue({ left: 0, top: 0, width: 360, height: 802, right: 360, bottom: 802, x: 0, y: 0, toJSON: () => ({}) });
  fireEvent.mouseMove(img, { clientX: 180, clientY: 363 });
  expect(document.querySelector(".recorder-hl")).toBeNull();
});


test("没标签的点击：显示「按相对位置」和「像返回箭头」，点「改用返回键」只改脚本", async () => {
  const calls: { path: string; body: unknown }[] = [];
  let steps: StepView[] = [{ kind: "tap", code: 'ui.tap_near("Email Login", -0.27, -0.12, xy=(66, 160))', text: "点击「Email Login」左侧的图标", level: "rel", warns: [], suggest: "back", convertible: true }];
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input).replace(BASE, "");
    calls.push({ path, body: init?.body ? JSON.parse(String(init.body)) : undefined });
    if (path === "/api/devices") return Response.json({ devices: [OPPO], current: { ...OPPO, since: 1, activity: "idle", steps: 1 } });
    if (path === "/api/tree") return Response.json({ w: 1080, h: 2340, elements: [], steps, summary: { total: 1, by_desc: 0, by_rel: 1, by_coord: 0 } });
    if (path === "/api/frame") return new Response(new Uint8Array([0xff, 0xd8]), { headers: { "Content-Type": "image/jpeg" } });
    if (path === "/api/recordings") return Response.json({ recordings: [] });
    if (path === "/api/convert") {
      steps = [{ kind: "back", code: "ui.back()", text: "按返回键（录制时是点击「Email Login」左侧的图标，已改用返回键）", level: "n/a", warns: [], suggest: null, convertible: false }];
      return Response.json({ steps, summary: { total: 1, by_desc: 0, by_rel: 0, by_coord: 0 } });
    }
    return new Response("{}", { status: 404 });
  });
  render(<RecorderPage />);
  expect(await screen.findByText("按相对位置")).toBeInTheDocument();
  expect(screen.getByText("像返回箭头")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: /改用返回键/ }));
  expect(await screen.findByText(/已改用返回键/)).toBeInTheDocument();
  expect(calls.find((c) => c.path === "/api/convert")?.body).toEqual({ index: 0, to: "back" });
  expect(calls.some((c) => c.path === "/api/act")).toBe(false);
});


test("输入密码模式：只发 secret 动作，不带任何文字；提示在手机上自己输入", async () => {
  const calls = serve({ current: OPPO });
  render(<RecorderPage />);
  const img = await screen.findByAltText("手机画面");
  vi.spyOn(img, "getBoundingClientRect").mockReturnValue({ left: 0, top: 0, width: 360, height: 800, right: 360, bottom: 800, x: 0, y: 0, toJSON: () => ({}) });
  await userEvent.click(screen.getByText("输入密码"));
  fireEvent.mouseDown(img, { clientX: 100, clientY: 300, button: 0 });
  fireEvent.mouseUp(img, { clientX: 100, clientY: 300, button: 0 });
  await waitFor(() => expect(calls.find((c) => c.path === "/api/act")?.body).toEqual({ action: "secret", which: "password", x: 200, y: 600 }));
  expect(await screen.findByText(/请在手机上输入密码/)).toBeInTheDocument();
});


test("查看已保存的录制：弹窗里显示文件位置、用例和脚本", async () => {
  serve({ current: OPPO });
  render(<RecorderPage />);
  await userEvent.click(await screen.findByRole("button", { name: /查看\s*TC-REC-01/ }));
  expect(await screen.findByText("录制 TC-REC-01：邮箱登录")).toBeInTheDocument();
  expect(screen.getByText("/x/recordings/TC-REC-01")).toBeInTheDocument();
  expect(screen.getByText('ui.tap("Email Login", xy=(517, 1736))')).toBeInTheDocument();
  expect(screen.getByText("（没有断言）")).toBeInTheDocument();
});


// 这两项流程长（本机保存→取录制内容→存平台），并行跑时 antd 渲染慢，放宽时限
test("保存到平台：先存本机，再把录制服务生成的脚本和用例交给平台，带起始状态和「我是谁」", { timeout: 30000 }, async () => {
  window.localStorage.clear();
  const { rememberUserName } = await import("../src/identity");
  rememberUserName("测试员");
  const calls = serve({ current: OPPO, act: () => Response.json({ steps: [{ kind: "tap", code: 'ui.tap("Email Login")', text: "点击「Email Login」", level: "desc", warns: [] }], summary: { total: 1, by_desc: 1, by_coord: 0 } }) });
  render(<RecorderPage />);
  await userEvent.click(await screen.findByRole("button", { name: "返回键" }));
  await screen.findByText(/点击「Email Login」/);
  await userEvent.click(screen.getByLabelText("起始状态"));
  await userEvent.click(await screen.findByText(/未登录（setup 先退出到欢迎页）/));
  // 本机已有 TC-REC-01：默认编号自动换成下一个空着的（等已有编号加载完）
  await waitFor(() => expect(screen.getByLabelText("编号")).toHaveValue("TC-REC-02"), { timeout: 12000 });
  await userEvent.click(screen.getByRole("button", { name: /保存到平台/ }));
  expect(await screen.findByText(/已保存到平台（TC-REC-02 版本 3）/, {}, { timeout: 12000 })).toBeInTheDocument();
  const order = calls.map((c) => c.path).filter((p) => p === "/api/save" || p.startsWith("/api/recording?") || (p === "/api/projects/hafa/recorded-cases"));
  expect(order.filter((p) => p !== "/api/projects/hafa/recorded-cases" || true)).toContain("/api/recording?code=TC-REC-02");
  const sent = calls.filter((c) => c.path === "/api/projects/hafa/recorded-cases" && c.body).at(-1)!.body as Record<string, unknown>;
  expect(sent).toMatchObject({ code: "TC-REC-02", title: "邮箱登录", start_state: "logged_out", overwrite: false });
});


test("编号已被占用：先提示，不保存；点「覆盖」才带 overwrite 保存", { timeout: 30000 }, async () => {
  window.localStorage.clear();
  const { rememberUserName } = await import("../src/identity");
  rememberUserName("测试员");
  const calls = serve({ current: OPPO, act: () => Response.json({ steps: [{ kind: "back", code: "ui.back()", text: "按返回键", level: "n/a", warns: [] }], summary: { total: 1, by_desc: 0, by_coord: 0 } }) });
  render(<RecorderPage />);
  await userEvent.click(await screen.findByRole("button", { name: "返回键" }));
  await screen.findByText("按返回键");
  const code = screen.getByLabelText("编号");
  await waitFor(() => expect(code).toHaveValue("TC-REC-02"), { timeout: 12000 });   // 已有编号加载完了，才知道 TC-REC-01 被占用
  await userEvent.clear(code);
  await userEvent.type(code, "TC-REC-01");
  await userEvent.click(screen.getByRole("button", { name: /保存到平台/ }));
  expect(await screen.findByText(/本机已经有 TC-REC-01 的录制/, {}, { timeout: 12000 })).toBeInTheDocument();
  expect(calls.some((c) => c.path === "/api/save")).toBe(false);
  await userEvent.click(screen.getByRole("button", { name: /覆盖并保存到平台/ }));
  await waitFor(() => expect(calls.find((c) => c.path === "/api/save")?.body).toMatchObject({ code: "TC-REC-01", overwrite: true }), { timeout: 12000 });
  await waitFor(() => expect(calls.find((c) => c.path === "/api/projects/hafa/recorded-cases" && c.body)?.body)
    .toMatchObject({ code: "TC-REC-01", overwrite: false }));
});

test.each([
  { code: "TC-REC-01", localExists: true },
  { code: "TC-PLATFORM", localExists: false },
])("只存本机时只检查和覆盖本机文件：$code", { timeout: 30000 }, async ({ code, localExists }) => {
  const calls = serve({ current: OPPO, platformCases: [{ code, title: "已有的平台用例" }] });
  render(<RecorderPage />);
  await userEvent.click(await screen.findByRole("button", { name: "返回键" }));
  const codeInput = screen.getByLabelText("编号");
  await waitFor(() => expect(codeInput).toHaveValue("TC-REC-02"));
  fireEvent.change(codeInput, { target: { value: code } });
  await userEvent.click(screen.getByRole("button", { name: "只存本机" }));
  if (localExists) {
    const confirm = await screen.findByRole("button", { name: "覆盖本机录制" });
    expect(screen.queryByRole("button", { name: "覆盖并保存到平台" })).not.toBeInTheDocument();
    expect(calls.some((c) => c.path === "/api/save")).toBe(false);
    await userEvent.click(confirm);
  }
  await screen.findByText(/已保存到本机/);
  expect(calls.filter((c) => c.path === "/api/save").map((c) => c.body))
    .toEqual([expect.objectContaining({ code, overwrite: localExists })]);
  expect(calls.some((c) => c.path === "/api/projects/hafa/recorded-cases" && c.body)).toBe(false);
});
