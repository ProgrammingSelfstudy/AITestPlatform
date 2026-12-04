import { Alert, Button, Form, Input, Modal, Popconfirm, Switch, Table, Tag, Tooltip } from "antd";
import type { TableColumnsType } from "antd";
import { useEffect, useState } from "react";
import { useRememberedUserName } from "./identity";
import { deleteDingtalkRobot, fetchDingtalkSettings, saveDingtalkRobot, setDingtalkMirror, testDingtalkRobot, type DingtalkStatus } from "./api";

const NEED_ADMIN_HINT = "只有管理员能改：点右上角登录管理员账号";

/** 能单独配机器人的键；和服务端的岗位编码一致 */
const ROBOTS: { key: string; label: string; note: string }[] = [
  { key: "default", label: "默认机器人", note: "必填。系统消息和没单独配的岗位都走它" },
  { key: "director", label: "测试总监", note: "总监汇报、上交给你的事" },
  { key: "lead", label: "组长", note: "模块汇报、阻塞问题" },
  { key: "login_tester", label: "登录测试员", note: "" },
  { key: "biz_tester", label: "业务测试员", note: "同岗位的多个成员共用" },
  { key: "reviewer", label: "评审员", note: "同岗位的多个成员共用" },
  { key: "chair", label: "主席", note: "只在同步全部发言时有消息" },
];

type Row = (typeof ROBOTS)[number];

/** 弹窗里填地址和密钥。只往服务端送，读不回来；关掉就清空。 */
function RobotForm({ robot, onClose, onSave }: { robot: Row; onClose: () => void; onSave: (webhook: string, secret: string) => Promise<void> }) {
  const [form] = Form.useForm<{ webhook: string; secret: string }>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit() {
    const values = await form.validateFields().catch(() => null);
    if (!values) return;
    setSaving(true);
    setError(null);
    try {
      await onSave(values.webhook.trim(), values.secret.trim());
      form.resetFields();
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : "保存失败");
    } finally {
      setSaving(false);
    }
  }

  return (
    <Modal open title={`${robot.label}：钉钉机器人`} onCancel={onClose} onOk={() => void submit()} okText="保存" cancelText="取消" confirmLoading={saving} destroyOnHidden>
      {error && <Alert type="error" showIcon title={error} style={{ marginBottom: 16 }} />}
      <Form form={form} name="dingtalk_robot" layout="vertical">
        <Form.Item name="webhook" label="Webhook 地址" rules={[{ required: true, whitespace: true, message: "请填写 Webhook 地址" }]}>
          <Input.Password autoComplete="off" placeholder="https://oapi.dingtalk.com/robot/send?access_token=…" />
        </Form.Item>
        <Form.Item name="secret" label="加签密钥" rules={[{ required: true, whitespace: true, message: "请填写加签密钥" }]}>
          <Input.Password autoComplete="off" placeholder="SEC…" />
        </Form.Item>
      </Form>
      <p>在钉钉群设置里添加「自定义」机器人，安全设置选「加签」。保存后只写进服务器本机文件，页面不会再显示。</p>
    </Modal>
  );
}

/** 参数配置里的「钉钉推送」页。 */
export function DingtalkPage() {
  const { name } = useRememberedUserName();
  return <DingtalkSettings userName={name.trim()} />;
}

/** 钉钉推送设置：每个岗位一个机器人。任何人能看配了哪些，只有管理员能改。 */
export default function DingtalkSettings({ userName }: { userName: string }) {
  const [status, setStatus] = useState<DingtalkStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ ok: boolean; text: string } | null>(null);
  const [editing, setEditing] = useState<Row | null>(null);
  const [busy, setBusy] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    fetchDingtalkSettings(userName, controller.signal)
      .then((result) => { setStatus(Array.isArray(result.robots) ? result : null); setError(null); })
      .catch((e: unknown) => { if (!controller.signal.aborted) setError(e instanceof Error ? e.message : "加载失败"); });
    return () => controller.abort();
  }, [userName, reloadKey]);

  const canWrite = status?.can_write ?? false;
  const configured = new Set(status?.robots ?? []);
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

  const columns: TableColumnsType<Row> = [
    { title: "岗位", dataIndex: "label", width: 130 },
    { title: "说明", dataIndex: "note" },
    { title: "状态", width: 90, render: (_: unknown, row) => (configured.has(row.key) ? <Tag color="success">已配置</Tag> : <Tag>未配置</Tag>) },
    {
      title: "操作",
      width: 260,
      render: (_: unknown, row) => {
        const has = configured.has(row.key);
        const needDefault = row.key !== "default" && !configured.has("default");
        return (
          <Tooltip title={!canWrite ? NEED_ADMIN_HINT : needDefault ? "请先配默认机器人" : undefined}>
            <span>
              <Button type="link" size="small" aria-label={`${has ? "更换" : "填写"}${row.label}`} disabled={!canWrite || busy || needDefault} onClick={() => setEditing(row)}>{has ? "更换" : "填写"}</Button>
              {has && (
                <>
                  <Popconfirm title="往钉钉群发一条测试消息？" okText="发送" cancelText="取消" disabled={!canWrite || busy} onConfirm={() => void act(async () => { const r = await testDingtalkRobot(row.key, userName); setNotice({ ok: r.ok, text: `${row.label}：${r.detail}` }); })}>
                    <Button type="link" size="small" disabled={!canWrite || busy}>发测试消息</Button>
                  </Popconfirm>
                  <Popconfirm title={`删除${row.label}的配置？`} description="删掉最后一个机器人后，钉钉推送关闭。" okText="删除" cancelText="取消" disabled={!canWrite || busy} onConfirm={() => void act(() => deleteDingtalkRobot(row.key, userName))}>
                    <Button type="link" size="small" danger aria-label={`删除${row.label}`} disabled={!canWrite || busy}>删除</Button>
                  </Popconfirm>
                </>
              )}
            </span>
          </Tooltip>
        );
      },
    },
  ];

  return (
    <div className="config-page">
      <div className="page-heading">
        <div className="page-title-block">
          <nav className="config-crumb" aria-label="配置层级">
            <a href="#/configs">参数配置</a>
            <span className="breadcrumb-sep" aria-hidden="true">/</span>
            <strong>钉钉推送（dingtalk）</strong>
          </nav>
          <p className="page-desc">只推送，钉钉里不能回复。默认只发要你处理的事、汇报和「已停住」。地址和密钥只存在服务器本机文件里，页面不回显。</p>
        </div>
      </div>
      {error && <div className="config-error" role="alert">加载钉钉设置失败：{error}</div>}
      {status?.problem && <Alert type="warning" showIcon title={status.problem} />}
      {status?.recent_error && <Alert type="warning" showIcon title={`最近一次推送失败：${status.recent_error}`} />}
      {notice && <Alert type={notice.ok ? "success" : "error"} showIcon closable onClose={() => setNotice(null)} title={notice.text} />}
      <Table<Row> rowKey="key" size="small" columns={columns} dataSource={ROBOTS} pagination={false} />
      <label className="config-switch">
        <Switch aria-label="同步全部发言" checked={status?.mirror_all ?? false} disabled={!canWrite || busy || !status?.configured} onChange={(v) => void act(() => setDingtalkMirror(v, userName))} />
        <span> 同步全部发言（AI 之间的讨论也进钉钉，里面的需求内容会到钉钉的服务器）</span>
      </label>
      {editing && <RobotForm robot={editing} onClose={() => setEditing(null)} onSave={async (webhook, secret) => { await saveDingtalkRobot(editing.key, webhook, secret, userName); reload(); }} />}
    </div>
  );
}
