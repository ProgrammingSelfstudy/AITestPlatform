import { Alert, Button, Form, Input } from "antd";
import { useState } from "react";
import { createUser } from "./api";
import { cleanName } from "./identity";

/** 管理员给别人建账号。建好不自动登录，当前仍是管理员。 */
export default function CreateAccountForm({ admin, onDone }: { admin: string; onDone: (name: string) => void }) {
  const [form] = Form.useForm<{ name: string; password: string }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(values: { name: string; password: string }) {
    const name = cleanName(values.name);
    if (!name) return setError("名字要 1 到 40 个字，不能有换行");
    setBusy(true);
    setError(null);
    try {
      const created = await createUser(name, values.password, admin);
      form.resetFields();
      onDone(created);
    } catch (e) {
      form.setFieldValue("password", "");
      setError(e instanceof Error ? e.message : "创建失败");
    } finally {
      setBusy(false);
    }
  }

  return (
    <Form form={form} name="account_create" layout="vertical" autoComplete="off" onFinish={(v) => void submit(v)}>
      {error && <Alert type="error" showIcon title={error} style={{ marginBottom: 16 }} />}
      <Form.Item name="name" label="新账号" rules={[{ required: true, whitespace: true, message: "请填写账号" }]}>
        <Input autoComplete="off" maxLength={40} />
      </Form.Item>
      <Form.Item name="password" label="密码" rules={[{ required: true, min: 6, message: "密码至少 6 个字符" }]}>
        <Input.Password autoComplete="new-password" maxLength={128} />
      </Form.Item>
      <p>建好的账号可以用这台电脑上的节点发任务，花的是这里登录的会员额度。</p>
      <Button type="primary" htmlType="submit" loading={busy} block>创建账号</Button>
    </Form>
  );
}
