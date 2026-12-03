import { Alert, Button, Empty, Input, Modal, Popconfirm, Radio, Select, Space, Table, Tag, Typography } from "antd";
import { useCallback, useEffect, useMemo, useState } from "react";
import IdentityHint from "./IdentityHint";
import {
  cancelTrial, createTrial, deleteRecordedCase, fetchAccountIdentities, fetchNodes, fetchRecordedCase, fetchRecordedCases, fetchTrialAccounts,
  fetchRecordedVersions, restoreRecordedVersion, saveRecordedCase, setRecordedStartState,
} from "./api";
import { appendAssertion, appendExpected } from "./recorderLogic";
import type { AccountIdentityOption, NodeView, RecordedCase, RecordedVersion, StartState, TrialAccount, TrialRun, TrialStatus } from "./api";
import { forgetUserName, readUserName, rememberUserName, userNameExpiry } from "./identity";
import { usePolling } from "./usePolling";
import { useGuardedWrite } from "./useGuardedWrite";
import "./recorder.css";

const PROJECT = "hafa";

export const START_LABEL: Record<StartState, string> = { logged_in: "已登录（setup 先用试跑账号登录）", logged_out: "未登录（setup 先退出到欢迎页）", any: "不处理登录（从手机当前状态开始）" };
const START_SHORT: Record<StartState, string> = { logged_in: "已登录", logged_out: "未登录", any: "不处理" };
export const TRIAL_TAG: Record<TrialStatus, { label: string; color: string }> = {
  queued: { label: "排队中", color: "default" }, running: { label: "运行中", color: "processing" }, passed: { label: "通过", color: "success" },
  failed: { label: "失败", color: "error" }, error: { label: "出错", color: "warning" }, cancelled: { label: "已取消", color: "default" },
};

function when(iso: string | null | undefined): string {
  return iso ? new Date(iso).toLocaleString("zh-CN", { hour12: false }) : "";
}

function accountText(t: TrialRun): string {
  if (t.account_mode === "none") return "不用账号";
  const who = t.account_nickname ? `「${t.account_nickname}」` : "";
  return t.account_mode === "identity" ? `按用户类型 ${t.account_identity ?? ""} ${who}`.trim() : `指定账号 ${who}`.trim();
}

export default function RecordedCasesPage() {
  const [userName, setUserName] = useState(readUserName);
  const [expiresAt, setExpiresAt] = useState(() => userNameExpiry());
  const load = useCallback((signal: AbortSignal) => fetchRecordedCases(PROJECT, signal), []);
  const { data: cases, error: loadError, reload } = usePolling(load, 3000);
  const [viewing, setViewing] = useState<string | null>(null);
  const [trialFor, setTrialFor] = useState<RecordedCase | null>(null);
  const write = useGuardedWrite(userName);

  function changeName(value: string) {
    setUserName(value);
    if (rememberUserName(value)) setExpiresAt(userNameExpiry());
  }

  return (
    <div className="recorder-page">
      <h1 className="page-title">录制用例</h1>
      <p className="page-subtitle">在「录制测试」里录好并保存到平台的用例。可以指定自己节点上的手机、选账号试跑；账号密码只在执行节点运行时注入，页面只看到昵称。</p>
      <Space style={{ marginBottom: 12 }} wrap>
        <Input aria-label="我是谁" style={{ width: 260 }} maxLength={40} placeholder="我是谁（你的名字，试跑只能用自己的节点）" value={userName} onChange={(e) => changeName(e.target.value)} />
        <IdentityHint userName={userName} expiresAt={expiresAt} nameProblem={write.error} onForget={() => { forgetUserName(); setUserName(""); setExpiresAt(null); }} onLogin={() => write.setError(null)} />
      </Space>
      {loadError && <Alert type="error" showIcon message={loadError} style={{ marginBottom: 12 }} />}
      {write.error && <Alert type="error" showIcon closable onClose={() => write.setError(null)} message={write.error} style={{ marginBottom: 12 }} />}
      <Table<RecordedCase>
        rowKey="id"
        loading={!cases && !loadError}
        dataSource={cases ?? []}
        pagination={false}
        locale={{ emptyText: <Empty description="还没有录制用例：在「录制测试」里录好后点「保存到平台」" /> }}
        columns={[
          { title: "编号", dataIndex: "code", width: 140, render: (c: string) => <span className="mono">{c}</span> },
          { title: "标题", dataIndex: "title" },
          { title: "起始状态", dataIndex: "start_state", width: 110, render: (s: StartState) => <Tag>{START_SHORT[s]}</Tag> },
          { title: "版本", dataIndex: "version", width: 70 },
          {
            title: "最近试跑", width: 220, render: (_, c) => c.last_trial
              ? <Space size={4}><Tag color={TRIAL_TAG[c.last_trial.status].color}>{TRIAL_TAG[c.last_trial.status].label}</Tag><Typography.Text type="secondary">{when(c.last_trial.requested_at)}</Typography.Text></Space>
              : <Typography.Text type="secondary">还没试跑过</Typography.Text>,
          },
          {
            title: "操作", width: 220, render: (_, c) => (
              <Space>
                <Button size="small" onClick={() => setViewing(c.id)}>查看</Button>
                <Button size="small" type="primary" onClick={() => setTrialFor(c)}>试跑</Button>
                <Popconfirm title={`删除 ${c.code}？试跑记录会一起删掉`} okText="删除" cancelText="不删" onConfirm={() => write.run(async (token) => { await deleteRecordedCase(c.id, token, userName); reload(); })}>
                  <Button size="small" danger>删除</Button>
                </Popconfirm>
              </Space>
            ),
          },
        ]}
      />
      {viewing && <CaseDetail id={viewing} userName={userName} onClose={() => setViewing(null)} onTrial={(c) => { setViewing(null); setTrialFor(c); }} />}
      {trialFor && <TrialDialog recorded={trialFor} userName={userName} onClose={() => setTrialFor(null)} onCreated={(id) => { setTrialFor(null); reload(); setViewing(id); }} />}
      {write.dialog}
    </div>
  );
}

function CaseDetail({ id, userName, onClose, onTrial }: { id: string; userName: string; onClose: () => void; onTrial: (c: RecordedCase) => void }) {
  const load = useCallback((signal: AbortSignal) => fetchRecordedCase(id, signal), [id]);
  const { data, error, reload } = usePolling(load, 2500);
  const write = useGuardedWrite(userName);
  const c = data?.case;
  const [assertText, setAssertText] = useState("");
  const [editing, setEditing] = useState<string | null>(null);
  const [saved, setSaved] = useState("");

  /** 改脚本 / 加断言：按同一编号重新保存（版本 +1），服务端再查一遍编号和明文。 */
  function saveScript(script: string, expected: RecordedCase["expected"], what: string) {
    if (!c) return;
    write.run(async (token) => {
      const r = await saveRecordedCase(PROJECT, { code: c.code, title: c.title, preconditions: c.preconditions, steps: c.steps, expected, script, start_state: c.start_state, overwrite: true }, token, userName);
      setSaved(`${what}，已存为版本 ${r.version}`);
      setEditing(null);
      setAssertText("");
      reload();
    });
  }

  function addAssertion() {
    if (!c) return;
    const text = assertText.trim();
    if (!text) return write.setError("请填断言文字：页面上应该出现的文字，比如登录后首页的「Recommend」");
    saveScript(appendAssertion(c.script, text), appendExpected(c.expected, text), `已加断言「${text}」`);
  }

  return (
    <Modal open width={900} footer={null} onCancel={onClose} title={c ? `${c.code}：${c.title}（版本 ${c.version}）` : "录制用例"}>
      {error && <Alert type="error" showIcon message={error} />}
      {write.error && <Alert type="error" showIcon closable onClose={() => write.setError(null)} message={write.error} style={{ marginBottom: 8 }} />}
      {c && (
        <div className="recorder-view">
          <Space wrap style={{ marginBottom: 8 }}>
            <span>起始状态：</span>
            <Select<StartState> aria-label="起始状态" style={{ width: 300 }} value={c.start_state}
              options={(Object.keys(START_LABEL) as StartState[]).map((s) => ({ value: s, label: START_LABEL[s] }))}
              onChange={(s) => write.run(async (token) => { await setRecordedStartState(c.id, s, token, userName); reload(); })} />
            <Button type="primary" onClick={() => onTrial(c)}>试跑</Button>
          </Space>
          <h4>试跑记录</h4>
          <TrialList trials={data?.trials ?? []} onCancel={(t) => write.run(async (token) => { await cancelTrial(t.id, token, userName); reload(); })} />
          <h4>用例</h4>
          <div><b>前置条件：</b>{c.preconditions.length ? c.preconditions.join("；") : "（没写）"}</div>
          <ol>{c.steps.map((t, i) => <li key={i}>{t}</li>)}</ol>
          <div><b>预期：</b>{c.expected.length ? "" : "（没有断言）"}</div>
          {c.expected.length > 0 && <ol>{c.expected.map((e) => <li key={e.idx}>{e.text}</li>)}</ol>}
          <History id={c.id} current={c.version} userName={userName} onRestored={(v) => { setSaved(`已恢复，存为版本 ${v}`); reload(); }} />
          <h4>加断言</h4>
          <Space.Compact style={{ width: "100%" }}>
            <Input aria-label="断言文字" placeholder="页面上应该出现的文字，比如登录后首页的 Recommend" value={assertText} onChange={(e) => setAssertText(e.target.value)} onPressEnter={addAssertion} />
            <Button onClick={addAssertion} loading={write.busy}>加到脚本末尾</Button>
          </Space.Compact>
          {saved && <Typography.Text type="success">{saved}</Typography.Text>}
          <h4>脚本 {editing === null && <Button size="small" onClick={() => setEditing(c.script)}>编辑脚本</Button>}</h4>
          {editing === null ? (
            <Typography.Paragraph copyable={{ text: c.script }} style={{ marginBottom: 0 }}><pre className="recorder-code">{c.script}</pre></Typography.Paragraph>
          ) : (
            <Space direction="vertical" style={{ width: "100%" }}>
              <Typography.Text type="secondary" id="recorded-script-syntax">
                保留 <code>import pytest</code> 和一个以 <code>test_</code> 开头、接收 <code>ui</code> 参数的函数，用 <code>@pytest.mark.case("{c.code}")</code> 标记。
                试跑只执行逐行列出的 UI 动作和 <code>assert ui.has("预期文字")</code> 断言。参数直接写文字、数字、布尔值或一对坐标。
              </Typography.Text>
              <Input.TextArea aria-label="脚本内容" aria-describedby="recorded-script-syntax" className="recorder-code" autoSize={{ minRows: 10, maxRows: 30 }} value={editing} onChange={(e) => setEditing(e.target.value)} spellCheck={false} />
              <Typography.Text type="secondary">账号密码只能写占位符 {"{{account.username}}"} / {"{{account.password}}"}；保存后版本 +1。上面「用例」里的步骤文字不会跟着改。</Typography.Text>
              <Space>
                <Button type="primary" loading={write.busy} onClick={() => saveScript(editing, c.expected, "脚本已保存")}>保存脚本</Button>
                <Button onClick={() => setEditing(null)}>取消</Button>
              </Space>
            </Space>
          )}
        </div>
      )}
      {write.dialog}
    </Modal>
  );
}

function History({ id, current, userName, onRestored }: { id: string; current: number; userName: string; onRestored: (version: number) => void }) {
  const [rows, setRows] = useState<RecordedVersion[] | null>(null);
  const write = useGuardedWrite(userName);
  useEffect(() => {
    const ac = new AbortController();
    fetchRecordedVersions(id, ac.signal).then(setRows).catch(() => { if (!ac.signal.aborted) setRows([]); });
    return () => ac.abort();
  }, [id, current]);
  if (!rows?.length) return null;
  return (
    <>
      <h4>历史版本</h4>
      {write.error && <Alert type="error" showIcon message={write.error} style={{ marginBottom: 8 }} />}
      <div className="trial-list">
        {rows.map((v) => (
          <div key={v.version} className="trial-row">
            <Space wrap>
              <Tag>版本 {v.version}</Tag>
              <b>{v.title}</b>
              <span>{START_SHORT[v.start_state]}起步</span>
              <Typography.Text type="secondary">{when(v.saved_at)}{v.saved_by ? ` · ${v.saved_by}` : ""}</Typography.Text>
              <Popconfirm title={`恢复成版本 ${v.version}「${v.title}」？当前版本会存进历史，不会丢`} okText="恢复" cancelText="不恢复"
                onConfirm={() => write.run(async (token) => { const r = await restoreRecordedVersion(id, v.version, token, userName); onRestored(r.version); })}>
                <Button size="small">恢复成这个版本</Button>
              </Popconfirm>
            </Space>
            <details><summary>脚本</summary><pre className="recorder-code">{v.script}</pre></details>
          </div>
        ))}
      </div>
      {write.dialog}
    </>
  );
}

function TrialList({ trials, onCancel }: { trials: TrialRun[]; onCancel: (t: TrialRun) => void }) {
  if (!trials.length) return <Typography.Text type="secondary">还没试跑过</Typography.Text>;
  return (
    <div className="trial-list">
      {trials.map((t) => (
        <div key={t.id} className="trial-row">
          <Space wrap>
            <Tag color={TRIAL_TAG[t.status].color}>{TRIAL_TAG[t.status].label}</Tag>
            <span>{when(t.requested_at)}</span>
            <span className="mono">手机 {t.serial}</span>
            <span>{accountText(t)}</span>
            <span>{START_SHORT[t.start_state]}起步</span>
            {t.duration_ms != null && <span>耗时 {(t.duration_ms / 1000).toFixed(1)} 秒</span>}
            {t.requested_by && <Typography.Text type="secondary">{t.requested_by} 发起</Typography.Text>}
            {t.status === "queued" && <Button size="small" onClick={() => onCancel(t)}>取消</Button>}
          </Space>
          {t.detail && <pre className="trial-detail">{t.detail}</pre>}
          {t.output && t.output !== t.detail && (
            <details><summary>原始输出（已脱敏）</summary><pre className="recorder-code">{t.output}</pre></details>
          )}
        </div>
      ))}
    </div>
  );
}

type Mode = "none" | "identity" | "account";

function TrialDialog({ recorded, userName, onClose, onCreated }: { recorded: RecordedCase; userName: string; onClose: () => void; onCreated: (caseId: string) => void }) {
  const [nodes, setNodes] = useState<NodeView[] | null>(null);
  const [identities, setIdentities] = useState<AccountIdentityOption[]>([]);
  const [accounts, setAccounts] = useState<TrialAccount[]>([]);
  const [nodeId, setNodeId] = useState<string>();
  const [serial, setSerial] = useState<string>();
  const needsAccount = recorded.start_state === "logged_in" || recorded.script.includes("{{account.");
  const [mode, setMode] = useState<Mode>(needsAccount ? "identity" : "none");
  const [identity, setIdentity] = useState<string>();
  const [accountId, setAccountId] = useState<string>();
  const [loadError, setLoadError] = useState("");
  const write = useGuardedWrite(userName);

  useEffect(() => {
    const ac = new AbortController();
    Promise.all([fetchNodes(ac.signal), fetchAccountIdentities(userName, ac.signal), fetchTrialAccounts(PROJECT, ac.signal)])
      .then(([n, ids, accs]) => {
        setNodes(n);
        setIdentities(ids.options);
        setAccounts(accs);
        // 默认选自己的在线节点（只有一个时）
        const mine = n.filter((x) => x.online && x.owner && x.owner === userName.trim());
        if (mine.length === 1) setNodeId(mine[0].node_id);
      })
      .catch((e) => { if (!ac.signal.aborted) setLoadError(e instanceof Error ? e.message : String(e)); });
    return () => ac.abort();
  }, [userName]);

  const node = nodes?.find((n) => n.node_id === nodeId);
  const usableAccounts = useMemo(() => accounts.filter((a) => a.status !== "quarantined" && (!a.device_serial || a.device_serial === serial)), [accounts, serial]);
  const problem = !nodeId ? "请选择节点" : !serial ? "请选择手机" : mode === "identity" && !identity ? "请选择用户类型" : mode === "account" && !accountId ? "请选择账号"
    : needsAccount && mode === "none" ? "这条用例要用账号（起始状态是已登录，或脚本里要输入账号密码）" : "";

  function submit() {
    if (problem) return write.setError(problem);
    write.run(async (token) => {
      await createTrial(recorded.id, { node_id: nodeId!, serial: serial!, account_mode: mode, account_identity: mode === "identity" ? identity : undefined, account_id: mode === "account" ? accountId : undefined }, token, userName);
      onCreated(recorded.id);
    });
  }

  return (
    <Modal open title={`试跑 ${recorded.code}：${recorded.title}`} okText="开始试跑" cancelText="取消" onOk={submit} onCancel={onClose} confirmLoading={write.busy} width={620}>
      {loadError && <Alert type="error" showIcon message={loadError} style={{ marginBottom: 8 }} />}
      <Space direction="vertical" style={{ width: "100%" }}>
        <div>
          <div className="trial-label">节点（只能用自己的节点）</div>
          <Select aria-label="节点" style={{ width: "100%" }} value={nodeId} loading={!nodes} placeholder="选择节点"
            onChange={(v) => { setNodeId(v); setSerial(undefined); }}
            options={(nodes ?? []).map((n) => ({
              value: n.node_id,
              disabled: !n.online,
              label: `${n.owner ? `${n.owner} 的节点` : "无属主节点"} · ${n.node_id.slice(0, 8)} · ${n.online ? `在线，${n.devices.length} 台手机` : "离线"}`,
            }))} />
        </div>
        <div>
          <div className="trial-label">手机</div>
          <Select aria-label="手机" style={{ width: "100%" }} value={serial} disabled={!node} placeholder="选择手机" onChange={setSerial}
            options={(node?.devices ?? []).map((d) => ({
              value: d.serial,
              disabled: d.status === "offline",
              label: `${d.model ?? "未知型号"} · ${d.serial} · ${d.status === "idle" ? "空闲" : d.status === "busy" ? "忙（会排队等空闲）" : "离线"}`,
            }))} />
        </div>
        <div>
          <div className="trial-label">起始状态</div>
          <Typography.Text>{START_LABEL[recorded.start_state]}</Typography.Text>
          <Typography.Text type="secondary">（在「查看」里可以改）</Typography.Text>
        </div>
        <div>
          <div className="trial-label">账号</div>
          <Radio.Group value={mode} onChange={(e) => setMode(e.target.value)}>
            <Radio value="none" disabled={needsAccount}>不用账号</Radio>
            <Radio value="identity">按用户类型自动选一个</Radio>
            <Radio value="account">指定账号</Radio>
          </Radio.Group>
          {mode === "identity" && (
            <Select aria-label="用户类型" style={{ width: "100%", marginTop: 8 }} value={identity} onChange={setIdentity} placeholder="选择用户类型"
              options={identities.map((i) => ({ value: i.code, label: `${i.name}（${i.code}）` }))} />
          )}
          {mode === "account" && (
            <Select aria-label="账号" style={{ width: "100%", marginTop: 8 }} value={accountId} onChange={setAccountId} placeholder="选择账号（只显示昵称）" showSearch optionFilterProp="label"
              options={usableAccounts.map((a) => ({
                value: a.id,
                label: `${a.nickname || `未命名账号 ${a.id.slice(0, 8)}`}${a.identities.length ? ` · ${a.identities.join("、")}` : ""}${a.status === "idle" ? "" : `（${a.status === "leased" ? "正被占用，会排队等" : a.status}）`}`,
              }))} />
          )}
          <Typography.Paragraph type="secondary" style={{ margin: "6px 0 0" }}>账号密码只在执行节点运行时注入到脚本的 {"{{account.xxx}}"}，不会出现在页面、日志和试跑记录里。</Typography.Paragraph>
        </div>
        {write.error && <Alert type="error" showIcon message={write.error} />}
      </Space>
      {write.dialog}
    </Modal>
  );
}
