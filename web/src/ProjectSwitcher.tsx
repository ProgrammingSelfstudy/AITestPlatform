import { Select } from "antd";
import { useEffect, useState } from "react";
import { fetchProjects, type ProjectSummary } from "./api";
import NewProjectModal from "./NewProjectModal";
import { currentProject, setCurrentProject } from "./project";

const NEW = "__new__";

/** 右上角的项目切换：项目之间的模块、用例、需求文档、群、账号池都分开。完整的项目管理在「参数配置 → 项目」。 */
export default function ProjectSwitcher() {
  const [projects, setProjects] = useState<ProjectSummary[]>([]);
  const [creating, setCreating] = useState(false);
  const project = currentProject();

  useEffect(() => {
    fetchProjects().then(setProjects).catch(() => setProjects([]));
  }, []);

  // 列表里没有当前项目（比如还没读到）时也要显示它
  const names = projects.map((p) => p.name);
  if (!names.includes(project)) names.unshift(project);

  return (
    <>
      <Select
        aria-label="当前项目"
        size="small"
        style={{ minWidth: 140 }}
        value={project}
        onChange={(v) => (v === NEW ? setCreating(true) : setCurrentProject(v))}
        options={[
          ...names.map((n) => {
            const cases = projects.find((p) => p.name === n)?.cases;
            return { value: n, label: cases === undefined ? `项目：${n}` : `项目：${n}（${cases} 条用例）` };
          }),
          { value: NEW, label: "＋ 新建项目" },
        ]}
      />
      <NewProjectModal open={creating} onClose={() => setCreating(false)} />
    </>
  );
}
