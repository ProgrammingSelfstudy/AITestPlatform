import { Alert, Button, Form, Input, Modal, Popconfirm, Select, Space, Table, Tag, Tooltip } from "antd";
import { currentProject } from "./project";
import type { TableColumnsType } from "antd";
import { useEffect, useMemo, useState } from "react";
import { NEED_ADMIN_HINT } from "./ConfigsPage";
import {
  createPoolAccount, deletePoolAccount, fetchAccountIdentities, fetchAccountSources, fetchPoolAccounts, setAccountIdentities, setAccountSource, setPoolAccountPassword,
  type AccountIdentityOption, type PoolAccount,
} from "./api";
import { useRememberedUserName } from "./identity";

const STATUS_TEXT: Record<PoolAccount["status"], { text: string; color: string }> = {
  idle: { text: "空闲", color: "green" },
  leased: { text: "使用中", color: "blue" },
  cooling: { text: "冷却中", color: "orange" },
  quarantined: { text: "已隔离", color: "red" },
};

/** 路由里「没选用户类型」的账号用这个占位 */
export const NO_IDENTITY = "none";

interface Loaded {
  accounts: PoolAccount[];
  identities: AccountIdentityOption[];
  sources: AccountIdentityOption[];
  canWrite: boolean;
}

function useAccountData() {
  const { name: userName } = useRememberedUserName();
  const [data, setData] = useState<Loaded | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    Promise.all([fetchPoolAccounts(controller.signal), fetchAccountIdentities(userName.trim(), controller.signal), fetchAccountSources(userName.trim(), controller.signal)])
      .then(([accounts, ids, sources]) => {
        // 账号池按项目分开：只看当前项目（右上角切换）的账号
        setData({ accounts: accounts.filter((a) => a.project === currentProject()), identities: ids.options, sources: sources.options, canWrite: ids.canWrite });
        setError(null);
      })
      .catch((e: unknown) => { if (!controller.signal.aborted) setError(e instanceof Error ? e.message : "加载失败"); });
    return () => controller.abort();
  }, [userName, reloadKey]);
  return { userName: userName.trim(), data, error, reload: () => setReloadKey((k) => k + 1) };
}

/**
 * 参数配置 → 账号。没有 identity：按用户类型汇总，点用户类型进去；有 identity：带有该用户类型的账号列表，可新增、改密码、删除、改用户类型和用户来源。
 * 用户名明文显示；密码只写不回显（只显示「已配置」），只有管理员能改。
 */
export default function AccountsPage({ identity }: { identity?: string }) {
  const state = useAccountData();
  return identity ? <IdentityAccounts identity={identity} {...state} /> : <Overview {...state} />;
}

type PageState = ReturnType<typeof useAccountData>;

function Overview({ data, error, reload }: PageState) {
  const rows = useMemo(() => {
    if (!data) return [];
    // 一个账号可以有多个用户类型，每个类型下都会数到它；没有用户类型的归「不区分用户类型」
    const count = (id: string | null) => data.accounts.filter((a) => (id === null ? a.identities.length === 0 : a.identities.includes(id)));
    const known = new Set(data.identities.map((i) => i.code));
    const line = (code: string, name: string, group: string, orphan = false) => {
      const list = count(code === NO_IDENTITY ? null : code);
      const bySource = data.sources.map((s) => ({ name: s.name, n: list.filter((a) => a.source === s.code).length })).filter((s) => s.n > 0);
      const unmarked = list.filter((a) => !a.source || !data.sources.some((s) => s.code === a.source)).length;
      return { code, name: orphan ? `${name}（已不在配置里）` : name, group, mix: [...bySource.map((s) => `${s.name} ${s.n}`), ...(unmarked > 0 ? [`未标来源 ${unmarked}`] : [])].join(" · "), total: list.length, idle: list.filter((a) => a.status === "idle").length, busy: list.filter((a) => a.status === "leased").length };
    };
    return [
      ...data.identities.map((i) => line(i.code, i.name, i.group)),
      // 账号上已有的用户类型被停用或删除后仍要看得见
      ...[...new Set(data.accounts.flatMap((a) => a.identities).filter((v) => !known.has(v)))].map((code) => line(code, code, "", true)),
      line(NO_IDENTITY, "不区分用户类型", ""),
    ];
  }, [data]);

  const columns: TableColumnsType<(typeof rows)[number]> = [
    { title: "分组", dataIndex: "group", width: 140, render: (v: string) => v || "—" },
    { title: "用户类型", dataIndex: "name", render: (name: string, row) => <a href={`#/configs/accounts/${row.code}`}>{name}</a> },
    { title: "账号数", dataIndex: "total", width: 100 },
    { title: "来源分布", dataIndex: "mix", render: (v: string) => v || "—" },
    { title: "空闲", dataIndex: "idle", width: 100 },
    { title: "使用中", dataIndex: "busy", width: 100 },
    { title: "", width: 100, render: (_: unknown, row) => <a href={`#/configs/accounts/${row.code}`}>进入</a> },
  ];

  return (
    <div>
      <Alert
        type="info"
        showIcon
        style={{ marginBottom: 12 }}
        message="按用户类型管理账号：点用户类型进去，可以新增很多个账号。一个账号可以有多个用户类型（如语聊主播兼语聊公会长），在每个类型下都会看到它；用户来源（自然用户 / 投流用户）另外单独选。用例选了用户类型，就只会领到带有它的账号。密码只写不回显。"
        action={<Button size="small" href="#/configs/account_identity">去维护用户类型</Button>}
      />
      {error && <Alert type="error" showIcon message={error} style={{ marginBottom: 12 }} />}
      <div style={{ marginBottom: 12 }}><Button onClick={reload}>刷新</Button></div>
      <Table rowKey="code" size="middle" loading={data === null && !error} dataSource={rows} columns={columns} pagination={false} />
    </div>
  );
}

function IdentityAccounts({ identity, userName, data, error, reload }: PageState & { identity: string }) {
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [passwordFor, setPasswordFor] = useState<PoolAccount | null>(null);
  const [addForm] = Form.useForm<{ username: string; password: string; identities: string[]; source?: string }>();
  const [passwordForm] = Form.useForm<{ password: string }>();

  const isNone = identity === NO_IDENTITY;
  const canWrite = data?.canWrite ?? false;
  const option = data?.identities.find((i) => i.code === identity);
  const title = isNone ? "不区分用户类型" : option ? option.name : `${identity}（已不在配置里）`;
  const accounts = (data?.accounts ?? []).filter((a) => (isNone ? a.identities.length === 0 : a.identities.includes(identity)));
  const identityOptions = (current: string[]) => [
    ...(data?.identities ?? []).map((i) => ({ value: i.code, label: `${i.name}（${i.code}）` })),
    // 账号上已有的用户类型被停用或删除后仍要看得见，不能悄悄消失
    ...current.filter((c) => !data?.identities.some((i) => i.code === c)).map((c) => ({ value: c, label: `${c}（已不在配置里）` })),
  ];

  async function run<T>(key: string, job: () => Promise<T>): Promise<boolean> {
    setBusy(key);
    setActionError(null);
    try {
      await job();
      reload();
      return true;
    } catch (e) {
      setActionError(e instanceof Error ? e.message : "操作失败");
      return false;
    } finally {
      setBusy(null);
    }
  }

  async function submitAdd() {
    const values = await addForm.validateFields().catch(() => null);
    if (!values) return; // 校验没过，表单里已经标出哪项没填
    const ok = await run("add", () => createPoolAccount({ username: values.username.trim(), password: values.password.trim(), identities: values.identities ?? [], source: values.source ?? null, project: currentProject() }, userName));
    if (ok) { setAdding(false); addForm.resetFields(); }
  }

  async function submitPassword() {
    if (!passwordFor) return;
    const values = await passwordForm.validateFields().catch(() => null);
    if (!values) return;
    const ok = await run(passwordFor.id, () => setPoolAccountPassword(passwordFor.id, values.password.trim(), userName));
    if (ok) { setPasswordFor(null); passwordForm.resetFields(); }
  }

  const gate = (node: React.ReactNode) => <Tooltip title={canWrite ? undefined : NEED_ADMIN_HINT}><span>{node}</span></Tooltip>;

  const columns: TableColumnsType<PoolAccount> = [
    { title: "账号", dataIndex: "username", render: (v: string | null) => v ?? "（服务端没配账号密钥，看不到）" },
    {
      title: "密码",
      width: 190,
      render: (_: unknown, row) => (
        <Space>
          <Tag color={row.password_set ? "green" : "red"}>{row.password_set ? "已配置" : "未配置"}</Tag>
          {gate(<Button size="small" disabled={!canWrite} onClick={() => setPasswordFor(row)} aria-label={`修改 ${row.username ?? "账号"} 的密码`}>修改密码</Button>)}
        </Space>
      ),
    },
    {
      title: "用户来源",
      width: 170,
      render: (_: unknown, row) => gate(
        <Select<string>
          aria-label={`账号 ${row.username ?? ""} 的用户来源`}
          style={{ width: 130 }}
          value={row.source ?? undefined}
          allowClear
          disabled={!canWrite || busy === row.id}
          placeholder="没标来源"
          onChange={(v) => void run(row.id, () => setAccountSource(row.id, v ?? null, userName))}
          options={[
            ...(data?.sources ?? []).map((s) => ({ value: s.code, label: s.name })),
            ...(row.source && !data?.sources.some((s) => s.code === row.source) ? [{ value: row.source, label: `${row.source}（已不在配置里）` }] : []),
          ]}
        />,
      ),
    },
    { title: "状态", dataIndex: "status", width: 100, render: (s: PoolAccount["status"]) => <Tag color={STATUS_TEXT[s]?.color}>{STATUS_TEXT[s]?.text ?? s}</Tag> },
    {
      title: "用户类型（可多个）",
      width: 320,
      render: (_: unknown, row) => gate(
        <Select<string[]>
          mode="multiple"
          aria-label={`账号 ${row.username ?? ""} 的用户类型`}
          style={{ width: 280 }}
          value={row.identities}
          disabled={!canWrite || busy === row.id}
          placeholder="不区分用户类型"
          onChange={(v) => void run(row.id, () => setAccountIdentities(row.id, v, userName))}
          options={identityOptions(row.identities)}
        />,
      ),
    },
    {
      title: "操作",
      width: 90,
      render: (_: unknown, row) => gate(
        <Popconfirm title="删除这个账号？" description="使用中或有使用记录的账号删不掉，可以把用户类型清空。" okText="删除" cancelText="取消" disabled={!canWrite} onConfirm={() => void run(row.id, () => deletePoolAccount(row.id, userName))}>
          <Button size="small" danger disabled={!canWrite || busy === row.id} aria-label={`删除 ${row.username ?? "账号"}`}>删除</Button>
        </Popconfirm>,
      ),
    },
  ];

  return (
    <div>
      <div style={{ marginBottom: 8 }}><a href="#/configs/accounts">← 返回账号</a></div>
      <h2 style={{ marginTop: 0 }}>{title}<span style={{ marginLeft: 12, fontSize: 14, fontWeight: 400 }}>共 {accounts.length} 个账号</span></h2>
      {error && <Alert type="error" showIcon message={error} style={{ marginBottom: 12 }} />}
      {actionError && <Alert type="error" showIcon closable message={actionError} onClose={() => setActionError(null)} style={{ marginBottom: 12 }} />}
      <Space style={{ marginBottom: 12 }}>
        {gate(<Button type="primary" disabled={!canWrite} onClick={() => { addForm.setFieldsValue({ identities: isNone ? [] : [identity] }); setAdding(true); }}>新增账号</Button>)}
        <Button onClick={reload}>刷新</Button>
      </Space>
      <Table<PoolAccount> rowKey="id" size="middle" loading={data === null && !error} dataSource={accounts} columns={columns} pagination={{ pageSize: 20, hideOnSinglePage: true }} locale={{ emptyText: "这个用户类型下还没有账号，点「新增账号」添加" }} />

      <Modal title={`新增账号（${title}）`} open={adding} okText="保存" cancelText="取消" confirmLoading={busy === "add"} onOk={() => void submitAdd()} onCancel={() => { setAdding(false); addForm.resetFields(); }} destroyOnHidden>
        <Form form={addForm} layout="vertical" autoComplete="off">
          <Form.Item name="username" label="账号" rules={[{ required: true, whitespace: true, message: "请填写账号" }, { max: 200, message: "不超过 200 个字符" }, { validator: (_, value: string | undefined) => (value && data?.accounts.some((x) => x.username === value.trim()) ? Promise.reject(new Error("这个账号已经存在，用户名不能重复")) : Promise.resolve()) }]}><Input autoComplete="off" /></Form.Item>
          <Form.Item name="password" label="密码" extra="密码只写不回显，保存后页面不会再显示。" rules={[{ required: true, whitespace: true, message: "请填写密码" }, { max: 200, message: "不超过 200 个字符" }]}><Input.Password autoComplete="new-password" /></Form.Item>
          <Form.Item name="source" label="用户来源" extra="自然用户或投流用户，和用户类型是两回事。"><Select<string> allowClear aria-label="新账号的用户来源" placeholder="没标来源" options={(data?.sources ?? []).map((s) => ({ value: s.code, label: s.name }))} /></Form.Item>
          <Form.Item name="identities" label="用户类型（可多选）" extra="一个账号可以同时有多个用户类型，比如语聊主播兼语聊公会长。"><Select<string[]> mode="multiple" aria-label="新账号的用户类型" placeholder="不区分用户类型" options={identityOptions([])} /></Form.Item>
        </Form>
      </Modal>

      <Modal title={`修改密码（${passwordFor?.username ?? ""}）`} open={passwordFor !== null} okText="保存" cancelText="取消" confirmLoading={passwordFor !== null && busy === passwordFor.id} onOk={() => void submitPassword()} onCancel={() => { setPasswordFor(null); passwordForm.resetFields(); }} destroyOnHidden>
        <Form form={passwordForm} layout="vertical" autoComplete="off">
          <Form.Item name="password" label="新密码" extra="密码只写不回显，保存后页面不会再显示。" rules={[{ required: true, whitespace: true, message: "请填写新密码" }, { max: 200, message: "不超过 200 个字符" }]}><Input.Password autoComplete="new-password" /></Form.Item>
        </Form>
      </Modal>
    </div>
  );
}
