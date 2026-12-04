import { Segmented } from "antd";
import { useState } from "react";
import AdminChat from "./AdminChat";
import GroupChat from "./GroupChat";

/** 群聊页替换原来的管理员对话；旧对话先留着（它能提议新建模块、生成用例、发起测试，群里还没有这三样）。 */
export default function ChatTabs({ moduleId }: { moduleId?: string }) {
  const [view, setView] = useState<"group" | "admin">("group");
  const group = moduleId ? "模块群" : "总监群";
  return (
    <>
      <Segmented aria-label="对话方式" value={view} onChange={(v) => setView(v as "group" | "admin")} options={[{ value: "group", label: group }, { value: "admin", label: "旧版管理员" }]} />
      <div style={{ marginTop: 12 }}>{view === "group" ? <GroupChat moduleId={moduleId} /> : <AdminChat moduleId={moduleId} />}</div>
    </>
  );
}
