import { Alert, Button, Modal, Select, Table, Tag, Tooltip, Upload } from "antd";
import type { TableColumnsType } from "antd";
import { useCallback, useEffect, useState } from "react";
import { fetchProjectDocs, resummarizeDoc, uploadProjectDoc, type ProjectDocs } from "./api";
import { useRememberedUserName } from "./identity";

/** 单份最多 20 万字，和服务端一致 */
const MAX_CHARS = 200_000;
const NEW = "new:";

/** 文件名去掉 .md / .txt，当模块名用（和服务端 project_docs::stem 一致） */
export function stem(fileName: string): string {
  const name = fileName.split(/[\\/]/).pop() ?? fileName;
  const m = /^(.+)\.(md|markdown|txt)$/i.exec(name);
  return (m ? m[1] : name).trim().slice(0, 80);
}

type Row = { key: string; file: string; content: string; chars: number; target: string; state: "ready" | "sending" | "done" | "error"; note: string };

const STATUS: Record<string, { color: string; text: string }> = {
  pending: { color: "processing", text: "排队写摘要" },
  running: { color: "processing", text: "正在写摘要" },
  done: { color: "success", text: "摘要已写好" },
  failed: { color: "error", text: "摘要失败" },
  skipped: { color: "default", text: "老文档，没写摘要" },
};

/** 需求文档：每份归一个模块，可以一次传多份。 */
export default function ProjectDocsDialog({ project, onClose }: { project: string; onClose: () => void }) {
  const { name: userName } = useRememberedUserName();
  const [docs, setDocs] = useState<ProjectDocs | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [rows, setRows] = useState<Row[]>([]);
  const [busy, setBusy] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);
  const reload = useCallback(() => setReloadKey((k) => k + 1), []);

  useEffect(() => {
    const controller = new AbortController();
    fetchProjectDocs(project, controller.signal)
      .then((d) => { setDocs(d); setError(null); })
      .catch((e: unknown) => { if (!controller.signal.aborted) setError(e instanceof Error ? e.message : "加载失败"); });
    return () => controller.abort();
  }, [project, reloadKey]);

  // 有在写摘要的就隔几秒刷新一次
  const working = docs?.modules.some((m) => m.doc && ["pending", "running"].includes(m.doc.summary_status)) ?? false;
  useEffect(() => {
    if (!working) return;
    const timer = window.setInterval(reload, 5000);
    return () => window.clearInterval(timer);
  }, [working, reload]);

  const modules = docs?.modules ?? [];
  function pick(file: File) {
    void file.text().then((content) => {
      const name = stem(file.name);
      const match = modules.find((m) => m.module === name);
      setRows((old) => [...old, { key: `${file.name}-${old.length}-${Date.now()}`, file: file.name, content, chars: content.length, target: match ? match.module_id : `${NEW}${name}`, state: "ready", note: "" }]);
    });
    return false;
  }

  const update = (key: string, change: Partial<Row>) => setRows((old) => old.map((r) => (r.key === key ? { ...r, ...change } : r)));

  async function sendAll() {
    if (!userName.trim()) {
      setError("请先在右上角登录");
      return;
    }
    setBusy(true);
    setError(null);
    const batch = newBatchId();
    for (const row of rows.filter((r) => r.state === "ready" || r.state === "error")) {
      update(row.key, { state: "sending", note: "" });
      try {
        const target = row.target.startsWith(NEW) ? { new_module: row.target.slice(NEW.length) } : { module_id: row.target };
        const r = await uploadProjectDoc(project, { content: row.content, batch_id: batch, ...target }, userName.trim());
        update(row.key, { state: "done", note: r.duplicate ? `和模块「${r.module}」已有的一版相同，没有新建` : `已入库到「${r.module}」，${r.items} 条需求` });
      } catch (e) {
        update(row.key, { state: "error", note: e instanceof Error ? e.message : "上传失败" });
      }
    }
    setBusy(false);
    reload();
  }

  const targetOptions = (row: Row) => {
    const name = stem(row.file);
    const options = modules.map((m) => ({ value: m.module_id, label: `${m.module}${m.doc ? "（传新版本）" : ""}` }));
    return modules.some((m) => m.module === name) ? options : [{ value: `${NEW}${name}`, label: `新建模块「${name}」` }, ...options];
  };

  const pendingColumns: TableColumnsType<Row> = [
    { title: "文件", dataIndex: "file" },
    { title: "字数", width: 90, render: (_: unknown, r) => (r.chars > MAX_CHARS ? <Tag color="error">{r.chars} 超了</Tag> : r.chars) },
    {
      title: "归到模块",
      width: 260,
      render: (_: unknown, r) => <Select aria-label={`${r.file} 归到模块`} value={r.target} options={targetOptions(r)} disabled={busy || r.state === "done"} onChange={(v) => update(r.key, { target: v })} style={{ width: "100%" }} />,
    },
    {
      title: "结果",
      render: (_: unknown, r) => (
        <span>
          {r.state === "sending" && "上传中…"}
          {r.state === "done" && <Tag color="success">{r.note}</Tag>}
          {r.state === "error" && <Tag color="error">{r.note}</Tag>}
          {r.state !== "done" && <Button type="link" size="small" disabled={busy} onClick={() => setRows((old) => old.filter((x) => x.key !== r.key))}>移除</Button>}
        </span>
      ),
    },
  ];

  type DocRow = ProjectDocs["modules"][number];
  const columns: TableColumnsType<DocRow> = [
    { title: "模块", dataIndex: "module", width: 160 },
    { title: "当前文档", render: (_: unknown, m) => m.doc?.title ?? <span className="mod-field-meta">还没传</span> },
    { title: "字数 / 条目", width: 110, render: (_: unknown, m) => (m.doc ? `${m.doc.chars} / ${m.doc.items}` : "") },
    { title: "版本", width: 60, render: (_: unknown, m) => m.doc?.versions ?? "" },
    { title: "上传", width: 160, render: (_: unknown, m) => (m.doc ? `${new Date(m.doc.created_at).toLocaleString()} ${m.doc.uploaded_by ?? ""}` : "") },
    {
      title: "摘要",
      width: 190,
      render: (_: unknown, m) => {
        if (!m.doc) return null;
        const doc = m.doc;
        const s = STATUS[doc.summary_status] ?? { color: "default", text: doc.summary_status };
        const tag = <Tag color={s.color}>{s.text}</Tag>;
        return (
          <span>
            {doc.summary_error ? <Tooltip title={doc.summary_error}>{tag}</Tooltip> : tag}
            {["failed", "skipped", "done"].includes(doc.summary_status) && (
              <Button type="link" size="small" disabled={busy} onClick={() => void resummarizeDoc(project, doc.id, userName.trim()).then(reload, (e: unknown) => setError(e instanceof Error ? e.message : "操作失败"))}>
                {doc.summary_status === "done" ? "重写" : "写摘要"}
              </Button>
            )}
          </span>
        );
      },
    },
  ];

  const ready = rows.filter((r) => r.state === "ready" || r.state === "error");
  const tooLong = ready.some((r) => r.chars > MAX_CHARS);

  return (
    <Modal open title="需求文档" width={1000} onCancel={onClose} footer={<Button onClick={onClose}>关闭</Button>}>
      <p className="mod-field-meta">一份 PRD 归一个模块；给已有文档的模块再传一份就是新版本。入库时按标题拆成需求条目，AI 读一遍写摘要（花上传人的 OpenAI 额度），以后群里按摘要和条目查，不会整份塞给 AI。</p>
      {error && <Alert type="error" showIcon closable onClose={() => setError(null)} title={error} style={{ marginBottom: 12 }} />}
      {docs && !docs.summary_role_set && <Alert type="warning" showIcon title="管理员还没在「参数配置 → OpenAI」里选写摘要用的角色：文档能入库，摘要要等选好后才会写。" style={{ marginBottom: 12 }} />}
      <Upload.Dragger multiple accept=".md,.markdown,.txt,text/markdown,text/plain" showUploadList={false} beforeUpload={pick} disabled={busy}>
        <p>把 .md / .txt 文件拖到这里，或点击选择（可以一次多份）</p>
        <p className="mod-field-meta">按文件名自动匹配同名模块，匹配不上就新建；每份最多 {MAX_CHARS} 字</p>
      </Upload.Dragger>
      {rows.length > 0 && (
        <>
          <Table<Row> rowKey="key" size="small" columns={pendingColumns} dataSource={rows} pagination={false} style={{ marginTop: 12 }} />
          <div style={{ display: "flex", gap: 12, alignItems: "center", marginTop: 12 }}>
            <Button type="primary" loading={busy} disabled={ready.length === 0 || tooLong} onClick={() => void sendAll()}>上传 {ready.length} 份</Button>
          </div>
        </>
      )}
      <h4 style={{ marginTop: 20 }}>各模块当前文档</h4>
      <Table<DocRow>
        rowKey="module_id"
        size="small"
        columns={columns}
        dataSource={modules}
        pagination={{ pageSize: 20, hideOnSinglePage: true }}
        expandable={{ rowExpandable: (m) => Boolean(m.doc?.summary), expandedRowRender: (m) => <div><p style={{ whiteSpace: "pre-wrap" }}>{m.doc?.summary}</p>{m.doc?.keywords.map((k) => <Tag key={k}>{k}</Tag>)}</div> }}
      />
    </Modal>
  );
}

/** 一次上传的批次号。`crypto.randomUUID()` 只在 HTTPS / localhost 下有，局域网 HTTP 访问时没有；
 *  `crypto.getRandomValues` 哪里都能用，拿它拼一个 v4 UUID。 */
export function newBatchId(): string {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  const b = crypto.getRandomValues(new Uint8Array(16));
  b[6] = (b[6] & 0x0f) | 0x40;
  b[8] = (b[8] & 0x3f) | 0x80;
  const h = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}
