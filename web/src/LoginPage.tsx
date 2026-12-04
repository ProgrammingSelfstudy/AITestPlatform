import { Button } from "antd";
import LoginForm from "./LoginForm";
import { rememberUserName, sessionNames } from "./identity";

const SKIP_KEY = "platform.viewOnly";

/** 打开平台先登录：浏览器里一个登录着的账号都没有、这个标签页里也没选「只查看」时显示登录页。 */
export function needsLogin(): boolean {
  try {
    if (window.sessionStorage.getItem(SKIP_KEY)) return false;
  } catch {
    /* 存储不可用就按没选过算 */
  }
  return sessionNames().length === 0;
}

export function setViewOnly(on: boolean): void {
  try {
    if (on) window.sessionStorage.setItem(SKIP_KEY, "1");
    else window.sessionStorage.removeItem(SKIP_KEY);
  } catch {
    /* 同上 */
  }
}

export default function LoginPage({ onDone }: { onDone: () => void }) {
  return (
    <main className="login-page">
      <section className="login-card" aria-label="登录">
        <h3 className="ant-typography">AI 测试平台</h3>
        <LoginForm onDone={(name) => { rememberUserName(name); onDone(); }} />
        {/* 数据本来就公开；没设密码的名字登录不了，从这里进 */}
        <Button type="link" block onClick={() => { setViewOnly(true); onDone(); }}>先不登录，只查看</Button>
      </section>
    </main>
  );
}
