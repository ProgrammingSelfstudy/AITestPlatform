import { Alert, Button, Input, InputNumber, Select, Tag } from "antd";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  answerGroupAction, bindGroupMember, confirmGroupAction, dismissGroupAction, controlGroup, createGroup, evidenceUrl, fetchGroup, fetchGroups, fetchNodeRoles, fetchNodes, fetchRun, fetchServerRoles, postGroupMessage,
  type GroupAction, type GroupControl, type GroupEvidence, type GroupMember, type GroupMessage, type GroupView,
} from "./api";
import GenerateDialog from "./GenerateDialog";
import { useRememberedUserName } from "./identity";
import { formatTime } from "./runUi";
import { usePolling } from "./usePolling";
import "./groups.css";


const STAGES: [string, string][] = [
  ["discover", "摸底"], ["walkthrough", "走查"], ["questions", "疑问清单"], ["assign", "分工出用例"],
  ["review", "互审"], ["approve", "批准"], ["execute", "执行"], ["report", "汇报"],
];

const ACTION_LABEL: Record<string, string> = {
  ask_chairman: "问主席", rebut: "反驳", rule: "裁决", escalate: "上交", update_dossier: "改档案", read_req: "读需求", search_chat: "翻记录",
  read_case: "读用例", close_stage: "结束阶段", request_walkthrough: "手机走查", assign: "分工", finish_task: "交差", report: "汇报",
  generate_cases: "生成用例", run_tests: "发起测试",
};
const STATUS_LABEL: Record<GroupAction["status"], string> = { pending: "进行中", confirmed: "已完成", dismissed: "已忽略", failed: "没做成", rejected: "核对不通过" };
const TASK_LABEL = { open: "待办", running: "生成中", done: "完成", failed: "没做成" } as const;

/** 动作参数里给人看的那一句 */
function actionText(a: GroupAction): string {
  const s = (key: string) => (typeof a.args[key] === "string" ? (a.args[key] as string) : "");
  if (a.kind === "assign") return `${s("to")}：${s("task")}`;
  if (a.kind === "update_dossier") return `${s("field")}${s("note") ? `（${s("note")}）` : ""}`;
  if (a.kind === "rebut") return s("reason");
  return s("question") || s("goal") || s("decision") || s("summary") || s("reason") || s("result") || s("query");
}

/** 等主席回答的动作：提的问题，或交到主席这里的上交 */
const waitsForChair = (a: GroupAction) => a.status === "pending" && (a.kind === "ask_chairman" || (a.kind === "escalate" && a.args.to === "chair"));

const PROPOSALS = ["generate_cases", "run_tests"];
/** 等主席确认的提议：AI 只能提，主席点确认才执行 */
const waitsForConfirm = (a: GroupAction) => a.status === "pending" && PROPOSALS.includes(a.kind);

export type Decide = (action: string, choice: "confirm" | "dismiss") => Promise<boolean>;

export default function GroupChat({ moduleId }: { moduleId: string }) {
  const { name: userName } = useRememberedUserName();
  const me = userName.trim();
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const lock = useRef(false);
  const [generateFor, setGenerateFor] = useState<string | null>(null);

  const load = useCallback(
    async (signal: AbortSignal): Promise<{ view: GroupView | null }> => {
      const list = await fetchGroups(signal);
      const found = list.find((g) => g.module_id === moduleId);
      return { view: found ? await fetchGroup(found.id, signal) : null };
    },
    [moduleId],
  );
  const { data, error: loadError, reload } = usePolling(load, 2000);
  const view = data?.view ?? null;
  const mine = view !== null && view.creator === me;

  /** 所有写操作走这里：同时只做一件，失败原样显示。返回是否成功 */
  async function act(work: () => Promise<void>): Promise<boolean> {
    if (lock.current) return false;
    lock.current = true;
    setBusy(true);
    setError(null);
    try {
      await work();
      return true;
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      return false;
    } finally {
      lock.current = false;
      setBusy(false);
      reload();
    }
  }

  return (
    <div className="grp-page">
      {loadError && <Alert type="error" showIcon title="无法读取群聊" description={loadError} />}
      {error && <Alert type="error" showIcon title="没有成功" description={<span className="grp-wrap">{error}</span>} closable onClose={() => setError(null)} />}

      {data && !view && (
        <div className="grp-card grp-empty">
          <p>这个模块还没有群。组建后给 AI 成员绑上模型、给预算，它们才会开始讨论。</p>
          <Button type="primary" disabled={!me || busy} onClick={() => void act(() => createGroup({ module_id: moduleId }, me))}>组建模块群</Button>
          {!me && <p className="grp-muted">请先在右上角登录。</p>}
        </div>
      )}

      {view && (
        <>
          <Status view={view} />
          {!mine && <Alert type="info" showIcon title={`这个群是 ${view.creator} 建的`} description="你能看，但只有建群人能发言、开停和绑模型（用的是建群人的节点和额度）。" />}
          <Controls view={view} mine={mine} busy={busy} onControl={(c) => act(() => controlGroup(view.id, c, me))} />
          <div className="grp-layout">
            <div className="grp-main">
              <Messages view={view} mine={mine} busy={busy} onAnswer={(a, text) => act(() => answerGroupAction(view.id, a, text, me))}
                onDecide={(a, choice) => act(async () => {
                  if (choice === "dismiss") return dismissGroupAction(view.id, a, me);
                  const done = await confirmGroupAction(view.id, a, me);
                  if (done.next?.open_generate) setGenerateFor(done.next.open_generate.module);
                })} />
              <Composer view={view} disabled={!mine || busy} onSend={(text, mentions) => act(() => postGroupMessage(view.id, text, mentions, me))} />
            </div>
            <aside className="grp-side">
              <Members view={view} mine={mine} busy={busy} me={me} onBind={(member, binding) => void act(() => bindGroupMember(view.id, member, binding, me))} />
              <Dossier view={view} />
              <Progress view={view} />
            </aside>
          </div>
        </>
      )}
      {generateFor !== null && <GenerateDialog initialModule={generateFor} onClose={() => setGenerateFor(null)} />}
    </div>
  );
}

function nameOf(view: GroupView, id: string | null): string {
  return view.members.find((m) => m.id === id)?.name ?? "系统";
}

function Status({ view }: { view: GroupView }) {
  return (
    <div className="grp-card">
      <ol className="grp-stages" aria-label="阶段">
        {STAGES.map(([key, label]) => (
          <li key={key} className={key === view.stage ? "is-current" : ""} aria-current={key === view.stage ? "step" : undefined}>{label}</li>
        ))}
      </ol>
      <div className="grp-state" role="status">
        {view.speaking ? `${nameOf(view, view.speaking)} 正在发言…` : view.status === "active" ? "自动推进中" : `已停住${view.pause_reason ? `：${view.pause_reason}` : ""}`}
      </div>
    </div>
  );
}

function Meter({ label, used, budget, unit }: { label: string; used: number; budget: number; unit?: string }) {
  const full = budget > 0 && used >= budget;
  const text = budget === 0 ? "未给预算" : `${unit ? used.toFixed(2) : used} / ${budget}${unit ?? ""}`;
  return (
    <div className={`grp-meter${full ? " is-full" : ""}`}>
      <span>{label}</span>
      <progress aria-label={label} max={budget || 1} value={Math.min(used, budget)} />
      <span className="grp-meter-text">{text}</span>
    </div>
  );
}

function Controls({ view, mine, busy, onControl }: { view: GroupView; mine: boolean; busy: boolean; onControl: (c: GroupControl) => Promise<boolean> }) {
  // 只提交改过的预算：没动的保持服务端现值
  const [edit, setEdit] = useState<Partial<GroupControl>>({});
  const fields: [keyof GroupControl & `budget_${string}`, string, number][] = [
    ["budget_turns", "发言轮数上限", view.budget_turns],
    ["budget_walkthroughs", "走查次数上限", view.budget_walkthroughs],
    ["budget_casegen", "出用例次数上限", view.budget_casegen],
    ["budget_api_usd", "OpenAI 上限（美元）", view.budget_api_usd],
  ];
  async function send(control: GroupControl) {
    if (await onControl({ ...edit, ...control })) setEdit({});
  }
  return (
    <div className="grp-card">
      <div className="grp-meters">
        <Meter label="发言轮数" used={view.used_turns} budget={view.budget_turns} />
        <Meter label="手机走查" used={view.used_walkthroughs} budget={view.budget_walkthroughs} />
        <Meter label="出用例" used={view.used_casegen} budget={view.budget_casegen} />
        <Meter label="OpenAI 花费" used={view.api_spent_usd} budget={view.budget_api_usd} unit=" 美元" />
      </div>
      {mine && (
        <div className="grp-controls">
          {fields.map(([key, label, current]) => (
            <label key={key}>
              <span>{label}</span>
              <InputNumber aria-label={label} min={0} value={(edit[key] as number | undefined) ?? current} onChange={(v) => setEdit((old) => ({ ...old, [key]: v ?? 0 }))} />
            </label>
          ))}
          <label>
            <span>阶段</span>
            <Select aria-label="切换阶段" value={view.stage} disabled={busy} onChange={(stage) => void send({ run: view.status === "active", stage })} options={STAGES.map(([value, label]) => ({ value, label }))} />
          </label>
          <div className="grp-buttons">
            <Button type="primary" disabled={busy} onClick={() => void send({ run: true })}>{view.status === "active" ? "保存并推进" : "继续推进"}</Button>
            <Button disabled={busy || view.status !== "active"} onClick={() => void send({ run: false })}>暂停</Button>
          </div>
        </div>
      )}
    </div>
  );
}

function Messages({ view, mine, busy, onAnswer, onDecide }: { view: GroupView; mine: boolean; busy: boolean; onAnswer: (action: string, text: string) => Promise<boolean>; onDecide: Decide }) {
  const bottom = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    bottom.current?.scrollIntoView?.({ block: "nearest" });
  }, [view.messages.length]);
  const chairs = new Set(view.members.filter((m) => m.post === "chair").map((m) => m.id));
  return (
    <section className="grp-chat" aria-label="群消息" aria-live="polite">
      {view.messages.length === 0 && <div className="grp-muted grp-center">还没有消息。绑好模型、给了发言预算后，@ 一位成员开个头。</div>}
      {view.messages.map((m) => (
        <Message key={m.id} view={view} message={m} toChair={m.mentions.some((id) => chairs.has(id))}
          actions={view.actions.filter((a) => a.message_id === m.id)} mine={mine} busy={busy} onAnswer={onAnswer} onDecide={onDecide} />
      ))}
      <div ref={bottom} />
    </section>
  );
}

function Message({ view, message, toChair, actions, mine, busy, onAnswer, onDecide }: { view: GroupView; message: GroupMessage; toChair: boolean; actions: GroupAction[]; mine: boolean; busy: boolean; onAnswer: (action: string, text: string) => Promise<boolean>; onDecide: Decide }) {
  const author = view.members.find((m) => m.id === message.author_id);
  const who = message.author_kind === "system" ? "系统" : author ? `${author.name}${author.name === author.post_label ? "" : `（${author.post_label}）`}` : "已离开的成员";
  const cls = ["grp-msg", `is-${message.author_kind}`, toChair ? "is-to-chair" : "", message.is_error ? "is-error" : ""].filter(Boolean).join(" ");
  return (
    <article className={cls}>
      <div className="grp-meta">
        <strong>{who}</strong>
        <span>{formatTime(message.created_at)}</span>
        {message.mentions.map((id) => <span key={id} className="grp-at">@{nameOf(view, id)}</span>)}
      </div>
      <div className="grp-text">{message.text}</div>
      {message.evidence.length > 0 && <Evidence items={message.evidence} />}
      {actions.length > 0 && (
        <ul className="grp-actions">
          {actions.map((a) => (
            <li key={a.id}>
              <Tag>{ACTION_LABEL[a.kind] ?? a.kind}</Tag>
              <span className="grp-wrap">{actionText(a)}</span>
              <span className={`grp-status is-${a.status}`}>{`${waitsForChair(a) ? "等主席回答" : waitsForConfirm(a) ? "等主席确认" : STATUS_LABEL[a.status]}${a.args.blocking === true && a.status === "pending" ? "（阻塞）" : ""}`}</span>
              {a.result && <div className="grp-muted grp-wrap">{a.result}</div>}
              {mine && waitsForChair(a) && <Answer busy={busy} onSend={(text) => onAnswer(a.id, text)} />}
              {mine && waitsForConfirm(a) && (
                <div className="grp-answer">
                  <Button type="primary" size="small" disabled={busy} onClick={() => void onDecide(a.id, "confirm")}>确认执行</Button>
                  <Button size="small" disabled={busy} onClick={() => void onDecide(a.id, "dismiss")}>忽略</Button>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </article>
  );
}

function Answer({ busy, onSend }: { busy: boolean; onSend: (text: string) => Promise<boolean> }) {
  const [text, setText] = useState("");
  return (
    <div className="grp-answer">
      <Input.TextArea aria-label="回答" autoSize={{ minRows: 1, maxRows: 6 }} maxLength={4000} value={text} onChange={(e) => setText(e.target.value)} placeholder="在这里回答，回答会 @ 提问人" />
      <Button type="primary" size="small" disabled={busy || !text.trim()} onClick={() => void onSend(text.trim()).then((ok) => ok && setText(""))}>回答</Button>
    </div>
  );
}

function Evidence({ items }: { items: GroupEvidence[] }) {
  const texts = items.filter((i): i is string => typeof i === "string");
  return (
    <div className="grp-evidence">
      {texts.length > 0 && <div className="grp-muted grp-wrap">证据：{texts.join("、")}</div>}
      {items.map((item, i) => {
        if (typeof item === "string") return null;
        if (item.run_id) return <Shots key={i} runId={item.run_id} shots={item.shots ?? []} />;
        if (item.cases?.length) return <div key={i} className="grp-muted grp-wrap">用例：{item.cases.join("、")}</div>;
        return null;
      })}
    </div>
  );
}

/** 走查截图：点开才取执行详情（带有时效的图片地址） */
function Shots({ runId, shots }: { runId: string; shots: { step: number; file: string }[] }) {
  const [urls, setUrls] = useState<{ step: number; url: string }[] | null>(null);
  const [error, setError] = useState("");
  async function open() {
    setError("");
    try {
      const run = await fetchRun(runId);
      setUrls(shots.flatMap((s) => {
        const url = evidenceUrl(run, s.file.replace(/^shots\//, ""));
        return url ? [{ step: s.step, url }] : [];
      }));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }
  return (
    <div>
      {shots.length > 0 && !urls && <Button size="small" onClick={() => void open()}>看走查截图（{shots.length}）</Button>}
      <a className="grp-link" href={`#/runs/${runId}`}>执行详情</a>
      {error && <div className="grp-muted">{error}</div>}
      {urls && urls.length === 0 && <div className="grp-muted">截图还没传上来，或已经清理掉了</div>}
      {urls && (
        <div className="grp-shots">
          {urls.map((s) => (
            <a key={s.step} href={s.url} target="_blank" rel="noreferrer">
              <img src={s.url} alt={`步骤 ${s.step} 截图`} loading="lazy" />
              <span>步骤 {s.step}</span>
            </a>
          ))}
        </div>
      )}
    </div>
  );
}

function Composer({ view, disabled, onSend }: { view: GroupView; disabled: boolean; onSend: (text: string, mentions: string[]) => Promise<boolean> }) {
  const [text, setText] = useState("");
  const [mentions, setMentions] = useState<string[]>([]);
  async function send() {
    if (!text.trim() || disabled) return;
    if (await onSend(text.trim(), mentions)) {
      setText("");
      setMentions([]);
    }
  }
  return (
    <footer className="grp-composer">
      <Select mode="multiple" aria-label="@ 谁" placeholder="@ 谁（被 @ 的人先发言）" value={mentions} onChange={setMentions} disabled={disabled}
        options={view.members.filter((m) => m.kind === "ai").map((m) => ({ value: m.id, label: m.name }))} />
      <div className="grp-send">
        <Input.TextArea aria-label="在群里说" autoSize={{ minRows: 2, maxRows: 8 }} maxLength={4000} value={text} disabled={disabled} onChange={(e) => setText(e.target.value)}
          placeholder="以主席身份发言（回车发送，Shift+回车换行）。账号只写占位符 {{account.xxx}}"
          onPressEnter={(e) => { if (!e.shiftKey) { e.preventDefault(); void send(); } }} />
        <Button type="primary" disabled={disabled || !text.trim()} onClick={() => void send()}>发送</Button>
      </div>
    </footer>
  );
}

interface Choice { value: string; label: string }

function Members({ view, mine, busy, me, onBind }: { view: GroupView; mine: boolean; busy: boolean; me: string; onBind: (member: string, binding: { node_role_id?: string; server_role_id?: string }) => void }) {
  // 可绑的模型：节点上的角色 + 服务端角色（OpenAI API）
  const load = useCallback(
    async (signal: AbortSignal): Promise<Choice[]> => {
      if (!mine) return [];
      const choices = new Map<string, string>();
      const nodes = (await fetchNodes(signal)).filter((n) => n.online);
      for (const node of nodes) {
        for (const role of (await fetchNodeRoles(node.node_id, me, signal)).roles) {
          choices.set(`node:${role.id}`, `节点：${role.name}${role.check.status === "ok" ? "" : "（未检测通过）"}`);
        }
      }
      for (const role of await fetchServerRoles(signal)) choices.set(`server:${role.id}`, `OpenAI：${role.name}`);
      return [...choices].map(([value, label]) => ({ value, label }));
    },
    [mine, me],
  );
  const { data: choices, error } = usePolling(load, 10000);
  const bound = (m: GroupMember) => (m.node_role_id ? `node:${m.node_role_id}` : m.server_role_id ? `server:${m.server_role_id}` : undefined);
  return (
    <section className="grp-card" aria-label="成员">
      <h3>成员</h3>
      {error && <div className="grp-muted">读不到可绑的角色：{error}</div>}
      <ul className="grp-list">
        {view.members.map((m) => (
          <li key={m.id}>
            <div title={m.duty}><strong>{m.name}</strong> <span className="grp-muted">{m.kind === "human" ? "主席（真人）" : m.post_label}</span></div>
            {m.kind === "ai" && mine && (
              <Select aria-label={`${m.name}的模型`} placeholder="还没绑模型（不会发言）" allowClear disabled={busy} value={bound(m)} options={choices ?? []}
                onChange={(v?: string) => onBind(m.id, !v ? {} : v.startsWith("node:") ? { node_role_id: v.slice(5) } : { server_role_id: v.slice(7) })} />
            )}
            {m.kind === "ai" && !mine && <div className="grp-muted">{bound(m) ? "已绑模型" : "还没绑模型"}</div>}
          </li>
        ))}
      </ul>
    </section>
  );
}

function Dossier({ view }: { view: GroupView }) {
  const d = view.dossier;
  return (
    <section className="grp-card" aria-label="模块档案">
      <h3>{`档案${d ? ` v${d.version}` : ""}`}</h3>
      {!d && <div className="grp-muted">还没有结论。群聊是过程，定下来的事由组长写进档案。</div>}
      {d && (
        <dl className="grp-dossier">
          {Object.entries(d.content).map(([field, value]) => (
            <div key={field}>
              <dt>{field}{field in d.disputed && <Tag color="orange">有争议</Tag>}</dt>
              <dd>{typeof value === "string" ? value : JSON.stringify(value, null, 1)}</dd>
            </div>
          ))}
        </dl>
      )}
      {view.dossier_history.length > 0 && (
        <details>
          <summary>改动记录（{view.dossier_history.length}）</summary>
          <ul className="grp-list">
            {view.dossier_history.map((h) => <li key={h.version} className="grp-muted grp-wrap">v{h.version} {nameOf(view, h.author_id)}：{h.note || "（没写原因）"}</li>)}
          </ul>
        </details>
      )}
    </section>
  );
}

function Progress({ view }: { view: GroupView }) {
  if (!view.tasks.length && !view.walkthroughs.length && !view.summaries.length) return null;
  const label = new Map(STAGES);
  return (
    <section className="grp-card" aria-label="任务和纪要">
      {view.tasks.length > 0 && (
        <>
          <h3>任务单</h3>
          <ul className="grp-list">
            {view.tasks.map((t) => <li key={t.no} className="grp-wrap">#{t.no} {nameOf(view, t.assignee)}：{t.title} <Tag>{TASK_LABEL[t.status]}</Tag><span className="grp-muted">{t.result}</span></li>)}
          </ul>
        </>
      )}
      {view.walkthroughs.length > 0 && (
        <>
          <h3>手机走查</h3>
          <ul className="grp-list">
            {view.walkthroughs.map((w) => <li key={w.run_id} className="grp-wrap"><a className="grp-link" href={`#/runs/${w.run_id}`}>{w.goal}</a></li>)}
          </ul>
        </>
      )}
      {view.summaries.length > 0 && (
        <>
          <h3>阶段纪要</h3>
          <ul className="grp-list">
            {view.summaries.map((s) => <li key={s.created_at} className="grp-wrap"><strong>{label.get(s.stage) ?? s.stage}</strong>：{s.text}</li>)}
          </ul>
        </>
      )}
    </section>
  );
}
