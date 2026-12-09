import { Alert, Button, Table, Tag, Tooltip } from "antd";
import type { TableColumnsType } from "antd";
import { useEffect, useState } from "react";
import { fetchConfigTypes, fetchProjects, type ProjectSummary } from "./api";
import { NEED_ADMIN_HINT } from "./ConfigsPage";
import { useRememberedUserName } from "./identity";
import NewProjectModal from "./NewProjectModal";
import { currentProject, setCurrentProject } from "./project";
import ProjectSettingsDialog from "./ProjectSettingsDialog";
import { formatDate } from "./runUi";

/**
 * 参数配置 → 项目：看全部项目，新建项目（管理员），配置各项目的 web 测试链接，设为当前项目。
 * 项目之间的模块、用例、需求文档、群、账号池都分开；项目不能改名、不能删除。
 */
export default function ProjectsPage() {
  const { name } = useRememberedUserName();
  const userName = name.trim();
  const [projects, setProjects] = useState<ProjectSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [canWrite, setCanWrite] = useState(false);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  const reload = () => setReloadKey((k) => k + 1);
  const current = currentProject();

  useEffect(() => {
    const controller = new AbortController();
    fetchProjects(controller.signal)
      .then((rows) => { setProjects(rows); setError(null); })
      .catch((e: unknown) => { if (!controller.signal.aborted) setError(e instanceof Error ? e.message : "加载失败"); });
    return () => controller.abort();
  }, [reloadKey]);

  useEffect(() => {
    if (!userName) { setCanWrite(false); return; }
    fetchConfigTypes({ page: 1, pageSize: 1 }, userName).then((page) => setCanWrite(page.can_write)).catch(() => setCanWrite(false));
  }, [userName]);

  const columns: TableColumnsType<ProjectSummary> = [
    { title: "编号", width: 70, render: (_: unknown, __, index) => index + 1 },
    { title: "项目", dataIndex: "name", render: (value: string) => <>{value}{value === current && <Tag color="blue" style={{ marginLeft: 8 }}>当前</Tag>}</> },
    { title: "模块数", dataIndex: "modules", width: 90 },
    { title: "用例数", dataIndex: "cases", width: 90 },
    { title: "web 测试链接", dataIndex: "web_url", render: (value: string | null) => (value ? <span className="mono">{value}</span> : "未配置") },
    { title: "建立时间", dataIndex: "created_at", width: 170, render: (value: string) => formatDate(value) },
    {
      title: "操作",
      width: 170,
      render: (_: unknown, row) => (
        <span>
          <Button type="link" size="small" aria-label={`配置${row.name}`} onClick={() => setEditing(row.name)}>配置</Button>
          <Button type="link" size="small" aria-label={`切换到${row.name}`} disabled={row.name === current} onClick={() => setCurrentProject(row.name)}>设为当前</Button>
        </span>
      ),
    },
  ];

  return (
    <div className="config-page">
      <div className="page-heading">
        <div className="page-title-block">
          <nav className="config-crumb" aria-label="配置层级">
            <a href="#/configs">参数配置</a>
            <span className="breadcrumb-sep" aria-hidden="true">/</span>
            <strong>项目（projects）</strong>
          </nav>
          <p className="page-desc">项目之间的模块、用例、需求文档、群和账号池都分开。右上角也能切换当前项目。只有管理员能新建项目；项目不能改名、不能删除。</p>
        </div>
      </div>
      {error && <div className="config-error" role="alert">加载项目失败：{error}</div>}
      {!canWrite && <Alert type="info" showIcon title={`看和配置测试链接不需要管理员；${NEED_ADMIN_HINT}后才能新建项目`} />}
      <div className="config-toolbar">
        <Tooltip title={canWrite ? undefined : NEED_ADMIN_HINT}>
          <span><Button type="primary" disabled={!canWrite} onClick={() => setCreating(true)}>新建项目</Button></span>
        </Tooltip>
        <Button onClick={reload}>刷新</Button>
      </div>
      <Table<ProjectSummary> rowKey="name" columns={columns} dataSource={projects ?? []} loading={projects === null && !error} pagination={false} locale={{ emptyText: "还没有项目" }} />
      <NewProjectModal open={creating} onClose={() => setCreating(false)} />
      {editing && <ProjectSettingsDialog project={editing} onClose={() => { setEditing(null); reload(); }} />}
    </div>
  );
}
