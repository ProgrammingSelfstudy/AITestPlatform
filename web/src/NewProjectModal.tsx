import { Alert, Button, Input, Modal } from "antd";
import { useState } from "react";
import { createProject } from "./api";
import { readUserName } from "./identity";
import { setCurrentProject } from "./project";

/** 新建项目（管理员）。建好后切到新项目；不是管理员时显示服务端的原因。 */
export default function NewProjectModal({ open, onClose, onCreated }: { open: boolean; onClose: () => void; onCreated?: (name: string) => void }) {
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  function close() {
    setError(null);
    setName("");
    onClose();
  }

  async function submit() {
    const trimmed = name.trim();
    if (!trimmed) return;
    setBusy(true);
    setError(null);
    try {
      await createProject(trimmed, readUserName());
      onCreated?.(trimmed);
      close();
      setCurrentProject(trimmed);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal
      title="新建项目"
      open={open}
      onCancel={close}
      footer={[
        <Button key="cancel" onClick={close}>取消</Button>,
        <Button key="ok" type="primary" loading={busy} disabled={!name.trim()} onClick={() => void submit()}>新建并切换</Button>,
      ]}
    >
      <p>项目之间的模块、用例、需求文档、群和账号池都分开。只有管理员能新建，建好后不能改名。</p>
      <Input aria-label="项目名" value={name} maxLength={40} placeholder="例如：需求29" onChange={(e) => setName(e.target.value)} onPressEnter={() => void submit()} />
      {error && <Alert style={{ marginTop: 12 }} type="error" showIcon message={error} />}
    </Modal>
  );
}
