// 录制页的纯逻辑：录制服务地址、按点击位置认控件。不依赖 React，方便测试。
// 录制页只和本机的录制服务（automation/hafa_automation/recorder）通信，不走平台的 /api，也不读写平台数据。

export type ScreenElement = { d: string; r?: string; t: string; h?: string; c: boolean; b: [number, number, number, number] };
export type StepView = { kind: string; code: string; text: string; level: "desc" | "id" | "text" | "hint" | "rel" | "coord" | "n/a"; warns: string[]; suggest?: "back" | null; convertible?: boolean };
export type Summary = { total: number; by_desc: number; by_id?: number; by_text?: number; by_rel?: number; by_coord: number };
export type Screen = { w: number; h: number; blocked?: boolean; elements: ScreenElement[]; steps: StepView[]; summary: Summary };
export type PhoneDevice = { serial: string; state: string; model: string };

export const DEFAULT_SERVICE = "http://127.0.0.1:8765";
const LOCAL_HOSTS = new Set(["127.0.0.1", "localhost"]);

/** 录制服务地址只能是本机 http（它能点你的手机，不能指到别的机器）。返回规范化后的 origin，不合法返回错误文字。 */
export function serviceBase(text: string): { base: string } | { error: string } {
  let url: URL;
  try {
    url = new URL(text.trim());
  } catch {
    return { error: "地址格式不对，例如 http://127.0.0.1:8765" };
  }
  if (url.protocol !== "http:" || !LOCAL_HOSTS.has(url.hostname)) {
    return { error: "录制服务只能在本机（127.0.0.1 或 localhost）" };
  }
  return { base: url.origin };
}

/** adb 里的设备状态换成给人看的话；只有 device 能录。 */
export function deviceProblem(d: PhoneDevice): string | null {
  if (d.state === "device") return null;
  if (d.state === "unauthorized") return "手机上还没允许 USB 调试，请在手机弹窗里点允许";
  if (d.state === "offline") return "设备离线，请重新插拔数据线";
  return `设备状态：${d.state}`;
}

const area = (b: ScreenElement["b"]) => Math.max(0, b[2] - b[0]) * Math.max(0, b[3] - b[1]);

/** 点 (x, y) 处会被认作的控件：带任意标签（控件 ID、描述、文字、提示文字）的最小控件，都没有才取可点击的最小控件；
 *  铺满屏幕的外层容器不算。和录制服务里 core.pick_element 的规则一致，页面上高亮的就是录进脚本的那个。 */
export function pickElement(elements: ScreenElement[], x: number, y: number, screen: { w: number; h: number }): ScreenElement | null {
  const limit = screen.w * screen.h * 0.4;
  const hit = elements.filter((e) => area(e.b) <= limit && x >= e.b[0] && x <= e.b[2] && y >= e.b[1] && y <= e.b[3]);
  for (const has of [(e: ScreenElement) => !!(e.r || e.d || e.t || e.h), (e: ScreenElement) => e.c]) {
    const pool = hit.filter(has);
    if (pool.length) return pool.reduce((m, e) => (area(e.b) < area(m.b) ? e : m));
  }
  return null;
}

/** 图片上的鼠标位置换算成手机屏幕坐标。 */
export function toPhone(clientX: number, clientY: number, rect: { left: number; top: number; width: number; height: number }, screen: { w: number; h: number }): [number, number] {
  return [Math.round(((clientX - rect.left) * screen.w) / rect.width), Math.round(((clientY - rect.top) * screen.h) / rect.height)];
}

// ---------------------------------------------------------------- 设备状态

/** 平台上（在线节点里）这台手机的状态：busy = 节点正用它跑任务。只读平台数据，录制页不往平台写任何东西。 */
export type PlatformStatus = "idle" | "busy" | "offline";
type NodeLike = { online: boolean; devices: { serial: string; status: PlatformStatus }[] };

/** 汇总所有在线节点里每台手机的状态；同一台出现在多个节点里时 busy 优先。离线节点的记录是旧的，不算。 */
export function platformStatusMap(nodes: NodeLike[]): Record<string, PlatformStatus> {
  const rank: Record<PlatformStatus, number> = { offline: 0, idle: 1, busy: 2 };
  const out: Record<string, PlatformStatus> = {};
  for (const node of nodes) {
    if (!node.online) continue;
    for (const d of node.devices) {
      if (out[d.serial] === undefined || rank[d.status] > rank[out[d.serial]]) out[d.serial] = d.status;
    }
  }
  return out;
}

export type DeviceState = { key: "recording" | "busy" | "blocked" | "idle" | "free"; label: string; color: string; canRecord: boolean; reason?: string };

/** 一台手机在录制页上的状态。顺序：本页正在录 → adb 状态不对 → 节点正在用 → 节点空闲 → 没登记到节点。 */
export function deviceState(d: PhoneDevice, platform: PlatformStatus | undefined, recordingSerial: string | null): DeviceState {
  if (recordingSerial === d.serial) return { key: "recording", label: "录制中", color: "blue", canRecord: true };
  const problem = deviceProblem(d);
  if (problem) return { key: "blocked", label: d.state === "unauthorized" ? "未授权" : "离线", color: "red", canRecord: false, reason: problem };
  if (platform === "busy") return { key: "busy", label: "执行任务中", color: "orange", canRecord: false, reason: "节点正在用这台手机跑任务，录制会和执行员抢手机，等任务跑完再录" };
  if (platform === "idle") return { key: "idle", label: "空闲", color: "green", canRecord: true };
  return { key: "free", label: "可录制", color: "green", canRecord: true, reason: "没有在线节点登记这台手机" };
}

/** 录制服务正在做什么。 */
export const ACTIVITY_LABEL: Record<string, string> = { idle: "等待操作", screen: "取画面中", acting: "执行动作中", replaying: "回放中" };

/** 录制时长 mm:ss（超过一小时显示 h:mm:ss）。 */
export function elapsed(sinceSec: number, nowMs: number): string {
  const s = Math.max(0, Math.floor(nowMs / 1000) - sinceSec);
  const pad = (n: number) => String(n).padStart(2, "0");
  return s >= 3600 ? `${Math.floor(s / 3600)}:${pad(Math.floor(s / 60) % 60)}:${pad(s % 60)}` : `${pad(Math.floor(s / 60))}:${pad(s % 60)}`;
}

/** 识别方式的标签。 */
export const LEVEL_TAG: Record<string, { label: string; color: string }> = {
  desc: { label: "按描述", color: "green" }, id: { label: "按控件 ID", color: "green" }, text: { label: "按文字", color: "cyan" }, hint: { label: "按提示文字", color: "cyan" }, rel: { label: "按相对位置", color: "gold" }, coord: { label: "坐标", color: "red" },
};

/** 按下到松开的移动距离（手机像素）超过这个值算拖动（在手机上滑），否则算点击。 */
export const DRAG_MIN = 20;

// ---------------------------------------------------------------- 录制用例的编辑

/** Python 字符串字面量（JSON 字符串在 Python 里同样合法）。 */
const py = (s: string) => JSON.stringify(s);

/** 在脚本末尾加一条「页面出现某文字」的断言：先等它出现，再写显式 assert（平台脚本校验只认 assert 语句）。 */
export function appendAssertion(script: string, text: string): string {
  const label = text.replace(/\s+/g, " ").trim();
  if (!label) throw new Error("断言文字不能为空");
  const body = script.replace(/\s+$/, "");
  return `${body}\n    # 预期：页面出现「${label}」\n    ui.wait_text(${py(label)}, timeout=15)\n    assert ui.has(${py(label)}), ${py(`页面没有出现「${label}」`)}\n`;
}

/** 预期列表里加一条，编号接着往下排。 */
export function appendExpected(expected: { idx: number; text: string }[], text: string): { idx: number; text: string }[] {
  const label = text.replace(/\s+/g, " ").trim();
  return [...expected, { idx: (expected.at(-1)?.idx ?? 0) + 1, text: `页面出现「${label}」` }];
}

/** 下一个没被占用的录制编号：TC-REC-01、TC-REC-02……（只看 TC-REC-数字 这种格式）。 */
export function nextRecordingCode(taken: string[]): string {
  const used = new Set(taken.map((c) => c.toUpperCase()));
  for (let n = 1; n < 1000; n += 1) {
    const code = `TC-REC-${String(n).padStart(2, "0")}`;
    if (!used.has(code)) return code;
  }
  return `TC-REC-${Date.now()}`;
}
