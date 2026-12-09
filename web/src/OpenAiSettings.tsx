import { Alert, Button, Drawer, Form, Input, InputNumber, Popconfirm, Select, Table, Tag, Tooltip } from "antd";
import type { TableColumnsType } from "antd";
import { useEffect, useState } from "react";
import { checkServerRole, createServerRole, deleteServerRole, fetchOpenAi, setDocSummary, setOpenAiCap, SLOT_LABEL, updateServerRole, type OpenAiOverview, type ServerRole, type ServerRoleInput } from "./api";
import { useRememberedUserName } from "./identity";
import { formatDate } from "./runUi";

const NEED_ADMIN_HINT = "只有管理员能改：点右上角登录管理员账号";

/** 服务端角色支持的岗位 */
const SLOTS: ServerRole["slot"][] = ["planner", "case_writer", "judge"];

const CHECK: Record<string, { text: string; color?: string }> = {
  unchecked: { text: "未检测" },
  ok: { text: "可用", color: "success" },
  auth_failed: { text: "Key 无效", color: "error" },
  quota_exhausted: { text: "额度用完", color: "warning" },
  failed: { text: "检测失败", color: "error" },
};

function RoleDrawer({ editing, open, onClose, onSubmit }: { editing: ServerRole | null; open: boolean; onClose: () => void; onSubmit: (input: ServerRoleInput) => Promise<void> }) {
  const [form] = Form.useForm<ServerRoleInput>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setError(null);
    form.resetFields();
    form.setFieldsValue(editing ? { name: editing.name, slot: editing.slot, model: editing.model, effort: editing.effort ?? "", input_usd_per_m: editing.input_usd_per_m, output_usd_per_m: editing.output_usd_per_m, max_output_tokens: editing.max_output_tokens } : { slot: "judge", max_output_tokens: 4000 });
  }, [open, editing, form]);

  async function submit() {
    const values = await form.validateFields().catch(() => null);
    if (!values) return;
    setSaving(true);
    setError(null);
    try {
      await onSubmit({ ...values, name: values.name.trim(), model: values.model.trim(), effort: values.effort?.trim() || null });
    } catch (e) {
      setError(e instanceof Error ? e.message : "保存失败");
    } finally {
      setSaving(false);
    }
  }

  return (
    <Drawer title={editing ? "修改服务端角色" : "新增服务端角色"} open={open} onClose={onClose} size={520} destroyOnHidden extra={<Button type="primary" loading={saving} onClick={() => void submit()}>保存</Button>}>
      {error && <Alert type="error" showIcon title={error} style={{ marginBottom: 16 }} />}
      <Form form={form} name="server_role" layout="vertical">
        <Form.Item name="name" label="名称" rules={[{ required: true, whitespace: true, message: "请填写名称" }, { max: 60, message: "名称不超过 60 个字" }]}><Input /></Form.Item>
        <Form.Item name="slot" label="岗位" rules={[{ required: true }]}><Select options={SLOTS.map((value) => ({ value, label: SLOT_LABEL[value] }))} /></Form.Item>
        <Form.Item name="model" label="模型名" extra="按接口（或中转服务）支持的名字填" rules={[{ required: true, whitespace: true, message: "请填写模型名" }]}><Input autoComplete="off" /></Form.Item>
        <Form.Item name="effort" label="推理强度" extra="可留空；填英文单词"><Input autoComplete="off" /></Form.Item>
        <Form.Item name="input_usd_per_m" label="输入价格（美元 / 百万 token）" extra="上限和记账靠它来算，按实际价格填" rules={[{ required: true, message: "请填写输入价格" }]}><InputNumber min={0} style={{ width: "100%" }} /></Form.Item>
        <Form.Item name="output_usd_per_m" label="输出价格（美元 / 百万 token）" rules={[{ required: true, message: "请填写输出价格" }]}><InputNumber min={0} style={{ width: "100%" }} /></Form.Item>
        <Form.Item name="max_output_tokens" label="单次输出上限（token）" extra="256 到 32000" rules={[{ required: true, message: "请填写单次输出上限" }]}><InputNumber min={256} max={32000} style={{ width: "100%" }} /></Form.Item>
        <Alert type="info" showIcon title="这里不能填 API Key。Key 只写在服务器本机文件里。" />
      </Form>
    </Drawer>
  );
}

/** 参数配置里的「OpenAI 服务端角色」页。 */
export function OpenAiPage() {
  const { name } = useRememberedUserName();
  return <OpenAiSettings userName={name.trim()} />;
}

/** 服务端角色和每月上限。任何人能看，只有管理员能改；Key 任何时候都不回显。 */
export default function OpenAiSettings({ userName }: { userName: string }) {
  const [data, setData] = useState<OpenAiOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ ok: boolean; text: string } | null>(null);
  const [drawer, setDrawer] = useState<{ open: boolean; editing: ServerRole | null }>({ open: false, editing: null });
  const [selected, setSelected] = useState<string | null>(null);
  const [cap, setCap] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    fetchOpenAi(userName, controller.signal)
      .then((result) => { setData(Array.isArray(result.roles) ? result : null); setError(null); })
      .catch((e: unknown) => { if (!controller.signal.aborted) setError(e instanceof Error ? e.message : "加载失败"); });
    return () => controller.abort();
  }, [userName, reloadKey]);

  const canWrite = data?.can_write ?? false;
  const hint = canWrite ? undefined : NEED_ADMIN_HINT;
  const checked = data?.roles.find((r) => r.id === selected) ?? null;
  const reload = () => setReloadKey((k) => k + 1);

  async function act(job: () => Promise<void>) {
    setBusy(true);
    setNotice(null);
    try {
      await job();
    } catch (e) {
      setNotice({ ok: false, text: e instanceof Error ? e.message : "操作失败" });
    } finally {
      setBusy(false);
      reload();
    }
  }

  const remove = (role: ServerRole) => act(async () => { await deleteServerRole(role.id, userName); setSelected(null); });

  const columns: TableColumnsType<ServerRole> = [
    { title: "编号", width: 70, render: (_: unknown, __, index) => index + 1 },
    { title: "名称", dataIndex: "name" },
    { title: "值", dataIndex: "model", render: (value: string) => <span className="mono">{value}</span> },
    { title: "标签", width: 80, render: (_: unknown, row) => row.effort ?? "—" },
    { title: "分组", width: 100, render: (_: unknown, row) => SLOT_LABEL[row.slot] },
    { title: "价格（入 / 出）", width: 140, render: (_: unknown, row) => `$${row.input_usd_per_m} / $${row.output_usd_per_m}` },
    { title: "单次输出上限", dataIndex: "max_output_tokens", width: 120 },
    { title: "备注信息", render: (_: unknown, row) => <>{row.check_detail}{row.checked_at ? <div>{formatDate(row.checked_at)}</div> : "尚未检测"}</> },
    { title: "状态", width: 100, render: (_: unknown, row) => <Tag color={CHECK[row.check_status]?.color}>{CHECK[row.check_status]?.text ?? row.check_status}</Tag> },
    {
      title: "操作",
      width: 180,
      render: (_: unknown, row) => (
        <Tooltip title={hint}>
          <span>
            <Button type="link" size="small" aria-label={`修改${row.name}`} disabled={!canWrite || busy} onClick={() => setDrawer({ open: true, editing: row })}>修改</Button>
            <Popconfirm title="真实调用一次模型？" description="会产生极少费用，记在你名下。" okText="检测" cancelText="取消" disabled={!canWrite || busy} onConfirm={() => void act(async () => { const r = await checkServerRole(row.id, userName); setNotice({ ok: r.status === "ok", text: `${row.name}：${r.detail}` }); })}>
              <Button type="link" size="small" aria-label={`检测${row.name}`} disabled={!canWrite || busy}>检测</Button>
            </Popconfirm>
            <Popconfirm title={`删除「${row.name}」？`} description="绑了它的群成员会不能发言。" okText="删除" cancelText="取消" disabled={!canWrite || busy} onConfirm={() => void remove(row)}>
              <Button type="link" size="small" danger aria-label={`删除${row.name}`} disabled={!canWrite || busy}>删除</Button>
            </Popconfirm>
          </span>
        </Tooltip>
      ),
    },
  ];

  return (
    <div className="config-page">
      <div className="page-heading">
        <div className="page-title-block">
          <nav className="config-crumb" aria-label="配置层级">
            <a href="#/configs">参数配置</a>
            <span className="breadcrumb-sep" aria-hidden="true">/</span>
            <strong>OpenAI 服务端角色（openai）</strong>
          </nav>
          <p className="page-desc">所有人共用服务端这一把 Key，按发起人记账。目前用在群聊成员上，在群页面「成员」里绑定。Key 和接口地址只在服务器本机文件里改。</p>
        </div>
      </div>
      {error && <div className="config-error" role="alert">加载 OpenAI 配置失败：{error}</div>}
      {data && (
        <Alert type={data.key_configured && !data.key_problem ? "info" : "warning"} showIcon
          title={`Key：${data.key_configured ? "已配置" : "未配置"}${data.endpoint ? `；请求发到 ${data.endpoint}` : ""}`}
          description={data.key_problem ?? undefined} />
      )}
      {notice && <Alert type={notice.ok ? "success" : "error"} showIcon closable onClose={() => setNotice(null)} title={notice.text} />}
      {data && (
        <div className="config-switch">
          <span>全平台每月上限（美元）</span>
          <InputNumber aria-label="全平台每月上限" min={0} value={cap ?? data.monthly_cap_usd} disabled={!canWrite || busy} onChange={(v) => setCap(v)} />
          <Button disabled={!canWrite || busy || cap === null} onClick={() => void act(async () => { await setOpenAiCap(cap ?? 0, userName); setCap(null); })}>保存上限</Button>
          <span>本月已用 ${data.month_spent_usd.toFixed(3)}{data.monthly_cap_usd === 0 ? "；上限为 0，不会调用" : ""}</span>
        </div>
      )}
      {data && <SummarySetting data={data} canWrite={canWrite} busy={busy} onSave={(roleId, capUsd) => void act(() => setDocSummary(roleId, capUsd, userName))} />}
      {data && data.by_user.length > 0 && <p className="page-desc">本月按人：{data.by_user.map((u) => `${u.name} ${u.calls} 次 $${u.usd.toFixed(3)}`).join("；")}</p>}

      <div className="config-toolbar">
        <Tooltip title={hint}><span><Button type="primary" disabled={!canWrite || busy} onClick={() => setDrawer({ open: true, editing: null })}>新增</Button></span></Tooltip>
        <Button disabled={!canWrite || busy || !checked} onClick={() => checked && setDrawer({ open: true, editing: checked })}>修改</Button>
        <Popconfirm title={`删除「${checked?.name ?? ""}」？`} description="绑了它的群成员会不能发言。" okText="删除" cancelText="取消" disabled={!canWrite || busy || !checked} onConfirm={() => checked && void remove(checked)}>
          <span><Button danger disabled={!canWrite || busy || !checked}>删除</Button></span>
        </Popconfirm>
      </div>
      <Table<ServerRole>
        rowKey="id"
        columns={columns}
        dataSource={data?.roles ?? []}
        pagination={false}
        rowSelection={{ type: "radio", selectedRowKeys: checked ? [checked.id] : [], onChange: (keys) => setSelected(keys.length ? String(keys[0]) : null) }}
        locale={{ emptyText: "还没有服务端角色" }}
      />
      <RoleDrawer
        editing={drawer.editing}
        open={drawer.open}
        onClose={() => setDrawer({ open: false, editing: null })}
        onSubmit={async (input) => {
          if (drawer.editing) await updateServerRole(drawer.editing.id, input, userName);
          else await createServerRole(input, userName);
          setDrawer({ open: false, editing: null });
          reload();
        }}
      />
    </div>
  );
}

/** 需求文档入库时写摘要用哪个角色、每份最多花多少。 */
function SummarySetting({ data, canWrite, busy, onSave }: { data: OpenAiOverview; canWrite: boolean; busy: boolean; onSave: (roleId: string | null, capUsd: number) => void }) {
  const [role, setRole] = useState<string | null | undefined>(undefined);
  const [cap, setCap] = useState<number | null>(null);
  const changed = role !== undefined || cap !== null;
  return (
    <div className="config-switch">
      <span>需求摘要用的角色</span>
      <Select aria-label="需求摘要用的角色" allowClear placeholder="不写摘要" style={{ minWidth: 220 }} disabled={!canWrite || busy}
        value={(role === undefined ? data.summary_role_id : role) ?? undefined}
        options={data.roles.map((r) => ({ value: r.id, label: `${r.name}（${r.model}）` }))}
        onChange={(v) => setRole(v ?? null)} />
      <span>每份最多（美元）</span>
      <InputNumber aria-label="每份摘要上限" min={0.01} max={100} step={0.5} value={cap ?? data.summary_cap_usd} disabled={!canWrite || busy} onChange={(v) => setCap(v)} />
      <Button disabled={!canWrite || busy || !changed} onClick={() => { onSave(role === undefined ? data.summary_role_id : role, cap ?? data.summary_cap_usd); setRole(undefined); setCap(null); }}>保存</Button>
      <span>新传的需求文档用它读一遍写摘要，费用记在上传人名下</span>
    </div>
  );
}
