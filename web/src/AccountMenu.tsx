import { Alert, Button, Dropdown, Modal } from "antd";
import type { MenuProps } from "antd";
import { useEffect, useState } from "react";
import { fetchConfigTypes, logoutUser } from "./api";
import CreateAccountForm from "./CreateAccountForm";
import LoginForm from "./LoginForm";
import { forgetUserName, IDENTITY_EVENT, readUserName, readUserToken, rememberUserName, sessionNames } from "./identity";

const CREATE = "create-account";
const OTHER = "login-other";
const LOGOUT = "logout";

const read = () => {
  const name = readUserName();
  return { name, loggedIn: Boolean(name && readUserToken(name)), others: sessionNames().filter((n) => n !== name) };
};

/**
 * 右上角的账号：登录一次记 1 年，各页面都以它的身份操作（页面上没有手填名字的地方）。
 * 登录过的账号之间可以直接切换，不用再输密码。
 */
export default function AccountMenu({ onChange }: { onChange: () => void }) {
  const [state, setState] = useState(read);
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  // 打开菜单时问一次服务端当前账号是不是管理员；记下是替谁问的，换账号后不沿用
  const [adminName, setAdminName] = useState("");
  const isAdmin = state.loggedIn && adminName === state.name;

  function checkAdmin(visible: boolean) {
    if (!visible || !state.loggedIn) return;
    const name = state.name;
    fetchConfigTypes({ page: 1, pageSize: 1 }, name)
      .then((page) => setAdminName(page.can_write ? name : ""))
      .catch(() => setAdminName(""));
  }

  useEffect(() => {
    // 页面里读会话时会顺手清过期记录并广播，推迟一拍再读，避免在渲染途中改状态
    const refresh = () => queueMicrotask(() => setState(read()));
    window.addEventListener(IDENTITY_EVENT, refresh);
    window.addEventListener("storage", refresh);
    return () => {
      window.removeEventListener(IDENTITY_EVENT, refresh);
      window.removeEventListener("storage", refresh);
    };
  }, []);

  function use(name: string) {
    rememberUserName(name);
    setState(read());
    onChange();
  }

  async function logout() {
    const name = state.name;
    const done = logoutUser(name);
    forgetUserName();
    setState(read());
    onChange();
    await done.catch(() => setError("服务端注销失败，浏览器已清除会话"));
  }

  const items: MenuProps["items"] = [
    ...state.others.map((name) => ({ key: `use:${name}`, label: `切换到 ${name}` })),
    { key: OTHER, label: "登录其他账号" },
    ...(isAdmin ? [{ key: CREATE, label: "创建账号" }] : []),
    ...(state.loggedIn ? [{ key: LOGOUT, label: "退出登录" }] : []),
  ];
  const onClick: MenuProps["onClick"] = ({ key }) => {
    if (key === OTHER) setOpen(true);
    else if (key === CREATE) setCreating(true);
    else if (key === LOGOUT) void logout();
    else use(key.slice("use:".length));
  };

  return (
    <>
      {state.loggedIn || state.others.length > 0 ? (
        <Dropdown menu={{ items, onClick }} trigger={["click"]} onOpenChange={checkAdmin}>
          <Button>{state.loggedIn ? state.name : "未登录"}</Button>
        </Dropdown>
      ) : (
        <Button type="primary" onClick={() => setOpen(true)}>登录</Button>
      )}
      {error && <Alert type="error" showIcon closable onClose={() => setError(null)} title={error} />}
      {notice && <Alert type="success" showIcon closable onClose={() => setNotice(null)} title={notice} />}
      <Modal title="创建账号" open={creating} onCancel={() => setCreating(false)} footer={null} destroyOnHidden>
        <CreateAccountForm admin={state.name} onDone={(name) => { setCreating(false); setNotice(`账号「${name}」已创建`); }} />
      </Modal>
      <Modal title="账号登录" open={open} onCancel={() => setOpen(false)} footer={null} destroyOnHidden>
        <LoginForm onDone={(name) => { setOpen(false); use(name); }} />
      </Modal>
    </>
  );
}
