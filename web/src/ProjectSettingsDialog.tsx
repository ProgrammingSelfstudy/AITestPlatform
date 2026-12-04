import { Alert, Input, Modal, Skeleton } from "antd";
import { useEffect, useState } from "react";
import { fetchProjectSettings, saveProjectSettings } from "./api";
import { useRememberedUserName } from "./identity";
import IdentityHint from "./IdentityHint";
import { useGuardedWrite } from "./useGuardedWrite";

/** 项目配置：web 测试链接。发任务时自动带出来，那一次可以改。 */
export default function ProjectSettingsDialog({ project, onClose }: { project: string; onClose: () => void }) {
  const { name: userName, setName: setUserName, expiresAt, forget } = useRememberedUserName();
  const [webUrl, setWebUrl] = useState("");
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState("");
  const write = useGuardedWrite(userName.trim());

  useEffect(() => {
    const controller = new AbortController();
    fetchProjectSettings(project, controller.signal)
      .then((s) => { if (!controller.signal.aborted) { setWebUrl(s.web_url ?? ""); setLoading(false); } })
      .catch((e) => { if (!controller.signal.aborted) setLoadError(e instanceof Error ? e.message : String(e)); });
    return () => controller.abort();
  }, [project]);

  function save() {
    void write.run(async (token) => {
      await saveProjectSettings(project, { web_url: webUrl.trim() || null }, token, userName.trim());
      onClose();
    });
  }

  return (
    <Modal open title="项目配置" okText="保存" cancelText="取消" onOk={save} onCancel={onClose}
      confirmLoading={write.busy} okButtonProps={{ disabled: loading || write.busy }}>
      {loadError && <Alert type="error" showIcon title={loadError} />}
      {write.error && <Alert type="error" showIcon title={write.error} />}
      {loading && !loadError ? <Skeleton active /> : (
        <div style={{ display: "grid", gap: 12 }}>
          <label>
            <div className="mod-field-meta">web 测试链接（网页用例默认打开它，发任务时可以改）</div>
            <Input aria-label="web 测试链接" value={webUrl} placeholder="https://test.example.com" maxLength={2000} onChange={(e) => setWebUrl(e.target.value)} />
          </label>
          <div className="mod-field-meta">安卓测试包链接不在这里配，每次发任务时填。</div>
          <label>
            <div className="mod-field-meta">我是谁</div>
            <Input aria-label="我是谁" value={userName} maxLength={40} onChange={(e) => setUserName(e.target.value)} />
          </label>
          <IdentityHint userName={userName} expiresAt={expiresAt} nameProblem={write.error} onForget={forget} onLogin={() => write.setError(null)} />
        </div>
      )}
      {write.dialog}
    </Modal>
  );
}
