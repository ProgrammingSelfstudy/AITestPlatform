import type { Target } from "./targets";
// 与平台 API 的公开字段对应。

import { cleanName, forgetUserName, forgetUserToken, readUserName, readUserToken, rememberUserName, rememberUserToken } from "./identity";

export type DeviceStatus = "idle" | "busy" | "offline";

export interface Device {
  serial: string;
  platform: string;
  model: string | null;
  os_version: string | null;
  screen_w: number | null;
  screen_h: number | null;
  status: DeviceStatus;
}

export interface ModelSourceCap {
  source: "claude_cli" | "codex_exec";
  vision: boolean;
}

export interface NodeView {
  node_id: string;
  online: boolean;
  caps: { node_version: string; os: string; model_sources: ModelSourceCap[] };
  devices: Device[];
  last_seen: string;
}

export type RunStatus = "queued" | "assigned" | "running" | "judging" | "finished" | "blocked" | "cancelled" | "node_lost";
export type Verdict = "passed" | "failed" | "uncertain";
export type FinalResult = Verdict | "blocked";
export type JudgeStatus = "completed" | "failed" | "not_run";
export type BlockedReason = "setup" | "link" | "node_lost" | "stuck" | "quota" | "other" | "skipped";

interface RoleModel {
  source: ModelSourceCap["source"];
  model: string | null;
  effort: string | null;
}

interface TaskInfo {
  task_id: string;
  project: string;
  node_id: string;
  created_at: string;
  executor: RoleModel;
  judge: RoleModel;
}

export interface TaskSummary extends TaskInfo {
  run_count: number;
  status_counts: Record<RunStatus, number>;
  result_summary: string;
}

export interface RunView {
  run_id: string;
  code: string;
  case_version: number;
  status: RunStatus;
  executor_result: Verdict | null;
  judge_status: JudgeStatus | null;
  final_result: FinalResult | null;
  blocked_reason: BlockedReason | null;
  queued_at: string;
  started_at: string | null;
  finished_at: string | null;
  device_serial: string | null;
  /** 这次执行跑的端 */
  target?: Target;
  web_url?: string | null;
}

export interface TaskDetail extends TaskInfo {
  runs: RunView[];
  targets?: Target[];
  /** 本次用的 web 测试链接、测试包链接（都去掉了查询串） */
  web_url?: string | null;
  package_url?: string | null;
}

interface Expected {
  idx: number;
  text: string;
}

export interface RunStep {
  idx: number;
  at_ms?: number | null;
  tool: string;
  args: { target?: string | null; point?: [number, number] | null; value?: unknown } | null;
  result: { new_labels?: string[] | null } | null;
  file_ref: string | null;
  ts: string;
}

export interface JudgeItem {
  idx: number;
  expected_text: string;
  verdict: Verdict;
  evidence: string;
  file_refs: string[];
}

/** 多个判定员同时评审同一份证据时，每个判定员各自的结果（单判定员的 run 没有） */
export interface JudgeOpinion {
  /** 0 是主判定员，1 起是其他判定员 */
  seq: number;
  source: string;
  model: string | null;
  effort: string | null;
  judge_status: "completed" | "failed" | "not_run";
  final_result: "passed" | "failed" | "uncertain";
  items: JudgeItem[];
}

export interface Recording {
  seq: number;
  url: string;
  size: number;
  start_epoch_ms: number | null;
  duration_ms: number | null;
}

export interface RunDetail extends RunView {
  task_id: string;
  case_spec: { code: string; title: string; steps: string[]; expected: Expected[] };
  executor_reason: string | null;
  cost: { model?: string | null; effort?: string | null; wall_s?: number; tool_calls?: number } | null;
  run_steps: RunStep[];
  judge_items: JudgeItem[];
  /** 多个判定员时每个人各自的结果；单判定员为空数组 */
  judge_opinions?: JudgeOpinion[];
  files: string[];
  file_urls: Record<string, string>;
  recordings: Recording[];
  evidence_expires_at: number;
  evidence_key_id: string;
}

export type ReviewMark = "correct" | "passed" | "failed";

export interface ReviewSubmission {
  item_idx: number | null;
  mark: ReviewMark;
  note: string | null;
  reviewer: string;
}

export interface ReviewRecord extends ReviewSubmission {
  id: string;
  run_id: string;
  judge_verdict: Verdict;
  created_at: string;
}

export interface RunReviews {
  history: ReviewRecord[];
  current: ReviewRecord[];
}

export interface ReviewStats {
  reviewed: number;
  judge_correct_rate: number | null;
}

export interface CaseSummary {
  code: string;
  title: string;
  should_fail: boolean;
  status: string;
  blocked_reason: string | null;
  /** 生成的用例要先复核和人工确认（approved）才能执行；导入的老用例恒为 approved */
  review_status: ReviewStatus;
}

/** 生成用例的复核状态：评审员的「通过」（reviewed_ok）只是意见，必须人确认（approved）才能执行 */
export type ReviewStatus = "draft" | "reviewed_ok" | "needs_human" | "approved" | "rejected";

/** partial = 部分完成：已经生成的保留，可以「继续生成」只生成还没生成的 */
export type CasegenStatus = "queued" | "running" | "finished" | "failed" | "cancelled" | "partial";

export interface CasegenRequestView {
  id: string;
  status: CasegenStatus;
  /** 失败原因或成功说明，原样给用户看 */
  detail: string;
  requested_at: string;
  /** 大纲里已经生成的条数 / 大纲总条数（还没出大纲都是 0） */
  done?: number;
  total?: number;
  /** 当前这一步开始计时的时间（只有生成中才有）和每步时限（秒），用来显示倒计时 */
  step_started_at?: string | null;
  step_timeout_s?: number;
}

export interface ModuleView {
  id: string;
  name: string;
  created_at: string;
  case_count: number;
  approved_count: number;
  needs_human_count: number;
  /** 排队、分配、执行、判定中的 run 数；大于 0 就是「测试中」，此时才用指挥台布局 */
  active_runs: number;
  latest_request: CasegenRequestView | null;
}

export interface LatestRun {
  run_id: string;
  task_id: string;
  status: string;
  final_result: "passed" | "failed" | "uncertain" | "blocked" | null;
  blocked_reason: string | null;
  /** 条件不足被跳过时的具体原因（blocked_reason 是 skipped 才有） */
  skip_reason: string | null;
  queued_at: string;
}

export interface ModuleCase {
  /** 要用哪个身份的测试账号（参数配置「用户类型」里的编码）；null = 不限 */
  account_identity?: string | null;
  code: string;
  title: string;
  /** 用例勾选的端 */
  targets: Target[];
  /** 网页端入口：App 内嵌网页，或手机浏览器打开链接 */
  web_entry?: "in_app" | "url" | null;
  web_url?: string | null;
  /** 每个端最近一次执行；没跑过的端不在里面 */
  latest_runs?: (LatestRun & { target: Target })[];
  level: string;
  /** 生成时依据的需求条目编号 */
  req_codes?: string[];
  preconditions: string[];
  origin: "imported" | "generated";
  review_status: ReviewStatus;
  /** 评审员的意见和人的备注，原样显示 */
  review_note: string;
  steps: string[];
  expected: string[];
  latest_run: LatestRun | null;
}

export interface CasegenRequestDetail {
  id: string;
  module: string;
  status: CasegenStatus;
  detail: string;
  ui_links: string[];
  screenshot_count: number;
  doc_sha256: string;
  requested_at: string;
}

/** 创建任务的必填项：模块、需求文档、UI 图链接、UI 区域截图（base64，AI 只看截图，不会打开链接） */
export interface CasegenInput {
  module: string;
  doc: string;
  ui_links: string[];
  screenshots: { data_b64: string }[];
  node_id: string;
  writer_role?: string;
  reviewer_role?: string;
  /** 要覆盖的端 */
  targets?: Target[];
}

/** 一个角色 = 某个岗位（执行员 / 判定员）可选的一个来源和它的模型。新增角色或模型只改服务端配置。 */
export interface ModelRole {
  id: string;
  slot: "executor" | "judge" | "case_writer" | "planner" | "ui_review";
  name: string;
  source: string;
  default: { model: string; effort: string | null };
  /** efforts 为空表示该模型没有单独的推理强度档位（强度已写进模型名） */
  models: { model: string; efforts: string[] }[];
}

export interface Models {
  roles: ModelRole[];
}

/** 每个岗位最多几个角色（和 crates/protocol 的 RoleSlot::MAX_PER_SLOT 保持一致，服务端保存时也会校验） */
export const ROLE_SLOT_LIMIT = 3;

/** 模型来源。只有 openai_api（Key 在服务端）和 deepseek 用 API Key，其余是本机会员登录（规则 1）。 */
export const ROLE_SOURCES: { value: string; label: string; needsKey: boolean; available: boolean; hint: string }[] = [
  { value: "openai_api", label: "OpenAI（API）", needsKey: false, available: true, hint: "能当执行员、测试用例、管理员、UI 走查（UI 走查目前只能配置和检测）。按量计费，Key 在服务端；模型要先在参数配置 openai 里填价格" },
  { value: "codex_exec", label: "Codex（本机 ChatGPT 登录）", needsKey: false, available: false, hint: "已停用：GPT 只用 OpenAI（API）" },
  { value: "claude_cli", label: "Claude（本机会员登录）", needsKey: false, available: true, hint: "能当判定员、测试用例、管理员、UI 走查" },
  { value: "agy", label: "Gemini（agy，个人账号登录）", needsKey: false, available: true, hint: "能当执行员（已在真机跑通登录和退出登录）、判定员、管理员；执行员没有「卡住后续跑」，只有整体超时；模型名已带推理强度" },
  { value: "deepseek", label: "DeepSeek（API Key）", needsKey: true, available: false, hint: "运行器还在开发中，暂时不能配置" },
];

export type CheckStatus = "unchecked" | "checking" | "ok" | "not_logged_in" | "quota_exhausted" | "failed";

export interface RoleCheck {
  status: CheckStatus;
  /** 失败时的原始错误（已脱敏，不含 Key），要原样给用户看 */
  detail: string | null;
  checked_at: string | null;
}

/** 节点上报的一个角色：配置 + 是否已配 Key（只有布尔，永远不回显 Key）+ 最近一次检测 */
export interface RoleView extends ModelRole {
  key_configured: boolean;
  check: RoleCheck;
}

export interface NodeRoles {
  /** 节点离线时拿不到角色，页面要明确提示 */
  online: boolean;
  roles: RoleView[];
  /** 你能不能用这个节点发起任务：没填名字为 null。数据大家都能看 */
  mine: boolean | null;
  /** 名字没登记等原因，原样显示 */
  name_problem: string | null;
  /** 能不能改角色、做检测（管理员） */
  can_manage?: boolean;
}

/** 保存时提交的角色。api_key 只在需要新设或更换 Key 时填；不填表示保持原来的。 */
export interface RoleInput extends ModelRole {
  api_key?: string;
}

export type ScriptStatus = "candidate" | "self_check_passed" | "approved" | "rejected" | "retired";

export interface Regression {
  id: string;
  passed: boolean;
  serial: string;
  detail: string;
  duration_ms: number;
  created_at: string;
}

/** 自愈分诊：locator_broken 定位失效（已产出修复候选）、business_bug 业务行为错误（保留失败）、unsure 分不清（交人工） */
export interface Triage {
  regression_id: string;
  verdict: "locator_broken" | "business_bug" | "unsure";
  reason: string;
  healed_script_id: string | null;
  healed_version: number | null;
  created_at: string;
}

/** 页面发起的回归请求：排队 → 节点领取运行 → 完成（得到结论）或失败（没得到结论）。结论本身在 last_regression。 */
export interface RegressionRequest {
  id: string;
  node_id: string;
  status: "queued" | "running" | "finished" | "failed" | "cancelled";
  detail: string;
  requested_at: string;
}

/** 回归脚本的一个版本（只有元数据，不含源码） */
export interface ScriptRow {
  id: string;
  case_code: string;
  case_title: string;
  version: number;
  case_version: number;
  source_run_id: string;
  file_names: string[];
  gen_source: "claude_cli" | "codex_exec";
  gen_model: string | null;
  gen_effort: string | null;
  notes: string;
  status: ScriptStatus;
  status_note: string | null;
  last_regression: Regression | null;
  last_request: RegressionRequest | null;
  last_triage: Triage | null;
  /** 自愈产出的候选：它是从哪个版本修来的 */
  healed_from: string | null;
  created_at: string;
  updated_at: string;
}

export interface NewTask {
  project: string;
  node_id: string;
  case_codes: string[];
  executor: { role: string; model: string; effort?: string };
  judge: { role: string; model: string };
  /** 其他判定员：和 judge 同时评审同一份证据、各自出结论；不能和 judge 或彼此重复 */
  more_judges?: { role: string; model: string }[];
  targets?: Target[];
  web_url?: string;
  /** 安卓测试包（APK 直链）：开跑前先卸载再安装 */
  package_url?: string;
}

async function request(path: string, options: RequestInit): Promise<Response> {
  let response: Response;
  try {
    response = await fetch(path, { cache: "no-store", ...options });
  } catch {
    throw new Error("无法连接平台服务端");
  }
  if (!response.ok) {
    const body = await response.text().catch(() => "");
    throw new Error(body || `服务端返回 ${response.status}`);
  }
  return response;
}

async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
  const response = await request(path, { signal });
  try {
    return (await response.json()) as T;
  } catch {
    throw new Error("服务端返回的数据格式无效");
  }
}

function post(path: string, body: object, token: string, extraHeaders: Record<string, string> = {}) {
  return request(path, {
    method: "POST",
    redirect: "error",
    headers: { "Content-Type": "application/json", "X-Requested-With": "ai-test-platform", "x-review-token": token, ...extraHeaders },
    body: JSON.stringify(body),
  });
}

export interface ProjectSettings {
  web_url: string | null;
}
export const fetchProjectSettings = (project: string, signal?: AbortSignal) => get<ProjectSettings>(`/api/projects/${encodeURIComponent(project)}/settings`, signal);
export async function saveProjectSettings(project: string, settings: ProjectSettings, token: string, userName: string): Promise<void> {
  await post(`/api/projects/${encodeURIComponent(project)}/settings`, settings, token, userHeaders(userName));
}

export const fetchNodes = (signal?: AbortSignal) => get<NodeView[]>("/api/nodes", signal);
export const fetchTasks = (signal?: AbortSignal) => get<TaskSummary[]>("/api/tasks", signal);
export const fetchTask = (id: string, signal?: AbortSignal) => get<TaskDetail>(`/api/tasks/${encodeURIComponent(id)}`, signal);
export const fetchRun = (id: string, signal?: AbortSignal) => get<RunDetail>(`/api/runs/${encodeURIComponent(id)}`, signal);
const runReviewsPath = (id: string) => `/api/runs/${encodeURIComponent(id)}/reviews`;
export const fetchRunReviews = (id: string, signal?: AbortSignal) => get<RunReviews>(runReviewsPath(id), signal);
export const fetchReviewStats = (signal?: AbortSignal) => get<ReviewStats>("/api/reviews/stats", signal);
export const fetchModels = (signal?: AbortSignal) => get<Models>("/api/models", signal);
export const fetchScripts = (project: string, signal?: AbortSignal) =>
  get<ScriptRow[]>(`/api/projects/${encodeURIComponent(project)}/scripts`, signal);
export const fetchCases = (project: string, signal?: AbortSignal) =>
  get<CaseSummary[]>(`/api/projects/${encodeURIComponent(project)}/cases`, signal);

/** `userName` 是发起人的账号名。要是设了密码并登录着的账号；任务记在这个账号名下。 */
export async function createTask(task: NewTask, token: string, userName: string): Promise<{ task_id: string; run_ids: string[]; skipped: { code: string; reason: string }[] }> {
  const response = await post("/api/tasks", task, token, userHeaders(userName));
  return response.json();
}

export async function cancelRun(id: string, token: string): Promise<void> {
  await post(`/api/runs/${encodeURIComponent(id)}/cancel`, {}, token);
}

/** 获准、下线、拒绝脚本：人的决定，用审核口令。原因下线和拒绝必填，获准可不写。 */
export async function decideScript(id: string, action: "approve" | "retire" | "reject", note: string, token: string): Promise<void> {
  await post(`/api/scripts/${encodeURIComponent(id)}/${action}`, { note }, token);
}

/** 在节点上排一次回归：审核口令加个人令牌（和发起任务同一套），个人令牌只在本次请求中使用。 */
export async function requestRegression(scriptId: string, nodeId: string, token: string, userName: string): Promise<void> {
  await post(`/api/scripts/${encodeURIComponent(scriptId)}/regress`, { node_id: nodeId }, token, userHeaders(userName));
}

/** 取消还在排队的回归请求；节点已经领走的取消不了。 */
export async function cancelRegression(requestId: string, token: string, userName: string): Promise<void> {
  await post(`/api/regression-requests/${encodeURIComponent(requestId)}/cancel`, {}, token, userHeaders(userName));
}

export async function submitReview(id: string, review: ReviewSubmission, token: string): Promise<number> {
  try {
    const response = await fetch(runReviewsPath(id), {
      method: "POST",
      cache: "no-store",
      redirect: "error",
      headers: {
        "Content-Type": "application/json",
        "X-Requested-With": "ai-test-platform",
        "x-review-token": token,
      },
      body: JSON.stringify(review),
    });
    return response.status;
  } catch {
    throw new Error("无法提交审核，请检查连接后重试");
  }
}

export function evidenceUrl(run: RunDetail, name: string): string | undefined {
  return run.file_urls[name];
}

// ---------------------------------------------------------------- 角色与模型配置（只有管理员能改）

const rolesPath = (nodeId: string) => `/api/nodes/${encodeURIComponent(nodeId)}/roles`;
/** 「我是谁」用百分号编码传名字。已登录时一并带上该名字的会话令牌。 */
function userHeaders(userName: string): Record<string, string> {
  const name = cleanName(userName);
  if (!name) return {};
  const headers: Record<string, string> = { "x-user-name": encodeURIComponent(name) };
  const token = readUserToken(name);
  if (token) headers["x-user-token"] = token;
  return headers;
}

export async function fetchNodeRoles(nodeId: string, userName: string, signal?: AbortSignal): Promise<NodeRoles> {
  const response = await request(rolesPath(nodeId), { signal, headers: userHeaders(userName) });
  try {
    return (await response.json()) as NodeRoles;
  } catch {
    throw new Error("服务端返回的数据格式无效");
  }
}

/** 整体替换该节点的角色配置，服务端转给节点写入本机；Key 只经这一次转手，不落库。 */
export async function saveNodeRoles(nodeId: string, roles: RoleInput[], token: string, userName: string): Promise<void> {
  await post(rolesPath(nodeId), { roles }, token, userHeaders(userName));
}

/** 节点还没有任何角色时，用服务端模板（config/models.json）初始化，不带 Key。 */
export async function initNodeRoles(nodeId: string, token: string, userName: string): Promise<void> {
  await post(`${rolesPath(nodeId)}/init-template`, {}, token, userHeaders(userName));
}

/** 让节点真调一次模型，检测这个角色能不能用；结果通过 fetchNodeRoles 轮询得到。 */
export async function checkNodeRole(nodeId: string, roleId: string, token: string, userName: string): Promise<void> {
  await post(`${rolesPath(nodeId)}/${encodeURIComponent(roleId)}/check`, {}, token, userHeaders(userName));
}

// ---------------------------------------------------------------- 模块、用例生成与复核

export const fetchModules = (project: string, signal?: AbortSignal) =>
  get<ModuleView[]>(`/api/projects/${encodeURIComponent(project)}/modules`, signal);
export const fetchModuleCases = (moduleId: string, signal?: AbortSignal) =>
  get<ModuleCase[]>(`/api/modules/${encodeURIComponent(moduleId)}/cases`, signal);
export const fetchCasegenRequest = (id: string, signal?: AbortSignal) =>
  get<CasegenRequestDetail>(`/api/casegen-requests/${encodeURIComponent(id)}`, signal);

/** 继续生成：只有发起这个生成请求的人能点；已经生成的用例保留，只生成大纲里还没生成的 */
export async function resumeCasegenRequest(requestId: string, token: string, userName: string): Promise<void> {
  await post(`/api/casegen-requests/${encodeURIComponent(requestId)}/resume`, {}, token, userHeaders(userName));
}

/** 创建任务（生成用例）：模块、需求文档、UI 链接、区域截图都必填，缺哪项服务端说哪项；要登录账号 */
export async function createCasegenRequest(project: string, input: CasegenInput, token: string, userName: string): Promise<{ request_id: string; module_id: string; doc_id: string }> {
  const response = await post(`/api/projects/${encodeURIComponent(project)}/casegen-requests`, input, token, userHeaders(userName));
  return response.json();
}

/** 人的决定：批准（才能执行）或拒绝。评审员有疑问（needs_human）的用例，批准时必须写备注。只有发起这个模块生成请求的人能操作。 */
export async function decideCase(moduleId: string, code: string, decision: "approve" | "reject", note: string, token: string, userName: string): Promise<void> {
  await post(`/api/modules/${encodeURIComponent(moduleId)}/cases/${encodeURIComponent(code)}/decision`, { decision, note }, token, userHeaders(userName));
}

/** 一键批准评审员认为没问题的（reviewed_ok）；needs_human 的不在内，必须逐条处理。返回批准了几条。 */
export async function approveReviewed(moduleId: string, token: string, userName: string): Promise<number> {
  const response = await post(`/api/modules/${encodeURIComponent(moduleId)}/approve-reviewed`, {}, token, userHeaders(userName));
  return ((await response.json()) as { approved: number }).approved;
}

// ---------------------------------------------------------------- 选应用 → 检查本机环境 → 取模型

export type AppLogin = "ok" | "not_logged_in" | "wrong_auth" | "not_applicable";

/** 应用里的一个模型。efforts 为空表示没有单独的推理强度档位（强度已写进模型名，如 agy）。 */
export interface AppModel {
  id: string;
  display: string;
  efforts: string[];
  default_effort: string | null;
}

/** 四个应用各一项。scanned=false 表示还没检查过，其余字段不存在。 */
export interface AppView {
  /** claude_cli / codex_exec / agy / deepseek */
  source: string;
  scanned: boolean;
  installed?: boolean;
  version?: string | null;
  login?: AppLogin;
  /** 登录检查的说明（不含账号信息），原样显示 */
  login_detail?: string;
  models?: AppModel[];
  /** 模型列表的来源说明（例如 Claude 命令行不能列模型，这里是别名建议、可手填），原样显示 */
  models_note?: string;
  scanned_at?: string;
}

export interface NodeApps {
  /** 节点离线时拿不到检查结果 */
  online: boolean;
  apps: AppView[];
  mine: boolean | null;
  name_problem: string | null;
  can_manage?: boolean;
}

export async function fetchNodeApps(nodeId: string, userName: string, signal?: AbortSignal): Promise<NodeApps> {
  const response = await request(`/api/nodes/${encodeURIComponent(nodeId)}/apps`, { signal, headers: userHeaders(userName) });
  try {
    return (await response.json()) as NodeApps;
  } catch {
    throw new Error("服务端返回的数据格式无效");
  }
}

/** 让节点检查本机有没有这个应用、怎么登录的、有哪些模型。只跑本地命令，不调模型、不花额度，不需要审核口令。结果靠 fetchNodeApps 轮询得到。 */
export async function scanNodeApp(nodeId: string, source: string, userName: string): Promise<void> {
  await post(`/api/nodes/${encodeURIComponent(nodeId)}/apps/${encodeURIComponent(source)}/scan`, {}, "", userHeaders(userName));
}

// ---------------------------------------------------------------- 谁在用

/** 管理员建账号（`admin` 是当前登录的管理员名）：名字没被占就登记成功；密码服务端只存哈希。 */
export async function createUser(name: string, password: string, admin: string): Promise<string> {
  const response = await post("/api/users", { name, password }, "", userHeaders(admin));
  const result = await response.json().catch(() => null) as { name?: unknown } | null;
  if (typeof result?.name !== "string" || !result.name) throw new Error("创建账号的响应格式无效");
  return result.name;
}

export async function loginUser(name: string, password: string): Promise<string> {
  const response = await post("/api/login", { name, password }, "");
  const result = await response.json().catch(() => null) as { name?: unknown; token?: unknown } | null;
  if (result?.name !== cleanName(name) || typeof result.token !== "string" || !result.token) throw new Error("登录响应格式无效");
  rememberUserToken(result.name, result.token);
  // 同一个名字重新登录：清掉旧记录，让名字和新会话一起重新计时
  if (readUserName() === result.name) {
    forgetUserName();
    rememberUserName(result.name);
  }
  return result.name;
}

export async function logoutUser(name: string): Promise<void> {
  const headers = userHeaders(name);
  forgetUserToken(name);
  if (headers["x-user-token"]) await post("/api/logout", {}, "", headers);
}

/** 登记过的名字，给「我是谁」做提示。 */
export const fetchUsers = (signal?: AbortSignal) => get<string[]>("/api/users", signal);

// ---------------------------------------------------------------- 管理员：只提议，你点确认才执行

export type ProposalStatus = "pending" | "confirmed" | "dismissed" | "failed";

/** 管理员的一条提议。kind 只有三种：create_module 新建模块 / generate_cases 生成用例（要你补 UI 链接和截图）/ run_tests 对已批准的用例发起测试。 */
export interface AdminProposal {
  id: string;
  kind: "create_module" | "generate_cases" | "run_tests";
  args: { name?: string; module?: string; case_codes?: string[] };
  why: string;
  status: ProposalStatus;
  /** 执行结果或失败原因，原样显示 */
  result: string;
}

export interface AdminMessage {
  id: string;
  author: "user" | "admin";
  text: string;
  /** 管理员没回答成功（没有角色、额度用完、超时…），text 是原因 */
  is_error: boolean;
  created_at: string;
  proposals: AdminProposal[];
}

export interface AdminChat {
  /** 正在等管理员回答 */
  pending: { ask_id: string; since: string } | null;
  messages: AdminMessage[];
}

/** 不传 moduleId = 项目级对话（新建模块等）；传了 = 这个模块自己的对话 */
export const fetchAdminChat = (userName: string, signal?: AbortSignal, moduleId?: string) =>
  request(moduleId ? `/api/admin/chat?module=${encodeURIComponent(moduleId)}` : "/api/admin/chat", { signal, headers: userHeaders(userName) }).then((r) => r.json() as Promise<AdminChat>);

/** 对管理员说一句话。要审核口令；回答由你自己节点上的管理员角色生成，用的是你自己的额度。 */
export async function sendAdminMessage(message: string, token: string, userName: string, moduleId?: string): Promise<void> {
  await post("/api/admin/messages", moduleId ? { message, module_id: moduleId } : { message }, token, userHeaders(userName));
}

/** 确认一条提议：服务端重新核对后用你的身份在节点上执行。返回结果说明和下一步（打开预填的表单、或任务编号）。 */
export async function confirmProposal(id: string, token: string, userName: string): Promise<{ result: string; next: { open_generate?: { module: string }; task_id?: string } | null }> {
  const response = await post(`/api/admin/proposals/${encodeURIComponent(id)}/confirm`, {}, token, userHeaders(userName));
  return response.json();
}

/** 忽略一条提议，不执行任何东西。 */
export async function dismissProposal(id: string, userName: string): Promise<void> {
  await post(`/api/admin/proposals/${encodeURIComponent(id)}/dismiss`, {}, "", userHeaders(userName));
}

// ---------------------------------------------------------------- 参数配置（P1 只读）

export type ConfigStatus = "normal" | "disabled";

export interface ConfigType {
  id: number;
  name: string;
  code: string;
  remark: string;
  status: ConfigStatus;
  item_count: number;
  updated_at: string;
  updated_by: string | null;
}

export interface ConfigItem {
  id: number;
  name: string;
  code: string;
  value: string;
  label: string;
  group_name: string;
  sort: number;
  remark: string;
  status: ConfigStatus;
  updated_at: string;
  updated_by: string | null;
}

export interface Paged<T> {
  total: number;
  page: number;
  page_size: number;
  rows: T[];
  /** 当前这个人能不能改配置（只有登录的管理员） */
  can_write: boolean;
}

export interface ConfigTypeDetail {
  type: ConfigType;
  items: Paged<ConfigItem>;
  can_write: boolean;
}

export interface ConfigTypeInput {
  name: string;
  code?: string;
  remark: string;
  status: ConfigStatus;
}

export interface ConfigItemInput {
  name: string;
  code?: string;
  value: string;
  label: string;
  group_name: string;
  sort: number;
  remark: string;
  status: ConfigStatus;
}

export const fetchConfigTypes = (query: { name?: string; code?: string; page: number; pageSize: number }, userName: string, signal?: AbortSignal) => {
  const params = new URLSearchParams({ page: String(query.page), page_size: String(query.pageSize) });
  if (query.name?.trim()) params.set("name", query.name.trim());
  if (query.code?.trim()) params.set("code", query.code.trim());
  return getWith<Paged<ConfigType>>(`/api/configs?${params}`, userName, signal);
};

export const fetchConfigDetail = (code: string, page: number, pageSize: number, userName: string, signal?: AbortSignal) =>
  getWith<ConfigTypeDetail>(`/api/configs/${encodeURIComponent(code)}?page=${page}&page_size=${pageSize}`, userName, signal);

/** 带「我是谁」和会话令牌的读取：服务端据此告诉页面能不能写 */
async function getWith<T>(path: string, userName: string, signal?: AbortSignal): Promise<T> {
  const response = await request(path, { signal, headers: userHeaders(userName) });
  try {
    return (await response.json()) as T;
  } catch {
    throw new Error("服务端返回的数据格式无效");
  }
}

// 写入只给管理员：身份靠名字 + 登录会话，不需要审核口令。全部用 POST（浏览器写入守卫只管 POST）。
const configPath = (code: string) => `/api/configs/${encodeURIComponent(code)}`;
const adminPost = (path: string, body: object, userName: string) => post(path, body, "", userHeaders(userName));

export const createConfigType = async (input: ConfigTypeInput, userName: string) => { await adminPost("/api/configs", input, userName); };
export const updateConfigType = async (code: string, input: ConfigTypeInput, userName: string) => { await adminPost(`${configPath(code)}/update`, input, userName); };
export const deleteConfigType = async (code: string, userName: string) => { await adminPost(`${configPath(code)}/delete`, {}, userName); };
export const createConfigItem = async (code: string, input: ConfigItemInput, userName: string) => { await adminPost(`${configPath(code)}/items`, input, userName); };
export const updateConfigItem = async (code: string, id: number, input: ConfigItemInput, userName: string) => { await adminPost(`${configPath(code)}/items/${id}/update`, input, userName); };
export const deleteConfigItem = async (code: string, id: number, userName: string) => { await adminPost(`${configPath(code)}/items/${id}/delete`, {}, userName); };

/** 每个岗位最多几个角色：读参数配置里的 role_limit，读不到或值不合法就用默认 ROLE_SLOT_LIMIT（服务端保存时也是这个规则） */
export async function fetchRoleLimits(signal?: AbortSignal): Promise<Record<string, number>> {
  const limits: Record<string, number> = {};
  try {
    const detail = await get<ConfigTypeDetail>("/api/configs/role_limit?page=1&page_size=100", signal);
    if (detail.type.status !== "normal") return limits;
    for (const item of detail.items.rows) {
      const value = Number(item.value.trim());
      if (item.status === "normal" && Number.isInteger(value) && value >= 1 && value <= 20) limits[item.code] = value;
    }
  } catch {
    /* 读不到就全部用默认值 */
  }
  return limits;
}

export interface AccountIdentityOption {
  code: string;
  name: string;
  /** 分组（如「自然用户」「投流用户」），没填为空 */
  group: string;
}

/** 用户来源清单（自然用户 / 投流用户）：只来自参数配置「用户来源」里启用的配置项 */
export const fetchAccountSources = (userName = "", signal?: AbortSignal) => fetchConfigOptions("account_source", userName, signal);

/** 用户类型清单：只来自参数配置「用户类型」里启用的配置项，代码里不放任何固定身份。canWrite = 当前用户是管理员 */
export const fetchAccountIdentities = (userName = "", signal?: AbortSignal) => fetchConfigOptions("account_identity", userName, signal);

async function fetchConfigOptions(typeCode: string, userName: string, signal?: AbortSignal): Promise<{ options: AccountIdentityOption[]; canWrite: boolean }> {
  const detail = await getWith<ConfigTypeDetail>(`/api/configs/${typeCode}?page=1&page_size=100`, userName, signal);
  if (detail.type.status !== "normal") return { options: [], canWrite: detail.can_write };
  const rows = [...detail.items.rows].filter((item) => item.status === "normal").sort((a, b) => a.sort - b.sort || a.code.localeCompare(b.code));
  return { options: rows.map((item) => ({ code: item.code, name: item.name, group: item.group_name ?? "" })), canWrite: detail.can_write };
}

/** 账号池里一个账号：用户名明文；密码只写不回显，只知道「已配置」；没有密文 */
export interface PoolAccount {
  id: string;
  project: string;
  /** 用户名；服务端没配账号密钥时为 null */
  username: string | null;
  password_set: boolean;
  status: "idle" | "leased" | "cooling" | "quarantined";
  /** 身份编码，一个账号可以有多个（主播兼公会长）；空 = 不区分身份 */
  identities: string[];
  /** 用户来源编码（自然用户 / 投流用户）；null = 没标 */
  source: string | null;
}

export const fetchPoolAccounts = (signal?: AbortSignal) => get<PoolAccount[]>("/api/account-pool", signal);

/** 新增账号（管理员）：密码只写不回显 */
export const createPoolAccount = async (input: { username: string; password: string; identities: string[]; source: string | null }, userName: string) => {
  await adminPost("/api/account-pool", input, userName);
};

/** 改密码（管理员）：只写不回显 */
export const setPoolAccountPassword = async (id: string, password: string, userName: string) => {
  await adminPost(`/api/account-pool/${encodeURIComponent(id)}/password`, { password }, userName);
};

/** 删除账号（管理员）；使用中或有使用记录的账号服务端会拒绝 */
export const deletePoolAccount = async (id: string, userName: string) => {
  await adminPost(`/api/account-pool/${encodeURIComponent(id)}/delete`, {}, userName);
};

/** 设置用户来源（管理员）：自然用户 / 投流用户；传 null 表示清除 */
export const setAccountSource = async (id: string, source: string | null, userName: string) => {
  await adminPost(`/api/account-pool/${encodeURIComponent(id)}/source`, { source }, userName);
};

/** 设置账号的全部身份（管理员，整体替换）；传空数组表示清除 */
export const setAccountIdentities = async (id: string, identities: string[], userName: string) => {
  await adminPost(`/api/account-pool/${encodeURIComponent(id)}/identities`, { identities }, userName);
};

export interface ConfigDocument {
  types: { name: string; code: string; remark?: string; status?: ConfigStatus; items?: { name: string; code: string; value: string; label?: string; group_name?: string; sort?: number; remark?: string; status?: ConfigStatus }[] }[];
}

export interface ImportResult {
  created_types: number;
  updated_types: number;
  skipped_types: number;
  created_items: number;
  updated_items: number;
  skipped_items: number;
}

/** 导出全部配置（也是导入文件的模板） */
export const fetchConfigExport = (signal?: AbortSignal) => get<ConfigDocument>("/api/configs/export", signal);

/** 导入：先整体校验再写入；`skip` 已有的编码跳过，`overwrite` 用文件内容覆盖。只给管理员。 */
export async function importConfigs(document: ConfigDocument, mode: "skip" | "overwrite", userName: string): Promise<ImportResult> {
  const response = await adminPost("/api/configs/import", { mode, document }, userName);
  return response.json();
}

/** 流程模板：参数配置里 `flow_template` 类型下的配置项，值是 JSON，岗位对应角色名称 */
export interface FlowTemplate {
  code: string;
  name: string;
  remark: string;
  /** 岗位（executor / judge / case_writer / planner / ui_review）→ 角色名称列表（一个岗位可以配多个，按顺序优先） */
  roles: Record<string, string[]>;
}

/** 岗位的中文名和显示顺序 */
export const SLOT_LABEL: Record<ModelRole["slot"], string> = {
  executor: "执行员",
  judge: "判定员",
  case_writer: "测试用例",
  planner: "管理员",
  ui_review: "UI 走查",
};
export const SLOT_ORDER: ModelRole["slot"][] = ["executor", "judge", "case_writer", "planner", "ui_review"];

/** 解析流程模板的值。每个岗位可以是一个名字（旧格式）或名字列表，统一成列表；格式不对返回 null */
export function parseFlowRoles(value: string): Record<string, string[]> | null {
  try {
    const parsed = JSON.parse(value) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const roles: Record<string, string[]> = {};
    for (const [slot, names] of Object.entries(parsed)) {
      const list = (Array.isArray(names) ? names : [names]).filter((n): n is string => typeof n === "string" && n.trim() !== "").map((n) => n.trim());
      if (list.length > 0) roles[slot] = [...new Set(list)];
    }
    return Object.keys(roles).length > 0 ? roles : null;
  } catch {
    return null;
  }
}

/** 把流程里的角色按岗位顺序写成「执行员：A；判定员：B、C」，给表格显示用 */
export function describeFlowRoles(roles: Record<string, string[]>): string {
  return SLOT_ORDER.filter((slot) => roles[slot]?.length).map((slot) => `${SLOT_LABEL[slot]}：${roles[slot].join("、")}`).join("；");
}

/** 读所有可用的流程模板（类型和配置项都是「正常」、值格式对的）；读不到就当没有，不挡住手动选角色 */
export async function fetchFlowTemplates(signal?: AbortSignal): Promise<FlowTemplate[]> {
  try {
    const detail = await get<ConfigTypeDetail>("/api/configs/flow_template?page=1&page_size=100", signal);
    if (detail.type.status !== "normal") return [];
    return detail.items.rows.flatMap((item) => {
      const roles = item.status === "normal" ? parseFlowRoles(item.value) : null;
      return roles ? [{ code: item.code, name: item.name, remark: item.remark, roles }] : [];
    });
  } catch {
    return [];
  }
}

// ---------------------------------------------------------------- 模块详情：UI 图、用例 CSV、录屏

export interface ModuleShot {
  id: string;
  name: string;
  content_type: string;
  size: number;
  created_at: string;
  created_by: string | null;
}

export interface CaseRecordings {
  code: string;
  title: string;
  run_id: string;
  final_result: LatestRun["final_result"];
  recordings: { seq: number; url: string; duration_ms: number | null; start_epoch_ms: number | null }[];
  expires_at: number;
}

const moduleBase = (moduleId: string) => `/api/modules/${encodeURIComponent(moduleId)}`;

export const fetchModuleShots = (moduleId: string, signal?: AbortSignal) => get<ModuleShot[]>(`${moduleBase(moduleId)}/screenshots`, signal);
export const moduleShotUrl = (moduleId: string, shotId: string) => `${moduleBase(moduleId)}/screenshots/${encodeURIComponent(shotId)}`;
export const fetchModuleRecordings = (moduleId: string, signal?: AbortSignal) => get<CaseRecordings[]>(`${moduleBase(moduleId)}/recordings`, signal);
export const moduleCasesCsvUrl = (moduleId: string) => `${moduleBase(moduleId)}/cases.csv`;

/** 给模块加 UI 图：一次最多 100 张，单张 ≤ 3MB（PNG / JPEG），模块里合计最多 100 张、100MB；同一张图不重复存 */
export async function addModuleShots(moduleId: string, shots: { name: string; data_b64: string }[], token: string, userName: string): Promise<{ added: number; duplicates: number }> {
  const response = await post(`${moduleBase(moduleId)}/screenshots`, { screenshots: shots }, token, userHeaders(userName));
  return response.json();
}

export async function deleteModuleShot(moduleId: string, shotId: string, token: string, userName: string): Promise<void> {
  await post(`${moduleBase(moduleId)}/screenshots/${encodeURIComponent(shotId)}/delete`, {}, token, userHeaders(userName));
}

/** 导入用例 CSV：整体校验，有问题整个文件都不写，错误里写明第几行 */
export async function importModuleCases(moduleId: string, csv: string, token: string, userName: string): Promise<{ inserted: number; updated: number; unchanged: number }> {
  const response = await post(`${moduleBase(moduleId)}/cases/import`, { csv }, token, userHeaders(userName));
  return response.json();
}

export interface ModuleCaseInput {
  code: string;
  title: string;
  targets: Target[];
  web_entry?: "in_app" | "url" | null;
  web_url?: string | null;
  level: string;
  preconditions: string[];
  steps: string[];
  expected: string[];
  account_identity?: string | null;
}

/** 在模块下在线新增一条用例（自动已批准，与 CSV 导入一致） */
export async function createModuleCase(moduleId: string, input: ModuleCaseInput, token: string, userName: string): Promise<{ code: string }> {
  const response = await post(`${moduleBase(moduleId)}/cases`, input, token, userHeaders(userName));
  return response.json();
}

/** 在线编辑本模块单条用例（编号不变；内容真变了才升版本） */
export async function updateModuleCase(moduleId: string, code: string, input: Omit<ModuleCaseInput, "code">, token: string, userName: string): Promise<{ updated: boolean; version: number }> {
  const response = await post(`${moduleBase(moduleId)}/cases/${encodeURIComponent(code)}/update`, input, token, userHeaders(userName));
  return response.json();
}

/** 删除本模块单条用例；若有历史执行或脚本则自动归档隐藏，保护历史证据 */
export async function deleteModuleCase(moduleId: string, code: string, token: string, userName: string): Promise<{ deleted: boolean; archived: boolean }> {
  const response = await post(`${moduleBase(moduleId)}/cases/${encodeURIComponent(code)}/delete`, {}, token, userHeaders(userName));
  return response.json();
}

/** 读文本（导出 CSV 用）：带「我是谁」，错误原样抛出 */
export async function fetchText(path: string, signal?: AbortSignal): Promise<string> {
  const response = await request(path, { signal });
  return response.text();
}

// ---------------------------------------------------------------- 录制用例和试跑

export type StartState = "logged_in" | "logged_out" | "any";
export type TrialStatus = "queued" | "running" | "passed" | "failed" | "error" | "cancelled";

export interface TrialRun {
  id: string;
  case_version: number;
  node_id: string;
  serial: string;
  account_mode: "none" | "identity" | "account";
  account_identity: string | null;
  /** 用到的账号的昵称（页面只看到昵称） */
  account_nickname: string | null;
  start_state: StartState;
  status: TrialStatus;
  detail: string;
  output: string;
  duration_ms: number | null;
  requested_by: string | null;
  requested_at: string;
  finished_at: string | null;
}

export interface RecordedCase {
  id: string;
  code: string;
  title: string;
  preconditions: string[];
  steps: string[];
  expected: { idx: number; text: string }[];
  script: string;
  start_state: StartState;
  version: number;
  updated_by: string | null;
  updated_at: string;
  last_trial: TrialRun | null;
}

export interface NewRecordedCase {
  code: string;
  title: string;
  preconditions: string[];
  steps: string[];
  expected: { idx: number; text: string }[];
  script: string;
  start_state: StartState;
  /** 编号已存在时是否覆盖（旧版本会进历史）。不给就不覆盖 */
  overwrite?: boolean;
}

export interface RecordedVersion {
  version: number;
  title: string;
  preconditions: string[];
  steps: string[];
  expected: { idx: number; text: string }[];
  script: string;
  start_state: StartState;
  saved_by: string | null;
  saved_at: string;
}

export interface NewTrial {
  node_id: string;
  serial: string;
  account_mode: "none" | "identity" | "account";
  account_identity?: string;
  account_id?: string;
}

/** 选账号用：只有昵称、用户类型、状态，没有账号本身和密码 */
export interface TrialAccount {
  id: string;
  nickname: string;
  identities: string[];
  status: string;
  device_serial: string | null;
}

export const fetchRecordedCases = (project: string, signal?: AbortSignal) =>
  get<RecordedCase[]>(`/api/projects/${encodeURIComponent(project)}/recorded-cases`, signal);
export const fetchRecordedCase = (id: string, signal?: AbortSignal) =>
  get<{ case: RecordedCase; trials: TrialRun[] }>(`/api/recorded-cases/${encodeURIComponent(id)}`, signal);
export const fetchTrialAccounts = (project: string, signal?: AbortSignal) =>
  get<TrialAccount[]>(`/api/projects/${encodeURIComponent(project)}/trial-accounts`, signal);

export async function saveRecordedCase(project: string, body: NewRecordedCase, token: string, userName: string): Promise<{ id: string; version: number }> {
  const response = await post(`/api/projects/${encodeURIComponent(project)}/recorded-cases`, body, token, userHeaders(userName));
  return (await response.json()) as { id: string; version: number };
}

export async function setRecordedStartState(id: string, startState: StartState, token: string, userName: string): Promise<void> {
  await post(`/api/recorded-cases/${encodeURIComponent(id)}/start-state`, { start_state: startState }, token, userHeaders(userName));
}

export async function deleteRecordedCase(id: string, token: string, userName: string): Promise<void> {
  await post(`/api/recorded-cases/${encodeURIComponent(id)}/delete`, {}, token, userHeaders(userName));
}

/** 在节点上排一次试跑，要登录账号。 */
export async function createTrial(caseId: string, body: NewTrial, token: string, userName: string): Promise<{ id: string }> {
  const response = await post(`/api/recorded-cases/${encodeURIComponent(caseId)}/trials`, body, token, userHeaders(userName));
  return (await response.json()) as { id: string };
}

export const fetchRecordedVersions = (id: string, signal?: AbortSignal) =>
  get<RecordedVersion[]>(`/api/recorded-cases/${encodeURIComponent(id)}/versions`, signal);

/** 恢复成某个历史版本：存成新版本（版本号继续往上），当前版本进历史。 */
export async function restoreRecordedVersion(id: string, version: number, token: string, userName: string): Promise<{ version: number }> {
  const response = await post(`/api/recorded-cases/${encodeURIComponent(id)}/restore`, { version }, token, userHeaders(userName));
  return (await response.json()) as { version: number };
}

export async function cancelTrial(id: string, token: string, userName: string): Promise<void> {
  await post(`/api/trial-runs/${encodeURIComponent(id)}/cancel`, {}, token, userHeaders(userName));
}

// ---------------------------------------------------------------- 模块群 / 总监群

export interface GroupBrief {
  id: string;
  module_id: string | null;
  module: string | null;
  project: string;
  creator: string;
  status: "active" | "paused" | "stopped";
}

export interface GroupMember {
  id: string;
  kind: "human" | "ai";
  name: string;
  post: string;
  post_label: string;
  duty: string;
  node_role_id: string | null;
  server_role_id: string | null;
}

/** 走查记录带 run_id + shots，用例结果带 request_id + cases，反驳带的是字符串出处 */
export type GroupEvidence = string | { run_id?: string; shots?: { step: number; file: string }[]; request_id?: string; cases?: string[] };

export interface GroupMessage {
  id: string;
  author_kind: "human" | "ai" | "system";
  author_id: string | null;
  text: string;
  mentions: string[];
  evidence: GroupEvidence[];
  is_error: boolean;
  created_at: string;
}

export interface GroupAction {
  id: string;
  message_id: string;
  member_id: string | null;
  kind: string;
  args: Record<string, unknown>;
  why: string;
  status: "pending" | "confirmed" | "dismissed" | "failed" | "rejected";
  result: string;
}

export interface GroupView {
  id: string;
  module_id: string | null;
  creator: string;
  stage: string;
  status: "active" | "paused" | "stopped";
  pause_reason: string;
  budget_turns: number;
  used_turns: number;
  budget_walkthroughs: number;
  used_walkthroughs: number;
  budget_casegen: number;
  used_casegen: number;
  budget_api_usd: number;
  api_spent_usd: number;
  speaking: string | null;
  members: GroupMember[];
  messages: GroupMessage[];
  actions: GroupAction[];
  dossier: { version: number; content: Record<string, unknown>; disputed: Record<string, string> } | null;
  dossier_history: { version: number; note: string; author_id: string | null; created_at: string }[];
  summaries: { stage: string; text: string; created_at: string }[];
  tasks: { no: number; assignee: string | null; kind: "cases" | "other"; title: string; status: "open" | "running" | "done" | "failed"; result: string }[];
  walkthroughs: { run_id: string; goal: string; status: string }[];
}

export interface Decision {
  kind: "question" | "escalation" | "paused" | "cases";
  group_id: string;
  module: string | null;
  action_id: string | null;
  text: string;
  blocking: boolean;
}

export interface ServerRoleBrief {
  id: string;
  name: string;
  slot: string;
  model: string;
  check_status: string;
}

export interface GroupControl {
  run: boolean;
  budget_turns?: number;
  budget_walkthroughs?: number;
  budget_casegen?: number;
  budget_api_usd?: number;
  stage?: string;
}

export interface ServerRole {
  id: string;
  name: string;
  slot: "planner" | "case_writer" | "judge";
  model: string;
  effort: string | null;
  input_usd_per_m: number;
  output_usd_per_m: number;
  max_output_tokens: number;
  check_status: string;
  check_detail: string;
  checked_at: string | null;
}
export type ServerRoleInput = Pick<ServerRole, "name" | "slot" | "model" | "effort" | "input_usd_per_m" | "output_usd_per_m" | "max_output_tokens">;
export interface OpenAiOverview {
  key_configured: boolean;
  key_problem: string | null;
  endpoint: string | null;
  monthly_cap_usd: number;
  month_spent_usd: number;
  by_user: { name: string; calls: number; usd: number }[];
  roles: ServerRole[];
  can_write: boolean;
}
const serverRolePath = (id: string, action: string) => `/api/openai/roles/${encodeURIComponent(id)}/${action}`;
/** OpenAI 服务端角色和上限；任何接口都不返回 Key */
export const fetchOpenAi = (userName: string, signal?: AbortSignal) => getWith<OpenAiOverview>("/api/openai", userName, signal);
export const setOpenAiCap = async (usd: number, userName: string) => { await adminPost("/api/openai/cap", { monthly_cap_usd: usd }, userName); };
export const createServerRole = async (input: ServerRoleInput, userName: string) => { await adminPost("/api/openai/roles", input, userName); };
export const updateServerRole = async (id: string, input: ServerRoleInput, userName: string) => { await adminPost(serverRolePath(id, "update"), input, userName); };
export const deleteServerRole = async (id: string, userName: string) => { await adminPost(serverRolePath(id, "delete"), {}, userName); };
export async function checkServerRole(id: string, userName: string): Promise<{ status: string; detail: string }> {
  const response = await adminPost(serverRolePath(id, "check"), {}, userName);
  return response.json();
}

const groupPath = (id: string) => `/api/groups/${encodeURIComponent(id)}`;
export const fetchGroups = (signal?: AbortSignal) => get<GroupBrief[]>("/api/groups", signal);
export const fetchGroup = (id: string, signal?: AbortSignal) => get<GroupView>(groupPath(id), signal);
export const fetchServerRoles = (signal?: AbortSignal) => get<{ roles: ServerRoleBrief[] }>("/api/openai", signal).then((o) => o.roles);
export const fetchDecisions = (userName: string, signal?: AbortSignal) => getWith<{ count: number; items: Decision[] }>("/api/decisions", userName, signal);

export async function createGroup(target: { module_id: string } | { project: string }, userName: string): Promise<void> {
  await post("/api/groups", target, "", userHeaders(userName));
}
export async function bindGroupMember(group: string, member: string, binding: { node_role_id?: string; server_role_id?: string }, userName: string): Promise<void> {
  await post(`${groupPath(group)}/members/${encodeURIComponent(member)}/bind`, binding, "", userHeaders(userName));
}
export async function controlGroup(group: string, control: GroupControl, userName: string): Promise<void> {
  await post(`${groupPath(group)}/control`, control, "", userHeaders(userName));
}
export async function postGroupMessage(group: string, text: string, mentions: string[], userName: string): Promise<void> {
  await post(`${groupPath(group)}/messages`, { text, mentions }, "", userHeaders(userName));
}
export async function answerGroupAction(group: string, action: string, text: string, userName: string): Promise<void> {
  await post(`${groupPath(group)}/actions/${encodeURIComponent(action)}/answer`, { text }, "", userHeaders(userName));
}

export interface FeishuStatus {
  configured: boolean;
  problem: string | null;
  mirror_all: boolean;
  /** 公用机器人已配的键：default 或岗位 */
  robots: string[];
  /** 模块单独配了的键，按模块标识 */
  module_robots: Record<string, string[]>;
  modules: { id: string; project: string; name: string }[];
  recent_error: string | null;
  can_write: boolean;
}
/** 飞书同步开没开。任何接口都不返回地址和密钥 */
export const fetchFeishu = (signal?: AbortSignal) => get<FeishuStatus>("/api/feishu", signal);
export const fetchFeishuSettings = (userName: string, signal?: AbortSignal) => getWith<FeishuStatus>("/api/feishu", userName, signal);
/** `module` 为空 = 公用机器人 */
const robotPath = (key: string, module: string, tail = "") => `/api/feishu/robots/${encodeURIComponent(key)}${tail}${module ? `?module=${encodeURIComponent(module)}` : ""}`;
export const saveFeishuRobot = async (key: string, module: string, webhook: string, secret: string, userName: string) => { await adminPost(robotPath(key, module), { webhook, secret }, userName); };
export const deleteFeishuRobot = async (key: string, module: string, userName: string) => { await adminPost(robotPath(key, module, "/delete"), {}, userName); };
export const setFeishuMirror = async (mirrorAll: boolean, userName: string) => { await adminPost("/api/feishu/mirror", { mirror_all: mirrorAll }, userName); };
export async function testFeishuRobot(key: string, module: string, userName: string): Promise<{ ok: boolean; detail: string }> {
  const response = await adminPost(robotPath(key, module, "/test"), {}, userName);
  return response.json();
}
