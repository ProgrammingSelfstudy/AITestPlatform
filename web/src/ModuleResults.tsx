import { Button, Space, Table, Tag } from "antd";
import type { TableColumnsType } from "antd";
import { formatDate } from "./runUi";
import type { LatestRun, ModuleCase } from "./api";
import { RESULT_TEXT, resultText, targetRuns } from "./ModuleCases";
import { TargetTags, TARGET_META, TARGETS, type Target } from "./targets";

const RESULT_COLOR: Record<string, string> = { passed: "green", failed: "red", uncertain: "orange", blocked: "default" };
const TERMINAL = new Set(["finished", "blocked", "cancelled"]);
const skipped = (run: LatestRun | null) => run?.blocked_reason === "skipped";

/** 一条用例的一个端 */
interface Row { item: ModuleCase; target: Target; run: LatestRun | null }
const rowsOf = (cases: ModuleCase[]): Row[] => cases.flatMap((item) => targetRuns(item).map((r) => ({ item, ...r })));

const retryable = (r: Row) => r.item.review_status === "approved" && r.run !== null && TERMINAL.has(r.run.status) && r.run.final_result !== "passed" && !skipped(r.run);

/** 筛出模块里可一键重跑的已批准用例：某个端最近一次已结束、未通过且不是条件不足跳过的 */
export function retryableModuleCaseCodes(cases: ModuleCase[]): string[] {
  return [...new Set(rowsOf(cases).filter(retryable).map((r) => r.item.code))];
}

/** 重跑时要选哪些端：没通过的那些 */
export function retryableModuleTargets(cases: ModuleCase[]): Target[] {
  const wanted = new Set(rowsOf(cases).filter(retryable).map((r) => r.target));
  return TARGETS.filter((t) => wanted.has(t));
}

/** 测试结果：每条用例的每个端一行，显示最近一次运行的结果；没跑过的写「未执行」，不会算成通过。 */
export default function ModuleResults({ cases, onRerun }: { cases: ModuleCase[]; onRerun?: (codes: string[], targets: Target[]) => void }) {
  const rows = rowsOf(cases);
  const count = (pick: (r: Row) => boolean) => rows.filter(pick).length;
  const rerunCodes = retryableModuleCaseCodes(cases);
  const summary = [
    { text: "通过", n: count((r) => r.run?.final_result === "passed"), color: "green" },
    { text: "失败", n: count((r) => r.run?.final_result === "failed"), color: "red" },
    { text: "待人工确认", n: count((r) => r.run?.final_result === "uncertain"), color: "orange" },
    { text: "受阻", n: count((r) => r.run?.final_result === "blocked" && !skipped(r.run)), color: "default" },
    { text: "已跳过", n: count((r) => skipped(r.run)), color: "gold" },
    { text: "进行中", n: count((r) => Boolean(r.run && !r.run.final_result)), color: "blue" },
    { text: "未执行", n: count((r) => !r.run), color: "default" },
  ];
  const columns: TableColumnsType<Row> = [
    { title: "编号", key: "code", width: 90, render: (_: unknown, r) => <span className="mono">{r.item.code}</span> },
    { title: "标题", key: "title", render: (_: unknown, r) => r.item.title },
    {
      title: "端",
      dataIndex: "target",
      width: 110,
      filters: TARGETS.map((t) => ({ text: TARGET_META[t].text, value: t })),
      onFilter: (value, r) => r.target === value,
      render: (t: Target) => <TargetTags targets={[t]} />,
    },
    {
      title: "最近结果",
      key: "result",
      width: 120,
      render: (_: unknown, r) => <Tag color={skipped(r.run) ? "gold" : RESULT_COLOR[r.run?.final_result ?? ""] ?? "blue"}>{resultText(r.run)}</Tag>,
    },
    {
      title: "受阻 / 跳过原因",
      key: "blocked",
      width: 320,
      render: (_: unknown, r) => r.run?.skip_reason ?? r.run?.blocked_reason ?? "—",
    },
    { title: "时间", key: "time", width: 180, render: (_: unknown, r) => (r.run ? formatDate(r.run.queued_at) : "—") },
    { title: "详情", key: "link", width: 90, render: (_: unknown, r) => (r.run ? <a className="mod-link" href={`#/runs/${r.run.run_id}`}>查看</a> : "—") },
  ];
  return (
    <section className="mod-panel" aria-label="测试结果">
      <div className="mod-panel-head">
        <h2 className="mod-panel-title">测试结果</h2>
        <Space wrap size={8}>
          <div>{summary.map((s) => <Tag key={s.text} color={s.color}>{s.text} {s.n}</Tag>)}</div>
          {onRerun && rerunCodes.length > 0 && (
            <Button type="primary" size="small" onClick={() => onRerun(rerunCodes, retryableModuleTargets(cases))}>
              重跑未通过用例（{rerunCodes.length}）
            </Button>
          )}
        </Space>
      </div>
      <Table<Row> rowKey={(r) => `${r.item.code}:${r.target}`} size="small" columns={columns} dataSource={rows} pagination={{ pageSize: 50, showSizeChanger: true, pageSizeOptions: [20, 50, 100, 200], showTotal: (n) => `共 ${n} 条` }} locale={{ emptyText: "这个模块还没有用例" }} />
      <div className="mod-field-meta">结果文字：{Object.values(RESULT_TEXT).join(" / ")}；按端分行统计，「未执行」「进行中」「已跳过」都不算通过。</div>
    </section>
  );
}
