import { Alert, Button, Card, Empty, Input, Modal, Segmented, Select, Space, Tag, Typography } from "antd";
import { useCallback, useEffect, useRef, useState } from "react";
import { fetchNodes, fetchRecordedCases, saveRecordedCase } from "./api";
import type { StartState } from "./api";
import IdentityHint from "./IdentityHint";
import { forgetUserName, readUserName, rememberUserName, userNameExpiry } from "./identity";
import { useGuardedWrite } from "./useGuardedWrite";
import { START_LABEL } from "./RecordedCasesPage";
import { ACTIVITY_LABEL, DEFAULT_SERVICE, DRAG_MIN, LEVEL_TAG, nextRecordingCode, deviceState, elapsed, pickElement, platformStatusMap, serviceBase, toPhone } from "./recorderLogic";
import type { PhoneDevice, PlatformStatus, Screen, ScreenElement, StepView, Summary } from "./recorderLogic";
import "./recorder.css";

type Mode = "tap" | "input" | "username" | "password" | "assert_at";
type SaveTarget = "local" | "platform";
type SaveConflict = { target: SaveTarget; local: boolean; platform: boolean; message: string };
type Device = { serial?: string; model?: string; since?: number; activity?: string; steps?: number };
const POLL_MS = 3000;
const TREE_MS = 2000;        // 控件树（高亮用）多久更新一次
const FRAME_MIN_MS = 150;    // 两帧之间至少隔这么久：给页面渲染留时间，也别把手机截图服务压满
type Conn = { base: string };
const SERVICE_KEY = "platform.recorder.service";

class RecorderError extends Error {}

/** 调本机录制服务。X-Recorder 头让浏览器先发预检，录制服务只对平台页面放行。设备命令失败等原始错误原样抛给页面显示。 */
async function call<T>(conn: Conn, path: string, body?: unknown): Promise<T> {
  let response: Response;
  try {
    response = await fetch(conn.base + path, {
      method: body === undefined ? "GET" : "POST",
      headers: { "X-Recorder": "1" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new RecorderError("连不上录制服务");
  }
  const data = await response.json().catch(() => ({}));
  if (!response.ok) throw new RecorderError((data as { error?: string }).error ?? `录制服务返回 ${response.status}`);
  return data as T;
}

function savedService(): string {
  try {
    return window.localStorage.getItem(SERVICE_KEY) || DEFAULT_SERVICE;
  } catch {
    return DEFAULT_SERVICE;
  }
}

type Phase = { kind: "checking" } | { kind: "down"; error: string } | { kind: "pick"; devices: PhoneDevice[] } | { kind: "recording"; device: Device; devices: PhoneDevice[] };

export default function RecorderPage() {
  const [address, setAddress] = useState(savedService);
  const [conn, setConn] = useState<Conn | null>(() => { const r = serviceBase(savedService()); return "base" in r ? r : null; });
  const [phase, setPhase] = useState<Phase>({ kind: "checking" });
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const [platform, setPlatform] = useState<Record<string, PlatformStatus>>({});

  const check = useCallback(async (c: Conn | null, quiet = false) => {
    if (!c) return setPhase({ kind: "down", error: "录制服务地址不对" });
    if (!quiet) setPhase({ kind: "checking" });
    try {
      const r = await call<{ devices: PhoneDevice[]; current: Device | null }>(c, "/api/devices");
      setPhase(r.current ? { kind: "recording", device: r.current, devices: r.devices } : { kind: "pick", devices: r.devices });
    } catch (e) {
      setPhase({ kind: "down", error: (e as Error).message });
    }
  }, []);

  // 平台上手机的状态（只读）：哪台正被节点用来跑任务。平台服务没开不影响录制，只是看不到这一项
  const loadPlatform = useCallback(async () => {
    try {
      setPlatform(platformStatusMap(await fetchNodes()));
    } catch {
      setPlatform({});
    }
  }, []);

  useEffect(() => {
    void check(conn);
    void loadPlatform();
    const timer = window.setInterval(() => { void check(conn, true); void loadPlatform(); }, POLL_MS);
    return () => window.clearInterval(timer);
  }, [check, conn, loadPlatform]);

  function applyAddress() {
    const r = serviceBase(address);
    if ("error" in r) return setError(r.error);
    setError("");
    try { window.localStorage.setItem(SERVICE_KEY, r.base); } catch { /* 忽略 */ }
    setConn({ base: r.base });
    void check({ base: r.base });
  }

  async function choose(serial: string) {
    if (!conn) return;
    setBusy(true);
    setError("");
    try {
      await call<{ device: Device }>(conn, "/api/connect", { serial });
      await check(conn, true);   // 用状态接口拿完整的录制状态（开始时间、正在做什么）
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function changePhone() {
    if (!conn) return;
    try { await call(conn, "/api/disconnect", {}); } catch { /* 服务已经停了也一样回到选手机 */ }
    void check(conn);
  }

  if (phase.kind === "recording" && conn) {
    const adb = phase.devices.find((d) => d.serial === phase.device.serial);
    return <Recorder conn={conn} device={phase.device} adbState={adb?.state ?? "missing"} platform={phase.device.serial ? platform[phase.device.serial] : undefined} onChangePhone={() => void changePhone()} />;
  }

  return (
    <div className="recorder-page">
      <h1 className="page-title">录制测试</h1>
      <p className="page-subtitle">选一台手机，在这里点手机画面里的控件，工具替你点到手机上，同时录成脚本和用例。独立使用，不读写平台的用例、任务和脚本。</p>
      {error && <Alert type="error" showIcon message={error} style={{ marginBottom: 12 }} />}
      {phase.kind === "checking" && <Card><Empty description="正在找录制服务…" /></Card>}
      {phase.kind === "down" && (
        <Card title="录制服务没有运行">
          <Alert type="warning" showIcon message={phase.error} style={{ marginBottom: 12 }} />
          <p>在接手机的这台电脑上运行一次（保持终端开着）：</p>
          <pre className="recorder-cmd">cd automation &amp;&amp; .venv/bin/python -m hafa_automation.recorder</pre>
          <Space.Compact style={{ width: "100%" }}>
            <Input aria-label="录制服务地址" value={address} onChange={(e) => setAddress(e.target.value)} onPressEnter={applyAddress} />
            <Button type="primary" onClick={applyAddress}>重新检测</Button>
          </Space.Compact>
        </Card>
      )}
      {phase.kind === "pick" && (
        <Card title="选择手机" extra={<Button onClick={() => void check(conn)}>刷新</Button>}>
          {phase.devices.length ? (
            <div className="recorder-devices">
              {phase.devices.map((d) => {
                const st = deviceState(d, platform[d.serial], null);
                return (
                  <div key={d.serial} className="recorder-device">
                    <div>
                      <div className="recorder-device-name">{d.model || "未知型号"} <Tag color={st.color}>{st.label}</Tag></div>
                      <div className="mono">{d.serial}</div>
                      {st.reason && <Typography.Text type={st.canRecord ? "secondary" : "danger"}>{st.reason}</Typography.Text>}
                    </div>
                    <Button type="primary" disabled={!st.canRecord} loading={busy} onClick={() => void choose(d.serial)}>用这台录制</Button>
                  </div>
                );
              })}
            </div>
          ) : <Empty description="没有找到手机：请用数据线连接并允许 USB 调试，然后点刷新" />}
        </Card>
      )}
    </div>
  );
}

function Recorder({ conn, device, adbState, platform, onChangePhone }: { conn: Conn; device: Device; adbState: string; platform: PlatformStatus | undefined; onChangePhone: () => void }) {
  const [screen, setScreen] = useState<Screen | null>(null);
  const [steps, setSteps] = useState<StepView[]>([]);
  const [summary, setSummary] = useState<Summary>({ total: 0, by_desc: 0, by_coord: 0 });
  const [recordings, setRecordings] = useState<string[]>([]);
  const [mode, setMode] = useState<Mode>("tap");
  const [text, setText] = useState("");
  const [assertText, setAssertText] = useState("");
  const [hover, setHover] = useState<ScreenElement | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [form, setForm] = useState({ code: "TC-REC-01", title: "", preconditions: "" });
  const [startState, setStartState] = useState<StartState>("logged_in");
  const [userName, setUserName] = useState(readUserName);
  const [nameExpires, setNameExpires] = useState(() => userNameExpiry());
  const platformWrite = useGuardedWrite(userName);
  const [platformCodes, setPlatformCodes] = useState<{ code: string; title: string }[]>([]);
  const [conflict, setConflict] = useState<SaveConflict | null>(null);
  const codeTouched = useRef(false);
  const [saved, setSaved] = useState("");
  const [replayMsg, setReplayMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [secretTip, setSecretTip] = useState("");
  type Saved = { code: string; dir: string; script_path: string; script: string; case: { title: string; preconditions: string[]; steps: string[]; expected: { idx: number; text: string }[] } | null };
  const [viewing, setViewing] = useState<Saved | null>(null);
  const img = useRef<HTMLImageElement>(null);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => { const t = window.setInterval(() => setNow(Date.now()), 1000); return () => window.clearInterval(t); }, []);
  // 录制中途节点开始用这台手机跑任务、或手机掉线：暂停所有会动手机的操作
  const paused = platform === "busy" ? "节点开始用这台手机跑任务了，录制已暂停：现在操作会和执行员抢手机。等任务跑完再继续。"
    : adbState !== "device" ? (adbState === "missing" ? "手机已断开（adb 里找不到这台），录制已暂停。重新连上后继续。" : `手机状态是 ${adbState}，录制已暂停。`)
    : "";

  const guard = useCallback(async <T,>(fn: () => Promise<T>): Promise<T | undefined> => {
    setBusy(true);
    setError("");
    try {
      return await fn();
    } catch (e) {
      setError((e as Error).message);
      return undefined;
    } finally {
      setBusy(false);
    }
  }, []);

  const refresh = useCallback(async () => {
    try {
      const s = await call<Screen>(conn, "/api/tree");
      setScreen(s);
      setSteps(s.steps);
      setSummary(s.summary);
    } catch (e) {
      setError((e as Error).message);
    }
  }, [conn]);

  const loadRecordings = useCallback(async () => {
    try {
      const r = await call<{ recordings: string[] }>(conn, "/api/recordings");
      setRecordings(r.recordings);
      // 平台和本机都已有的编号；默认编号取下一个空着的，免得新录的用例顶掉旧的
      let onPlatform: { code: string; title: string }[] = [];
      try { onPlatform = (await fetchRecordedCases("hafa")).map((x) => ({ code: x.code, title: x.title })); } catch { /* 平台没开不影响本机录制 */ }
      setPlatformCodes(onPlatform);
      if (!codeTouched.current) setForm((f) => ({ ...f, code: nextRecordingCode([...r.recordings, ...onPlatform.map((x) => x.code)]) }));
    } catch (e) {
      setError((e as Error).message);
    }
  }, [conn]);

  useEffect(() => {
    void refresh();
    void loadRecordings();
    const timer = window.setInterval(() => void refresh(), TREE_MS);
    return () => window.clearInterval(timer);
  }, [refresh, loadRecordings]);

  // 实时画面：取完一帧马上取下一帧。暂停、页面切到后台时不取
  const [frame, setFrame] = useState<string | null>(null);
  const [fps, setFps] = useState(0);
  const pausedRef = useRef(false);
  pausedRef.current = !!paused;
  useEffect(() => {
    let stop = false;
    let last: string | null = null;
    const sleep = (ms: number) => new Promise((r) => window.setTimeout(r, ms));
    (async () => {
      const times: number[] = [];
      while (!stop) {
        if (pausedRef.current || document.hidden) { await sleep(500); continue; }
        const t0 = Date.now();
        try {
          const r = await fetch(conn.base + "/api/frame", { headers: { "X-Recorder": "1" } });
          if (!r.ok) throw new Error(String(r.status));
          const url = URL.createObjectURL(await r.blob());
          if (stop) { URL.revokeObjectURL(url); break; }
          setFrame(url);
          if (last) URL.revokeObjectURL(last);
          last = url;
          times.push(Date.now());
          while (times.length && times[0] < Date.now() - 3000) times.shift();
          setFps(times.length / 3);
        } catch {
          setFps(0);
          await sleep(1000);   // 取失败（服务停了、手机断了）：慢一点重试，错误由状态轮询显示
        }
        await sleep(Math.max(0, FRAME_MIN_MS - (Date.now() - t0)));
      }
      if (last) URL.revokeObjectURL(last);
    })();
    return () => { stop = true; };
  }, [conn]);

  async function act(body: Record<string, unknown>) {
    if (paused) return setError(paused);
    const state = await guard(() => call<{ steps: StepView[]; summary: Summary }>(conn, "/api/act", body));
    if (!state) return;
    setSteps(state.steps);
    setSummary(state.summary);
    window.setTimeout(() => void refresh(), 600);   // 画面是实时的；控件树在动作后尽快更新一次
  }

  function position(e: { clientX: number; clientY: number }): [number, number] | null {
    if (!img.current || !screen) return null;
    return toPhone(e.clientX, e.clientY, img.current.getBoundingClientRect(), screen);
  }

  const onMove = (e: React.MouseEvent) => {
    const p = position(e);
    // 控件树被调试遮罩挡住时不高亮：树是上一页的，高亮出来是误导
    setHover(p && screen && !screen.blocked ? pickElement(screen.elements, p[0], p[1], screen) : null);
  };
  // 按下记起点，松开时：移动够远 = 在手机上滑动；否则按当前模式点击
  const down = useRef<[number, number] | null>(null);
  const onDown = (e: React.MouseEvent) => { if (e.button === 0) down.current = position(e); };
  const onUp = (e: React.MouseEvent) => {
    const start = down.current;
    down.current = null;
    const end = position(e);
    if (!start || !end) return;
    if (Math.hypot(end[0] - start[0], end[1] - start[1]) >= DRAG_MIN) void act({ action: "drag", x: start[0], y: start[1], x2: end[0], y2: end[1] });
    else if (mode === "username" || mode === "password") {
      // 账号密码：只聚焦输入框、脚本记占位符，真实值由人在手机上自己输入（录制工具不接触）
      void act({ action: "secret", which: mode, x: start[0], y: start[1] });
      setSecretTip(`已聚焦输入框：请在手机上输入${mode === "username" ? "账号" : "密码"}。脚本里只记 {{account.${mode}}}，执行时由节点注入真实值。`);
    } else void act({ action: mode, x: start[0], y: start[1], text });
  };

  async function toBack(index: number) {
    const state = await guard(() => call<{ steps: StepView[]; summary: Summary }>(conn, "/api/convert", { index, to: "back" }));
    if (state) { setSteps(state.steps); setSummary(state.summary); }
  }

  async function undo() {
    const state = await guard(() => call<{ steps: StepView[]; summary: Summary }>(conn, "/api/undo", {}));
    if (state) { setSteps(state.steps); setSummary(state.summary); }
  }

  async function save(target: SaveTarget, confirmed?: SaveConflict) {
    const code = form.code.trim();
    const sameCode = (value: string) => value.toUpperCase() === code.toUpperCase();
    const local = recordings.some(sameCode);
    const platform = target === "platform" && platformCodes.find((c) => sameCode(c.code));
    if (!confirmed && (local || platform)) {
      codeTouched.current = true;
      const clashes = [
        local && `本机已经有 ${code} 的录制`,
        platform && `平台上已有「${platform.title}」，覆盖后旧版本会存进历史`,
      ];
      return setConflict({ target, local, platform: !!platform, message: clashes.filter(Boolean).join("。") });
    }
    setConflict(null);
    const r = await guard(() => call<{ script: string; case: string }>(conn, "/api/save", { ...form, overwrite: confirmed?.local ?? false }));
    if (!r) {
      void loadRecordings();
      return;
    }
    void loadRecordings();
    if (target === "local") {
      setSaved(`已保存到本机：${r.script}`);
      return;
    }
    const rec = await guard(() => call<Saved>(conn, `/api/recording?code=${encodeURIComponent(code)}`));
    if (!rec?.case) return;
    platformWrite.run(async (token) => {
      const res = await saveRecordedCase("hafa", {
        code, title: rec.case!.title, preconditions: rec.case!.preconditions, steps: rec.case!.steps,
        expected: rec.case!.expected, script: rec.script, start_state: startState, overwrite: confirmed?.platform ?? false,
      }, token, userName);
      setSaved(`已保存到平台（${form.code.trim()} 版本 ${res.version}），到「录制用例」里试跑`);
    });
  }

  async function view(code: string) {
    const r = await guard(() => call<Saved>(conn, `/api/recording?code=${encodeURIComponent(code)}`));
    if (r) setViewing(r);
  }

  async function replay(code: string) {
    if (paused) return setError(paused);
    setReplayMsg(null);
    const r = await guard(() => call<{ ok: boolean; message: string }>(conn, "/api/replay", { code }));
    if (r) setReplayMsg({ ok: r.ok, text: `${code}：${r.message}` });
  }

  const box = hover && screen && img.current ? (() => {
    const k = img.current.clientWidth / screen.w;
    return { left: hover.b[0] * k, top: hover.b[1] * k, width: (hover.b[2] - hover.b[0]) * k, height: (hover.b[3] - hover.b[1]) * k };
  })() : null;

  return (
    <div className="recorder-page">
      <div className="recorder-head">
        <h1 className="page-title">录制测试</h1>
        <Space>
          <Tag color={paused ? "red" : "blue"}>{`设备 ${device.serial ?? "?"}（${device.model ?? ""}）`}</Tag>
          <Button onClick={onChangePhone}>换手机</Button>
        </Space>
      </div>
      <div className="recorder-status" role="status" aria-label="录制状态">
        <Tag color={paused ? "red" : "blue"}>{paused ? "已暂停" : "录制中"}</Tag>
        <span>正在：{ACTIVITY_LABEL[device.activity ?? "idle"] ?? device.activity}</span>
        <span>已录 {summary.total} 步</span>
        <span>时长 {device.since ? elapsed(device.since, now) : "--:--"}</span>
        <span>节点状态：{platform === "busy" ? "执行任务中" : platform === "idle" ? "空闲" : "未登记"}</span>
      </div>
      {paused && <Alert type="warning" showIcon message={paused} style={{ marginBottom: 12 }} />}
      {!paused && screen?.blocked && <Alert type="warning" showIcon style={{ marginBottom: 12 }}
        message="App 的调试面板遮罩挡住了控件树（控件树还是上一页的），现在点击只能按坐标记录。先在 App 里关掉调试面板再录。" />}
      {error && <Alert type="error" showIcon closable onClose={() => setError("")} message={error} style={{ marginBottom: 12 }} />}
      <div className="recorder-grid">
        <Card title="手机画面" extra={<Typography.Text type="secondary">{paused ? "画面已暂停" : fps > 0 ? `实时 · ${fps.toFixed(1)} 帧/秒` : "连接画面中…"}</Typography.Text>}>
          {screen && frame ? (
            <div className="recorder-screen">
              <img ref={img} alt="手机画面" src={frame} draggable={false} onDragStart={(e) => e.preventDefault()}
                onMouseMove={onMove} onMouseLeave={() => { setHover(null); down.current = null; }} onMouseDown={onDown} onMouseUp={onUp} />
              {box && <div className="recorder-hl" style={box} aria-hidden="true" />}
            </div>
          ) : <Empty description="正在取手机画面…" />}
        </Card>
        <div className="recorder-side">
          <Card title="操作">
            <Segmented<Mode> value={mode} onChange={setMode} options={[{ label: "点击", value: "tap" }, { label: "输入", value: "input" }, { label: "输入账号", value: "username" }, { label: "输入密码", value: "password" }, { label: "断言（点文字）", value: "assert_at" }]} />
            {secretTip && <Alert style={{ marginTop: 8 }} type="info" showIcon closable onClose={() => setSecretTip("")} message={secretTip} />}
            <Input aria-label="输入文字" style={{ marginTop: 8 }} placeholder="输入模式用：点输入框时输入这段文字（账号密码请用「输入账号」「输入密码」模式）" value={text} onChange={(e) => setText(e.target.value)} />
            <Space.Compact style={{ width: "100%", marginTop: 8 }}>
              <Input aria-label="断言文字" placeholder="手写断言：页面应出现的文字" value={assertText} onChange={(e) => setAssertText(e.target.value)} />
              <Button onClick={() => void act({ action: "assert", text: assertText })}>加断言</Button>
            </Space.Compact>
            <Typography.Paragraph type="secondary" style={{ margin: "8px 0 0" }}>在画面上按住拖动 = 在手机上滑动。</Typography.Paragraph>
            <Space wrap style={{ marginTop: 8 }}>
              {(["up", "down", "left", "right"] as const).map((d) => <Button key={d} onClick={() => void act({ action: "swipe", direction: d })}>{{ up: "上滑", down: "下滑", left: "左滑", right: "右滑" }[d]}</Button>)}
              <Button onClick={() => void act({ action: "back" })}>返回键</Button>
              <Button onClick={() => void undo()} disabled={!steps.length}>撤销上一步记录</Button>
            </Space>
          </Card>
          <Card title={`已录步骤（共 ${summary.total} 步：按描述 ${summary.by_desc}，按控件 ID ${summary.by_id ?? 0}，按文字/提示文字 ${summary.by_text ?? 0}，按相对位置 ${summary.by_rel ?? 0}，按坐标 ${summary.by_coord}）`}>
            {steps.length ? (
              <ol className="recorder-list">
                {steps.map((s, i) => (
                  <li key={i}>
                    {s.text} <Tag color={LEVEL_TAG[s.level]?.color ?? "default"}>{LEVEL_TAG[s.level]?.label ?? (s.kind === "assert" ? "断言" : "动作")}</Tag>
                    {s.suggest === "back" && <Tag color="purple">像返回箭头</Tag>}
                    {s.convertible && <Button size="small" type={s.suggest === "back" ? "primary" : "default"} onClick={() => void toBack(i)}>改用返回键</Button>}
                    {s.warns.map((w) => <div key={w} className="recorder-warn">⚠ {w}</div>)}
                  </li>
                ))}
              </ol>
            ) : <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description="还没有步骤：点左边的手机画面开始录" />}
          </Card>
          <Card title="保存">
            <Space direction="vertical" style={{ width: "100%" }}>
              <Input addonBefore="编号" aria-label="编号" value={form.code} onChange={(e) => { codeTouched.current = true; setConflict(null); setForm({ ...form, code: e.target.value }); }} />
              <Input addonBefore="标题" aria-label="标题" value={form.title} onChange={(e) => setForm({ ...form, title: e.target.value })} />
              <Input.TextArea aria-label="前置条件" rows={3} placeholder="前置条件，每行一条" value={form.preconditions} onChange={(e) => setForm({ ...form, preconditions: e.target.value })} />
              <div>
                <div className="trial-label">试跑时的起始状态</div>
                <Select<StartState> aria-label="起始状态" style={{ width: "100%" }} value={startState} onChange={setStartState}
                  options={(Object.keys(START_LABEL) as StartState[]).map((v) => ({ value: v, label: START_LABEL[v] }))} />
              </div>
              <Input aria-label="我是谁" maxLength={40} placeholder="我是谁（保存到平台要用）" value={userName}
                onChange={(e) => { setUserName(e.target.value); if (rememberUserName(e.target.value)) setNameExpires(userNameExpiry()); }} />
              <IdentityHint userName={userName} expiresAt={nameExpires} nameProblem={platformWrite.error}
                onForget={() => { forgetUserName(); setUserName(""); setNameExpires(null); }} onLogin={() => platformWrite.setError(null)} />
              <Space wrap>
                <Button type="primary" disabled={!steps.length || busy} loading={platformWrite.busy} onClick={() => void save("platform")}>保存到平台</Button>
                <Button disabled={!steps.length || busy} onClick={() => void save("local")}>只存本机</Button>
              </Space>
              {conflict && (
                <Alert type="warning" showIcon message={conflict.message} action={
                  <Space direction="vertical">
                    <Button size="small" danger onClick={() => void save(conflict.target, conflict)}>
                      {conflict.target === "local" ? "覆盖本机录制" : "覆盖并保存到平台"}
                    </Button>
                    <Button size="small" onClick={() => { setConflict(null); codeTouched.current = false; setForm((f) => ({ ...f, code: nextRecordingCode([...recordings, ...platformCodes.map((x) => x.code)]) })); }}>换成新编号</Button>
                  </Space>
                } />
              )}
              {platformWrite.error && <Alert type="error" showIcon message={platformWrite.error} />}
              {saved && <Typography.Text type="success">{saved}</Typography.Text>}
              {platformWrite.dialog}
            </Space>
          </Card>
          <Card title="已保存的录制">
            {recordings.length ? (
              <div className="recorder-saved">
                {recordings.map((c) => (
                  <div key={c} className="recorder-saved-row">
                    <span className="mono">{c}</span>
                    <Space>
                      <Button size="small" onClick={() => void view(c)}>查看 {c}</Button>
                      <Button size="small" loading={busy} onClick={() => void replay(c)}>回放 {c}</Button>
                    </Space>
                  </div>
                ))}
              </div>
            ) : <Typography.Text type="secondary">（还没有）</Typography.Text>}
            <Typography.Paragraph type="secondary" style={{ marginTop: 8, marginBottom: 0 }}>回放从手机当前页面开始，不登录、不开房。含账号密码的步骤本地回放做不了（不注入凭证），要到平台执行时才行。</Typography.Paragraph>
            {replayMsg && <Alert style={{ marginTop: 8 }} type={replayMsg.ok ? "success" : "error"} showIcon message={replayMsg.text} />}
          </Card>
          <Modal open={!!viewing} title={viewing ? `录制 ${viewing.code}${viewing.case ? `：${viewing.case.title}` : ""}` : ""} width={820} footer={null} onCancel={() => setViewing(null)}>
            {viewing && (
              <div className="recorder-view">
                <Typography.Paragraph type="secondary">文件位置：<Typography.Text copyable className="mono">{viewing.dir}</Typography.Text></Typography.Paragraph>
                {viewing.case && (
                  <>
                    <h4>用例</h4>
                    <div><b>前置条件：</b>{viewing.case.preconditions.length ? viewing.case.preconditions.join("；") : "（没写）"}</div>
                    <div><b>步骤：</b></div>
                    <ol>{viewing.case.steps.map((t, i) => <li key={i}>{t}</li>)}</ol>
                    <div><b>预期：</b>{viewing.case.expected.length ? "" : "（没有断言）"}</div>
                    {viewing.case.expected.length > 0 && <ol>{viewing.case.expected.map((e) => <li key={e.idx}>{e.text}</li>)}</ol>}
                  </>
                )}
                <h4>脚本 <Typography.Text type="secondary" className="mono">{viewing.script_path.split("/").pop()}</Typography.Text></h4>
                <Typography.Paragraph copyable={{ text: viewing.script }} style={{ marginBottom: 0 }}>
                  <pre className="recorder-code">{viewing.script}</pre>
                </Typography.Paragraph>
              </div>
            )}
          </Modal>
        </div>
      </div>
    </div>
  );
}
