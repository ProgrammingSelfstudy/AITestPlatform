import { Alert, Button, Form, Input } from "antd";
import { useState } from "react";
import { loginUser } from "./api";
import { cleanName } from "./identity";

/** 账号密码表单。字段名和 autocomplete 按浏览器约定写，浏览器才会提示保存账号密码。 */
export default function LoginForm({ onDone }: { onDone: (name: string) => void }) {
  const [form] = Form.useForm<{ username: string; password: string }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(values: { username: string; password: string }) {
    const name = cleanName(values.username);
    if (!name) return setError("名字要 1 到 40 个字，不能有换行");
    setBusy(true);
    setError(null);
    try {
      const signedIn = await loginUser(name, values.password);
      form.resetFields();
      onDone(signedIn);
    } catch (e) {
      form.setFieldValue("password", "");
      setError(e instanceof Error ? e.message : "登录失败");
    } finally {
      setBusy(false);
    }
  }

  return (
    <Form form={form} name="account_login" layout="vertical" onFinish={(v) => void submit(v)}>
      {error && <Alert type="error" showIcon title={error} style={{ marginBottom: 16 }} />}
      <Form.Item name="username" label="账号" rules={[{ required: true, whitespace: true, message: "请填写账号" }]}>
        <Input autoComplete="username" />
      </Form.Item>
      <Form.Item name="password" label="密码" rules={[{ required: true, message: "请输入密码" }]}>
        <Input.Password autoComplete="current-password" />
      </Form.Item>
      <p>登录后在这个浏览器记 1 年。</p>
      <Button type="primary" htmlType="submit" loading={busy} block>登录</Button>
    </Form>
  );
}
