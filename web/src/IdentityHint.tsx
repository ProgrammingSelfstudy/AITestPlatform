import { Button, Input, Modal } from "antd";
import { useState } from "react";
import { loginUser, logoutUser } from "./api";
import { cleanName, formatExpiry, NEED_LOGIN_MESSAGE, readUserName, readUserToken, rememberUserName } from "./identity";

const linkStyle = { background: "none", border: "none", padding: 0, color: "var(--accent)", cursor: "pointer", font: "inherit", textDecoration: "underline" } as const;

interface Props {
  userName: string;
  expiresAt: number | null;
  nameProblem?: string | null;
  onForget: () => void;
  onLogin?: () => void;
  className?: string;
}

/** 「我是谁」旁边的名字记忆和登录入口。建账号只在右上角账号菜单里、只给管理员。 */
export default function IdentityHint({ userName, expiresAt, nameProblem, onForget, onLogin, className }: Props) {
  // 非空表示正在为这个名字登录
  const [dialog, setDialog] = useState<string | null>(null);
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [logoutError, setLogoutError] = useState("");
  const currentName = cleanName(userName);

  const close = () => {
    setDialog(null);
    setPassword("");
    setError("");
  };

  const clear = () => {
    setLogoutError("");
    void logoutUser(currentName || readUserName()).catch(() => setLogoutError("服务端注销失败，浏览器已清除会话"));
    onForget();
  };

  const submit = async () => {
    if (!dialog || busy) return;
    if (!password) return setError("请输入密码");
    setBusy(true);
    setPassword("");
    setError("");
    try {
      rememberUserName(await loginUser(dialog, password));
      onLogin?.();
      close();
    } catch (e) {
      setError(e instanceof Error ? e.message : "请求失败");
    } finally {
      setBusy(false);
    }
  };

  return (
    <span className={className} role="status">
      {expiresAt ? `已记住，到期 ${formatExpiry(expiresAt)}（只保存在这个浏览器）` : "填你登录账号的名字；会在这个浏览器记 1 年"}{" "}
      {(expiresAt || readUserToken(currentName)) && <button type="button" onClick={clear} style={linkStyle}>清除</button>}{" "}
      {currentName && nameProblem === NEED_LOGIN_MESSAGE && (
        <button type="button" onClick={() => setDialog(currentName)} style={linkStyle}>登录</button>
      )}{" "}
      {logoutError && <span role="alert">{logoutError}</span>}
      <Modal title="登录" open={dialog !== null} onCancel={close} footer={null} destroyOnHidden
        mask={{ closable: !busy }} keyboard={!busy} closable={!busy}>
        <div style={{ display: "grid", gap: 12 }}>
          <div>名字 {dialog}</div>
          <Input.Password aria-label="密码" placeholder="密码" value={password}
            onChange={(e) => setPassword(e.target.value)} onPressEnter={submit} autoComplete="off" disabled={busy} />
          {error && <div role="alert" style={{ color: "var(--danger, #cf1322)" }}>{error}</div>}
          <Button type="primary" aria-label="登录" aria-busy={busy} disabled={busy} loading={busy} onClick={submit}>登录</Button>
        </div>
      </Modal>
    </span>
  );
}
