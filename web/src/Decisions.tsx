import { Alert } from "antd";
import { useCallback } from "react";
import { fetchDecisions, type Decision } from "./api";
import { useRememberedUserName } from "./identity";
import { usePolling } from "./usePolling";
import "./groups.css";

const LABEL: Record<Decision["kind"], string> = { question: "问你", escalation: "请你裁决", paused: "停住了", cases: "等批准" };

/** 「待你决定」：自己建的群里在等自己的事。没填名字或没有事就什么都不显示。 */
export default function Decisions({ onOpenDirector }: { onOpenDirector?: () => void }) {
  const { name } = useRememberedUserName();
  const me = name.trim();
  const load = useCallback((signal: AbortSignal) => (me ? fetchDecisions(me, signal) : Promise.resolve(null)), [me]);
  const { data, error } = usePolling(load, 5000);
  if (error) return <Alert type="warning" showIcon title="读不到「待你决定」" description={error} />;
  if (!data?.items.length) return null;
  return (
    <section className="grp-card grp-decisions" aria-label="待你决定">
      <h3>待你决定（{data.count}）</h3>
      <ul className="grp-list">
        {data.items.map((d, i) => (
          <li key={d.action_id ?? `${d.group_id}-${d.kind}-${i}`}>
            <Kind decision={d} />
            {d.module ? <ModuleLink name={d.module} /> : <button type="button" className="grp-link" onClick={onOpenDirector}>总监群</button>}
            <span className="grp-wrap">{d.text}</span>
          </li>
        ))}
      </ul>
    </section>
  );
}

function Kind({ decision: d }: { decision: Decision }) {
  return <span className={`grp-kind${d.blocking ? " is-blocking" : ""}`}>{`${LABEL[d.kind]}${d.blocking ? "（阻塞）" : ""}`}</span>;
}

function ModuleLink({ name }: { name: string }) {
  return <strong>模块「{name}」</strong>;
}
