import { Alert, AutoComplete, Button, Drawer, Empty, Form, Input, Modal, Segmented, Select, Skeleton, Table, Tooltip } from "antd";
import type { TableColumnsType } from "antd";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  checkNodeRole,
  fetchNodeApps,
  scanNodeApp,
  fetchNodeRoles,
  fetchNodes,
  initNodeRoles,
  ROLE_SLOT_LIMIT,
  SLOT_LABEL,
  fetchRoleLimits,
  ROLE_SOURCES,
  saveNodeRoles,
  releaseNode,
  forceReleaseNode,
  claimNode,
  type AppModel,
  type CheckStatus,
  type ModelRole,
  type NodeRoles,
  type NodeView,
  type RoleInput,
  type RoleView,
} from "./api";
import { readReviewToken, rememberReviewToken, writeTokenAction } from "./reviewLogic";
import { useUnsavedWarning } from "./unsavedWarning";
import AppsPanel, { type AppRoleDraft } from "./AppsPanel";
import IdentityHint from "./IdentityHint";
import { NEED_LOGIN_MESSAGE, useRememberedUserName } from "./identity";
import ReviewTokenDialog from "./ReviewTokenDialog";
import { formatDate, LoadError } from "./runUi";
import { REFRESH_MS, usePolling } from "./usePolling";
import "./configs.css";
import "./roles.css";

type StatusTone = "pass" | "run" | "que" | "unc" | "lost" | "fail";

interface CheckMeta {
  text: string;
  tone: StatusTone;
  available: boolean;
}

// 检测状态文案与语义色：只有 ok 才是绿色，失败/未登录/额度用完绝不显示绿色
const CHECK_META: Record<CheckStatus, CheckMeta> = {
  unchecked: { text: "未检测", tone: "que", available: false },
  checking: { text: "检测中", tone: "run", available: false },
  ok: { text: "可用", tone: "pass", available: true },
  not_logged_in: { text: "未登录", tone: "unc", available: false },
  quota_exhausted: { text: "额度用完", tone: "lost", available: false },
  failed: { text: "检测失败", tone: "fail", available: false },
};


interface ModelRowField {
  model: string;
  efforts: string[];
}

interface RoleFormValues {
  name: string;
  slot: ModelRole["slot"];
  source: string;
  models: ModelRowField[];
  defaultModel: string;
  defaultEffort?: string;
  apiKey?: string;
}

interface SourceOption {
  value: string;
  label: string;
  disabled: boolean;
  hint: string;
  rawLabel: string;
}

type RolesPollState =
  | { status: "idle" }
  | { status: "loaded"; nodeId: string; userName: string; payload: NodeRoles };

const IDLE_POLL: RolesPollState = { status: "idle" };

type WriteIntent =
  | { kind: "save"; payload: RoleInput[]; createdIds: string[] }
  | { kind: "init" }
  | { kind: "release" }
  | { kind: "check"; roleId: string; roleName: string }
  | { kind: "delete"; roleId: string; roleName: string; payload: RoleInput[] };

function allowedSlotsForSource(source: string): ModelRole["slot"][] {
  if (source === "codex_exec") return ["executor", "case_writer", "planner", "ui_review"];
  if (source === "claude_cli") return ["judge", "case_writer", "planner", "ui_review"];
  if (source === "agy") return ["executor", "judge", "planner"];
  return ["executor", "judge"];
}

function findSourceMeta(source: string) {
  return ROLE_SOURCES.find((item) => item.value === source);
}

function sourceLabel(source: string): string {
  return findSourceMeta(source)?.label ?? source;
}

function sourceNeedsKey(source: string): boolean {
  return Boolean(findSourceMeta(source)?.needsKey);
}

function toRoleInput(role: ModelRole): RoleInput {
  return {
    id: role.id,
    slot: role.slot,
    name: role.name,
    source: role.source,
    default: { model: role.default.model, effort: role.default.effort },
    models: role.models.map((item) => ({ model: item.model, efforts: [...item.efforts] })),
  };
}

function roleToFormValues(role: ModelRole): RoleFormValues {
  return {
    name: role.name,
    slot: role.slot,
    source: role.source,
    models: role.models.length > 0
      ? role.models.map((item) => ({ model: item.model, efforts: [...item.efforts] }))
      : [{ model: "", efforts: [] }],
    defaultModel: role.default.model,
    defaultEffort: role.default.effort ?? undefined,
    apiKey: "",
  };
}

function configSignature(role: ModelRole): string {
  return JSON.stringify(toRoleInput(role));
}

function generateRoleId(existingIds: Set<string>, source: string): string {
  const base = source.replace(/[^a-z0-9_-]/gi, "") || "role";
  let index = 1;
  while (existingIds.has(`${base}_${index}`)) {
    index += 1;
  }
  return `${base}_${index}`;
}

function buildRoleFromForm(id: string, values: RoleFormValues): RoleInput {
  const cleanedModels: { model: string; efforts: string[] }[] = [];
  const seenModels = new Set<string>();
  for (const row of values.models ?? []) {
    const modelName = (row?.model ?? "").trim();
    if (!modelName || seenModels.has(modelName)) continue;
    seenModels.add(modelName);
    const efforts = Array.from(
      new Set((row?.efforts ?? []).map((item) => item.trim()).filter(Boolean)),
    );
    cleanedModels.push({ model: modelName, efforts });
  }

  const allowed = allowedSlotsForSource(values.source);
  const slot = allowed.includes(values.slot) ? values.slot : allowed[0];
  const defaultModelName = (values.defaultModel ?? "").trim() || cleanedModels[0]?.model || "";
  const matchedModel = cleanedModels.find((item) => item.model === defaultModelName);
  const rawEffort = (values.defaultEffort ?? "").trim();
  const defaultEffort =
    matchedModel && matchedModel.efforts.length > 0
      ? (rawEffort && matchedModel.efforts.includes(rawEffort) ? rawEffort : matchedModel.efforts[0])
      : null;

  const editedApiKey = sourceNeedsKey(values.source) ? (values.apiKey ?? "").trim() : "";

  return {
    id,
    slot,
    name: values.name.trim(),
    source: values.source,
    default: { model: defaultModelName, effort: defaultEffort },
    models: cleanedModels,
    ...(editedApiKey ? { api_key: editedApiKey } : {}),
  };
}

function validateFormDraft(values: RoleFormValues): string | null {
  if (!values.name || !values.name.trim()) return "请填写角色名称";
  if (!values.source) return "请选择模型来源";
  const allowed = allowedSlotsForSource(values.source);
  if (!allowed.includes(values.slot)) {
    return `${sourceLabel(values.source)} 仅支持担任${allowed.map((s) => SLOT_LABEL[s]).join("或")}`;
  }
  const rows = values.models ?? [];
  const names = rows.map((row) => (row?.model ?? "").trim()).filter(Boolean);
  if (names.length === 0) return "请至少添加一个有效模型";
  if (new Set(names).size !== names.length) return "模型列表中存在重复的模型名称";
  const defModel = (values.defaultModel ?? "").trim();
  if (!defModel || !names.includes(defModel)) return "请选择模型列表中的一项作为默认模型";
  return null;
}

function StatusBadge({ status }: { status: CheckStatus }) {
  const meta = CHECK_META[status];
  return (
    <span className={`roles-status-badge roles-tone-${meta.tone}`}>
      <span
        className={`roles-status-dot${status === "checking" ? " roles-checking-dot" : ""}`}
        aria-hidden="true"
      />
      {meta.text}
    </span>
  );
}

export default function RolesPage() {
  const [form] = Form.useForm<RoleFormValues>();

  // 节点与「我是谁」（只记名字、靠自觉；在本浏览器记 1 年；API Key 仍不落本地存储）。
  // 数据是公开的，谁都能看；只有节点主人能改、能检测（花他自己的额度）
  const [selectedNodeId, setSelectedNodeId] = useState<string>("");
  const { name: userName, setName: setUserName, expiresAt: nameExpiresAt, forget: forgetName } = useRememberedUserName();
  const trimmedName = userName.trim();

  // 节点列表轮询：数据未变时复用旧引用，避免无意义重渲染
  const nodesCacheRef = useRef<{ sig: string; data: NodeView[] } | null>(null);
  const loadNodes = useCallback(async (signal: AbortSignal): Promise<NodeView[]> => {
    const next = await fetchNodes(signal);
    const sig = JSON.stringify(next);
    if (nodesCacheRef.current && nodesCacheRef.current.sig === sig) {
      return nodesCacheRef.current.data;
    }
    nodesCacheRef.current = { sig, data: next };
    return next;
  }, []);
  const { data: nodes, error: nodesError } = usePolling(loadNodes, REFRESH_MS);

  const onlineNodes = useMemo(
    () => (nodes ?? []).filter((candidate) => candidate.online),
    [nodes],
  );

  // 首次检测到在线节点时默认选中第一个在线节点（不覆盖用户已选）
  useEffect(() => {
    if (!selectedNodeId && onlineNodes.length > 0) {
      setSelectedNodeId(onlineNodes[0].node_id);
    }
  }, [onlineNodes, selectedNodeId]);

  // 角色列表轮询：未选节点时不发请求（名字可以不填，只读查看）；数据未变不触发重渲染或骨架屏闪烁
  const rolesCacheRef = useRef<{ key: string; sig: string; value: RolesPollState } | null>(null);
  const loadRoles = useCallback(
    async (signal: AbortSignal): Promise<RolesPollState> => {
      if (!selectedNodeId) {
        return IDLE_POLL;
      }
      const payload = await fetchNodeRoles(selectedNodeId, trimmedName, signal);
      const key = `${selectedNodeId}\0${trimmedName}`;
      const sig = JSON.stringify(payload);
      if (
        rolesCacheRef.current &&
        rolesCacheRef.current.key === key &&
        rolesCacheRef.current.sig === sig
      ) {
        return rolesCacheRef.current.value;
      }
      const value: RolesPollState = { status: "loaded", nodeId: selectedNodeId, userName: trimmedName, payload };
      rolesCacheRef.current = { key, sig, value };
      return value;
    },
    [selectedNodeId, trimmedName],
  );
  const keepPollingRoles = useCallback((state: RolesPollState) => state.status === "loaded", []);
  const { data: rolesPoll, error: rolesError, reload: reloadRoles } = usePolling(
    loadRoles,
    REFRESH_MS,
    keepPollingRoles,
  );

  const canQueryRoles = Boolean(selectedNodeId);
  const loadedForNode = rolesPoll?.status === "loaded" && rolesPoll.nodeId === selectedNodeId;
  const selectedNodeRecord = useMemo(
    () => nodes?.find((candidate) => candidate.node_id === selectedNodeId) ?? null,
    [nodes, selectedNodeId],
  );
  const isNodeOffline = Boolean(
    (loadedForNode && !rolesPoll.payload.online) ||
    (selectedNodeId && selectedNodeRecord && !selectedNodeRecord.online),
  );
  const serverRoles: RoleView[] = useMemo(
    () => (loadedForNode && rolesPoll.payload.online ? rolesPoll.payload.roles : []),
    [loadedForNode, rolesPoll],
  );
  const isInitialLoading = canQueryRoles && !loadedForNode && !rolesError && !isNodeOffline;
  // 名字变动时等这个名字的结果再判断是否是节点主人。
  const viewer = loadedForNode && rolesPoll.userName === trimmedName ? rolesPoll.payload : null;
  const mine = viewer?.mine ?? null;
  const canAct = Boolean(trimmedName) && mine === true && !isNodeOffline;
  const readOnlyReason: string | undefined = !selectedNodeId
    ? "先在上面选一个在线节点"
    : canAct
      ? undefined
      : !trimmedName
        ? "你现在是只读：在上面填「我是谁」（你的名字）后，才能检查本机环境、创建和修改角色（只能改自己的节点）"
        : viewer?.mine === false
          ? (viewer.name_problem ?? "这是别人的节点：你能看，但只能修改和使用自己的节点（用的是各人自己的额度）")
          : undefined;
  const readOnly = !canAct;

  // 选中角色、本地未保存草稿、新增草稿
  const [selectedRoleId, setSelectedRoleId] = useState<string | null>(null);
  // 编辑角色的抽屉：点名称或「修改」打开
  const [editorOpen, setEditorOpen] = useState(false);
  // 表格里勾选的那一行，工具栏的「修改」「删除」作用在它上面
  const [checkedId, setCheckedId] = useState<string | null>(null);
  const [showApps, setShowApps] = useState(false);
  // 新建但还没保存的角色可以同时有多个（比如先建执行员、再建判定员，一起保存）
  const [draftNewRoles, setDraftNewRoles] = useState<ModelRole[]>([]);
  // 每个岗位的角色数上限：来自参数配置，读不到时用默认值
  const [roleLimits, setRoleLimits] = useState<Record<string, number>>({});
  useEffect(() => {
    const controller = new AbortController();
    void fetchRoleLimits(controller.signal).then((limits) => { if (!controller.signal.aborted) setRoleLimits(limits); });
    return () => controller.abort();
  }, []);
  const [draftsById, setDraftsById] = useState<Record<string, RoleFormValues>>({});

  // 写操作与审核口令流程（与 NewTaskDialog / ScriptsPage 一致）
  const submitLock = useRef(false);
  const [busyAction, setBusyAction] = useState<WriteIntent["kind"] | null>(null);
  const [pendingWrite, setPendingWrite] = useState<WriteIntent | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<{ id: string; name: string; isDraftNew: boolean } | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [adminOpen, setAdminOpen] = useState(false);
  const [adminName, setAdminName] = useState("");
  const [adminPassword, setAdminPassword] = useState("");
  const [adminBusy, setAdminBusy] = useState(false);

  const [claimBusy, setClaimBusy] = useState(false);

  async function claimThisNode() {
    if (!selectedNodeId || claimBusy) return;
    setClaimBusy(true);
    setActionError(null);
    try {
      await claimNode(selectedNodeId, trimmedName);
      setActionNotice("已认领这个节点：现在它是你的，可以选应用、创建和检测角色了（用的是你自己的额度）。");
      reloadRoles();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setClaimBusy(false);
    }
  }

  async function forceRelease() {
    if (!selectedNodeId || adminBusy) return;
    setAdminBusy(true);
    setActionError(null);
    try {
      await forceReleaseNode(selectedNodeId, adminName.trim(), adminPassword);
      setAdminOpen(false);
      setAdminPassword("");
      setActionNotice("管理员已强制解除绑定：这个节点现在没有主人，创建名字时可以认领它。节点若仍用原来的 NODE_USER_NAME 启动，重启后会再绑回去。");
      reloadRoles();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setAdminBusy(false);
    }
  }

  const busy = busyAction !== null;

  // 切换节点或换了名字时立即清理草稿与临时状态（避免残留任何未保存内容或 Key）
  useEffect(() => {
    setSelectedRoleId(null);
    setCheckedId(null);
    setEditorOpen(false);
    setDraftNewRoles([]);
    setDraftsById({});
    setPendingWrite(null);
    setDeleteTarget(null);
    setActionError(null);
    setActionNotice(null);
    form.resetFields();
  }, [selectedNodeId, trimmedName, form]);

  // 合并服务端角色与本地未保存新建角色，方便左栏与编辑区统一渲染
  const allDisplayRoles: RoleView[] = useMemo(() => {
    const list = serverRoles.map((role) => {
      const draft = draftsById[role.id];
      if (!draft) return role;
      const input = buildRoleFromForm(role.id, draft);
      return {
        ...role,
        name: input.name || role.name,
        slot: input.slot,
        source: input.source,
        default: input.default,
        models: input.models,
      };
    });
    for (const draftRole of draftNewRoles) {
      if (serverRoles.some((role) => role.id === draftRole.id)) continue;
      const draft = draftsById[draftRole.id];
      const base = draft ? buildRoleFromForm(draftRole.id, draft) : draftRole;
      list.push({
        id: base.id,
        slot: base.slot,
        name: base.name || "未命名新角色",
        source: base.source,
        default: base.default,
        models: base.models,
        key_configured: false,
        check: { status: "unchecked", detail: null, checked_at: null },
      });
    }
    return list;
  }, [serverRoles, draftNewRoles, draftsById]);

  // 新建角色保存后，待服务端轮询返回该角色时再平滑移除本地新建草稿，避免瞬间跳回第一项
  useEffect(() => {
    if (draftNewRoles.some((draftRole) => serverRoles.some((role) => role.id === draftRole.id))) {
      setDraftNewRoles((prev) => prev.filter((draftRole) => !serverRoles.some((role) => role.id === draftRole.id)));
    }
  }, [draftNewRoles, serverRoles]);

  // 自动选中第一个角色；若当前选中角色已不存在则回退
  useEffect(() => {
    if (!loadedForNode || isNodeOffline) return;
    if (selectedRoleId && allDisplayRoles.some((item) => item.id === selectedRoleId)) {
      return;
    }
    if (allDisplayRoles.length > 0) {
      setSelectedRoleId(allDisplayRoles[0].id);
    } else {
      setSelectedRoleId(null);
    }
  }, [loadedForNode, isNodeOffline, selectedRoleId, allDisplayRoles]);

  const activeServerRole = useMemo(
    () => serverRoles.find((item) => item.id === selectedRoleId) ?? null,
    [serverRoles, selectedRoleId],
  );
  const activeDraftRole = draftNewRoles.find((draftRole) => draftRole.id === selectedRoleId) ?? null;
  const isEditingNewDraft = Boolean(activeDraftRole && !activeServerRole);
  const activeRoleForForm: ModelRole | null = isEditingNewDraft ? activeDraftRole : activeServerRole;
  const activeConfigSig = activeRoleForForm ? configSignature(activeRoleForForm) : "";

  // 仅在切换角色或已保存配置真正变更（且无本地草稿）时同步到表单，绝不在轮询更新检测状态时打断用户输入
  const lastSyncedRef = useRef<{ roleId: string | null; sig: string }>({ roleId: null, sig: "" });
  useEffect(() => {
    if (!selectedRoleId || !activeRoleForForm) {
      lastSyncedRef.current = { roleId: null, sig: "" };
      form.resetFields();
      return;
    }
    const existingDraft = draftsById[selectedRoleId];
    if (lastSyncedRef.current.roleId === selectedRoleId) {
      if (existingDraft || lastSyncedRef.current.sig === activeConfigSig) {
        return;
      }
    }
    form.resetFields();
    form.setFieldsValue(existingDraft ?? roleToFormValues(activeRoleForForm));
    lastSyncedRef.current = { roleId: selectedRoleId, sig: activeConfigSig };
  }, [selectedRoleId, activeRoleForForm, activeConfigSig, draftsById, form]);

  // 监听表单字段，驱动岗位限制、默认模型/强度联动、API Key 条件显示
  const watchedSource = Form.useWatch("source", form) ?? activeRoleForForm?.source ?? "codex_exec";
  const watchedModels = Form.useWatch("models", form);
  const watchedDefaultModel = Form.useWatch("defaultModel", form) ?? "";

  // 各来源在本机检测到的模型：模型名做成下拉，不用手输。节点上还没检查过这个来源，就自动检查一次（只跑本地命令，不调模型、不花额度）
  const [detectedModels, setDetectedModels] = useState<Record<string, AppModel[]>>({});
  const autoScanned = useRef<Set<string>>(new Set());
  useEffect(() => {
    if (!selectedNodeId) return;
    const controller = new AbortController();
    const pull = async () => {
      try {
        const apps = await fetchNodeApps(selectedNodeId, trimmedName, controller.signal);
        const next: Record<string, AppModel[]> = {};
        for (const app of apps.apps) if (app.scanned && app.models && app.models.length > 0) next[app.source] = app.models;
        setDetectedModels((cur) => (JSON.stringify(cur) === JSON.stringify(next) ? cur : next));
        const key = `${selectedNodeId}\0${watchedSource}`;
        const view = apps.apps.find((a) => a.source === watchedSource);
        if (apps.online && apps.mine && view && !view.scanned && watchedSource !== "deepseek" && !autoScanned.current.has(key)) {
          autoScanned.current.add(key);
          scanNodeApp(selectedNodeId, watchedSource, trimmedName).catch(() => autoScanned.current.delete(key));
        }
      } catch {
        /* 读不到就保留上次的下拉选项，不影响手输 */
      }
    };
    void pull();
    const timer = window.setInterval(() => void pull(), 3000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [selectedNodeId, trimmedName, watchedSource]);
  const sourceModels = detectedModels[watchedSource] ?? [];

  // 操作失败的提示在页面顶部：用户常常已经滚到下面的编辑区，看不到就只看到「未保存」，所以出错时滚到提示处
  useEffect(() => {
    if (!actionError) return;
    document.getElementById("roles-action-alert")?.scrollIntoView?.({ behavior: "smooth", block: "center" });
  }, [actionError]);

  /** 任何一个可用来源支持这个岗位就能选；选了之后来源会自动切过去 */
  const slotFull = (slot: ModelRole["slot"]) =>
    [...serverRoles, ...draftNewRoles].filter((r) => r.slot === slot && r.id !== selectedRoleId).length >= (roleLimits[slot] ?? ROLE_SLOT_LIMIT);
  const slotSupported = (slot: ModelRole["slot"]) =>
    !slotFull(slot) && ROLE_SOURCES.some((item) => item.available && allowedSlotsForSource(item.value).includes(slot));
  const allowedSlots = useMemo(() => allowedSlotsForSource(watchedSource), [watchedSource]);
  const selectedSourceMeta = useMemo(() => findSourceMeta(watchedSource), [watchedSource]);
  const showApiKeyField = Boolean(selectedSourceMeta?.needsKey);

  const availableModelNames = useMemo(() => {
    const names: string[] = [];
    const seen = new Set<string>();
    for (const row of watchedModels ?? []) {
      const trimmed = (row?.model ?? "").trim();
      if (trimmed && !seen.has(trimmed)) {
        seen.add(trimmed);
        names.push(trimmed);
      }
    }
    return names;
  }, [watchedModels]);

  // 默认模型的下拉：角色模型列表里已有的 + 本机检测到的（还没加进列表的，选中后自动加入）
  const defaultModelOptions = useMemo(() => {
    const listed = availableModelNames.map((name) => ({ value: name, label: name }));
    const extra = sourceModels
      .filter((m) => !availableModelNames.includes(m.id))
      .map((m) => ({ value: m.id, label: `${m.id}（本机检测到，选中会加入模型列表）` }));
    return [...listed, ...extra];
  }, [availableModelNames, sourceModels]);

  const defaultModelEfforts = useMemo(() => {
    const target = watchedDefaultModel.trim();
    const matched = (watchedModels ?? []).find((row) => (row?.model ?? "").trim() === target);
    if (!matched) return [];
    return Array.from(new Set((matched.efforts ?? []).map((item) => item.trim()).filter(Boolean)));
  }, [watchedModels, watchedDefaultModel]);

  const dirtyCount = Object.keys(draftsById).length + draftNewRoles.filter((draftRole) => !draftsById[draftRole.id]).length;
  // 有没保存的角色（API Key 也可能在里面，所以只提醒，不暂存到浏览器）：刷新或关页面前先问一声
  useUnsavedWarning(dirtyCount > 0);

  // ---------------------------------------------------------------- 表单联动与草稿维护

  function handleFormValuesChange(_changed: Partial<RoleFormValues>, allValues: RoleFormValues) {
    if (!selectedRoleId) return;
    setActionError(null);
    setActionNotice(null);
    let syncedValues = allValues;
    if (allValues.defaultEffort) {
      const target = (allValues.defaultModel ?? "").trim();
      const matched = (allValues.models ?? []).find((row) => (row?.model ?? "").trim() === target);
      const validEfforts = Array.from(
        new Set((matched?.efforts ?? []).map((item) => item.trim()).filter(Boolean)),
      );
      if (!validEfforts.includes(allValues.defaultEffort)) {
        const nextEffort = validEfforts[0];
        form.setFieldValue("defaultEffort", nextEffort);
        syncedValues = { ...allValues, defaultEffort: nextEffort };
      }
    }
    setDraftsById((prev) => ({ ...prev, [selectedRoleId]: syncedValues }));
  }

  /** 选的岗位当前来源不支持时，自动换成第一个支持它的来源（例如在 Codex 下点「判定员」就切到 Claude） */
  function handleSlotChange(nextSlot: ModelRole["slot"]) {
    const currentSource = form.getFieldValue("source") as string | undefined;
    if (currentSource && allowedSlotsForSource(currentSource).includes(nextSlot)) return;
    const target = ROLE_SOURCES.find((item) => item.available && allowedSlotsForSource(item.value).includes(nextSlot));
    if (!target) return;
    form.setFieldsValue({ source: target.value, slot: nextSlot });
    handleSourceChange(target.value);
  }

  function handleSourceChange(nextSource: string) {
    const allowed = allowedSlotsForSource(nextSource);
    const currentSlot = form.getFieldValue("slot") as ModelRole["slot"] | undefined;
    const patch: Partial<RoleFormValues> = {};
    if (!currentSlot || !allowed.includes(currentSlot)) {
      patch.slot = allowed[0];
    }
    if (!sourceNeedsKey(nextSource)) {
      patch.apiKey = "";
    }
    if (Object.keys(patch).length > 0) {
      form.setFieldsValue(patch);
    }
    if (selectedRoleId) {
      const merged = { ...form.getFieldsValue(true), source: nextSource, ...patch } as RoleFormValues;
      setDraftsById((prev) => ({ ...prev, [selectedRoleId]: merged }));
    }
  }

  function handleDefaultModelChange(nextModel: string) {
    let rows = (form.getFieldValue("models") as ModelRowField[] | undefined) ?? [];
    // 从本机检测到的模型里选了一个还没在模型列表里的：自动加进列表（顺便带上它的推理档位），不用先去手动添加
    if (nextModel && !rows.some((row) => (row?.model ?? "").trim() === nextModel)) {
      const picked = sourceModels.find((m) => m.id === nextModel);
      const added: ModelRowField = { model: nextModel, efforts: picked ? [...picked.efforts] : [] };
      const lastEmpty = rows.length > 0 && !(rows[rows.length - 1]?.model ?? "").trim();
      rows = lastEmpty ? [...rows.slice(0, -1), added] : [...rows, added];
      form.setFieldValue("models", rows);
    }
    const matched = rows.find((row) => (row?.model ?? "").trim() === nextModel);
    const nextEfforts = Array.from(
      new Set((matched?.efforts ?? []).map((item) => item.trim()).filter(Boolean)),
    );
    const currentEffort = form.getFieldValue("defaultEffort") as string | undefined;
    const nextEffort =
      nextEfforts.length === 0
        ? undefined
        : currentEffort && nextEfforts.includes(currentEffort)
          ? currentEffort
          : nextEfforts[0];
    form.setFieldValue("defaultEffort", nextEffort);
    if (selectedRoleId) {
      const merged = {
        ...form.getFieldsValue(true),
        defaultModel: nextModel,
        defaultEffort: nextEffort,
      } as RoleFormValues;
      setDraftsById((prev) => ({ ...prev, [selectedRoleId]: merged }));
    }
  }

  function handleAddRole() {
    addDraftRole();
  }

  /** 环境检查通过后「用这些模型新增角色」：预填来源和模型，落到右边同一个编辑区里，由用户补全后保存 */
  function handleDraftFromApp(draft: AppRoleDraft) {
    addDraftRole(draft);
  }

  function addDraftRole(prefill?: AppRoleDraft) {
    if (isNodeOffline || !canQueryRoles || busy) return;
    setActionError(null);
    setActionNotice(null);
    // 已有的和还没保存的新建角色 id 都要避开，不然两个草稿会撞 id
    const existingIds = new Set([...serverRoles.map((role) => role.id), ...draftNewRoles.map((draftRole) => draftRole.id)]);
    const defaultSource = prefill?.source ?? ROLE_SOURCES.find((item) => item.available)?.value ?? "codex_exec";
    const defaultSlot = prefill?.slot ?? allowedSlotsForSource(defaultSource)[0];
    const newId = generateRoleId(existingIds, defaultSource);
    const fresh: ModelRole = {
      id: newId,
      slot: defaultSlot,
      name: prefill?.name ?? "",
      source: defaultSource,
      default: prefill?.default ?? { model: "", effort: null },
      models: prefill?.models ?? [{ model: "", efforts: [] }],
    };
    setDraftNewRoles((prev) => [...prev, fresh]);
    setSelectedRoleId(newId);
    setEditorOpen(true);
    const initialValues = roleToFormValues(fresh);
    setDraftsById((prev) => ({ ...prev, [newId]: initialValues }));
    form.setFieldsValue(initialValues);
    lastSyncedRef.current = { roleId: newId, sig: configSignature(fresh) };
  }

  function handleResetCurrent() {
    if (!selectedRoleId) return;
    setActionError(null);
    setActionNotice(null);
    if (isEditingNewDraft) {
      setDraftNewRoles((prev) => prev.filter((draftRole) => draftRole.id !== selectedRoleId));
      setDraftsById((prev) => {
        const next = { ...prev };
        delete next[selectedRoleId];
        return next;
      });
      setSelectedRoleId(serverRoles[0]?.id ?? null);
      return;
    }
    setDraftsById((prev) => {
      const next = { ...prev };
      delete next[selectedRoleId];
      return next;
    });
    if (activeServerRole) {
      form.setFieldsValue(roleToFormValues(activeServerRole));
      lastSyncedRef.current = { roleId: selectedRoleId, sig: configSignature(activeServerRole) };
    }
  }

  // ---------------------------------------------------------------- 统一写操作（带审核口令流程）

  async function executeWrite(intent: WriteIntent, enteredToken?: string) {
    if (submitLock.current || (pendingWrite && enteredToken === undefined)) return;
    const token = enteredToken ?? readReviewToken();
    const ready = Boolean(selectedNodeId && canAct && !busy);
    const step = writeTokenAction(ready, token);
    if (step === "blocked") {
      setPendingWrite(null);
      return;
    }
    setActionError(null);
    if (step === "prompt") {
      setPendingWrite(intent);
      return;
    }
    if (enteredToken !== undefined) rememberReviewToken(enteredToken);
    submitLock.current = true;
    setPendingWrite(null);
    setBusyAction(intent.kind);
    setActionNotice(null);
    try {
      if (intent.kind === "save") {
        await saveNodeRoles(selectedNodeId, intent.payload, token, trimmedName);
        setDraftsById({});
        form.setFieldValue("apiKey", "");
        // 刚保存的新角色先留在列表里，等服务端轮询返回后再由上面的 effect 去掉本地草稿
        const savedCreated = intent.payload.filter((item) => intent.createdIds.includes(item.id)).map(toRoleInput);
        setDraftNewRoles(savedCreated);
        if (intent.createdIds.length > 0) setSelectedRoleId(intent.createdIds[0]);
        setActionNotice("角色配置已保存并下发到节点。");
      } else if (intent.kind === "release") {
        await releaseNode(selectedNodeId, token, trimmedName);
        setActionNotice("已解除绑定：这个节点现在没有主人，创建名字时可以认领它。节点若仍用原来的 NODE_USER_NAME 启动，重启后会再绑回去。");
      } else if (intent.kind === "init") {
        await initNodeRoles(selectedNodeId, token, trimmedName);
        setActionNotice("已用平台模板初始化角色并下发到节点，请逐个检测后再使用。");
      } else if (intent.kind === "check") {
        await checkNodeRole(selectedNodeId, intent.roleId, token, trimmedName);
        setActionNotice(`已向节点发起「${intent.roleName}」检测，结果将通过轮询自动更新。`);
      } else {
        await saveNodeRoles(selectedNodeId, intent.payload, token, trimmedName);
        setDraftsById((prev) => {
          const next = { ...prev };
          delete next[intent.roleId];
          return next;
        });
        setActionNotice(`角色「${intent.roleName}」已删除。`);
      }
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      submitLock.current = false;
      setBusyAction(null);
      reloadRoles();
    }
  }

  async function handleSave() {
    if (!selectedRoleId || isNodeOffline || busy) return;
    setActionError(null);
    setActionNotice(null);
    let activeValues: RoleFormValues;
    try {
      activeValues = await form.validateFields();
    } catch {
      return;
    }

    const activeValidationError = validateFormDraft(activeValues);
    if (activeValidationError) {
      setActionError(activeValidationError);
      return;
    }

    const mergedDrafts: Record<string, RoleFormValues> = {
      ...draftsById,
      [selectedRoleId]: activeValues,
    };

    // 校验其他尚未保存的草稿，防止提交不完整配置
    for (const [roleId, draftValues] of Object.entries(mergedDrafts)) {
      if (roleId === selectedRoleId) continue;
      const err = validateFormDraft(draftValues);
      if (err) {
        const label = draftValues.name?.trim() || roleId;
        setActionError(`角色「${label}」存在未完成配置：${err}`);
        return;
      }
    }

    // 整体替换：提交当前所有角色；只有被编辑过 Key 的角色才带 api_key
    const payload: RoleInput[] = serverRoles.map((role) => {
      const draft = mergedDrafts[role.id];
      if (!draft) return toRoleInput(role);
      return buildRoleFromForm(role.id, draft);
    });

    // 所有还没保存的新建角色一起提交
    const createdIds: string[] = [];
    for (const draftRole of draftNewRoles) {
      if (serverRoles.some((role) => role.id === draftRole.id)) continue;
      const newDraftValues = mergedDrafts[draftRole.id];
      if (!newDraftValues) {
        setActionError("请先完善新增角色的配置");
        return;
      }
      const input = buildRoleFromForm(draftRole.id, newDraftValues);
      payload.push(input);
      createdIds.push(input.id);
    }

    for (const slot of ["executor", "judge", "case_writer", "planner", "ui_review"] as const) {
      const limit = roleLimits[slot] ?? ROLE_SLOT_LIMIT;
      if (payload.filter((role) => role.slot === slot).length > limit) {
        setActionError(`${SLOT_LABEL[slot]}最多 ${limit} 个（上限在「参数配置」里设置），请先删掉多余的。`);
        return;
      }
    }

    await executeWrite({ kind: "save", payload, createdIds });
  }

  function checkRole(roleId: string, roleName: string) {
    if (isNodeOffline || busy) return;
    setActionError(null);
    setActionNotice(null);
    void executeWrite({ kind: "check", roleId, roleName });
  }

  function handleCheckCurrent() {
    if (!activeServerRole || isEditingNewDraft) return;
    checkRole(activeServerRole.id, activeServerRole.name);
  }

  function openDeleteConfirm(role: { id: string; name: string }) {
    if (busy) return;
    setActionError(null);
    setDeleteTarget({ id: role.id, name: role.name || "未命名角色", isDraftNew: !serverRoles.some((item) => item.id === role.id) });
  }

  function handleOpenDeleteConfirm() {
    if (!selectedRoleId || !activeRoleForForm) return;
    openDeleteConfirm({ id: selectedRoleId, name: (form.getFieldValue("name") as string | undefined)?.trim() || activeRoleForForm.name });
  }

  function openEditor(roleId: string) {
    setActionError(null);
    setSelectedRoleId(roleId);
    setEditorOpen(true);
  }

  function handleConfirmDelete() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    setDeleteTarget(null);
    if (target.id === selectedRoleId) setEditorOpen(false);
    if (target.id === checkedId) setCheckedId(null);
    if (target.isDraftNew) {
      setDraftNewRoles((prev) => prev.filter((draftRole) => draftRole.id !== target.id));
      setDraftsById((prev) => {
        const next = { ...prev };
        delete next[target.id];
        return next;
      });
      setSelectedRoleId(serverRoles[0]?.id ?? null);
      setActionNotice("已放弃未保存的新建角色。");
      return;
    }
    // 整体替换提交剩余角色（不包含被删角色，且不附带 api_key）
    const remaining: RoleInput[] = serverRoles
      .filter((role) => role.id !== target.id)
      .map((role) => toRoleInput(role));
    void executeWrite({
      kind: "delete",
      roleId: target.id,
      roleName: target.name,
      payload: remaining,
    });
  }

  const activeRoleIsDirty = Boolean(selectedRoleId && draftsById[selectedRoleId]);

  const checkedRole = allDisplayRoles.find((role) => role.id === checkedId) ?? null;
  const columns: TableColumnsType<RoleView> = [
    { title: "编号", width: 70, render: (_: unknown, __, index) => index + 1 },
    { title: "名称", width: 160, render: (_: unknown, role) => <Button type="link" size="small" className="roles-name-link" onClick={() => openEditor(role.id)}>{role.name}</Button> },
    { title: "值", render: (_: unknown, role) => <span className="mono">{role.default.model || "未设默认模型"}</span> },
    { title: "标签", width: 80, render: (_: unknown, role) => role.default.effort ?? "—" },
    { title: "编码", render: (_: unknown, role) => <span className="mono">{role.id}</span> },
    { title: "分组", width: 90, render: (_: unknown, role) => SLOT_LABEL[role.slot] },
    { title: "来源", render: (_: unknown, role) => sourceLabel(role.source) },
    {
      title: "备注信息",
      render: (_: unknown, role) => (
        <div className="roles-check-note">
          {role.check.detail && <span>{role.check.detail}</span>}
          <span className="roles-check-time">{role.check.checked_at ? formatDate(role.check.checked_at) : "尚未检测"}</span>
        </div>
      ),
    },
    {
      title: "状态",
      width: 120,
      render: (_: unknown, role) => {
        const isNew = !serverRoles.some((item) => item.id === role.id);
        return (
          <div className="roles-check-note">
            <StatusBadge status={role.check.status} />
            {role.key_configured && <span className="roles-key-pill">已配置 Key</span>}
            {(isNew || draftsById[role.id]) && <span className="roles-dirty-pill">{isNew ? "新建未保存" : "未保存"}</span>}
          </div>
        );
      },
    },
    {
      title: "操作",
      width: 180,
      render: (_: unknown, role) => {
        const isNew = !serverRoles.some((item) => item.id === role.id);
        return (
          <Tooltip title={readOnlyReason}>
            <span>
              <Button type="link" size="small" aria-label={`修改${role.name}`} onClick={() => openEditor(role.id)}>修改</Button>
              <Button type="link" size="small" aria-label={`检测${role.name}`} disabled={busy || readOnly || isNew} onClick={() => checkRole(role.id, role.name)}>检测</Button>
              <Button type="link" size="small" danger aria-label={`删除${role.name}`} disabled={busy || readOnly} onClick={() => openDeleteConfirm(role)}>删除</Button>
            </span>
          </Tooltip>
        );
      },
    },
  ];

  return (
    <div className="roles-page">
      <header className="roles-hero">
        <p className="roles-hero-subnote">数据大家都能看，只有节点主人能改、能检测（用的是他自己的额度）；API Key 不回显、不落本地存储。</p>
        {/* 节点选择 + 我是谁 */}
        <div className="roles-hero-controls">
          <div className="roles-control-field">
            <label className="roles-control-label" htmlFor="roles-node-select">
              <span>在线节点</span>
              <span className="roles-control-hint">
                {nodes ? `共 ${onlineNodes.length} 个在线` : "正在加载节点…"}
              </span>
            </label>
            <Select<string>
              id="roles-node-select"
              aria-label="选择在线节点"
              value={selectedNodeId || undefined}
              onChange={(value) => setSelectedNodeId(value)}
              disabled={!nodes || onlineNodes.length === 0 || busy}
              placeholder={nodes && onlineNodes.length === 0 ? "当前没有在线节点" : "选择你的在线节点"}
              options={onlineNodes.map((candidate) => ({
                value: candidate.node_id,
                label: `${candidate.node_id} · ${candidate.caps.os} · ${candidate.devices.length} 台设备`,
              }))}
            />
          </div>

          <div className="roles-control-field">
            <label className="roles-control-label" htmlFor="roles-user-name">
              <span>我是谁</span>
              <IdentityHint className="roles-control-hint" userName={userName} expiresAt={nameExpiresAt}
                nameProblem={actionError === NEED_LOGIN_MESSAGE ? actionError : viewer?.name_problem}
                onForget={forgetName} onCreated={setUserName} onLogin={() => { setActionError(null); reloadRoles(); }} />
            </label>
            <Input
              id="roles-user-name"
              aria-label="我是谁"
              autoComplete="off"
              allowClear
              maxLength={40}
              disabled={busy}
              value={userName}
              onChange={(event) => {
                setUserName(event.target.value);
                if (actionError === NEED_LOGIN_MESSAGE) setActionError(null);
              }}
              placeholder="你的名字（不填也能看，只是不能改）"
            />
          </div>

          <div className="roles-control-meta">
            <span>自动轮询 {REFRESH_MS / 1000}s</span>
            {canAct && (
              <Button size="small" danger disabled={busy} loading={busyAction === "release"} onClick={() => void executeWrite({ kind: "release" })}>
                解除节点绑定
              </Button>
            )}
            {selectedNodeId && trimmedName && loadedForNode && rolesPoll.payload.unowned && (
              <Button size="small" type="primary" loading={claimBusy} onClick={() => void claimThisNode()}>
                认领这个节点
              </Button>
            )}
            {selectedNodeId && !canAct && (
              <Button size="small" danger disabled={busy} title="不是节点主人也能解除，要用管理员账号" onClick={() => setAdminOpen(true)}>
                管理员强制解除
              </Button>
            )}
            {dirtyCount > 0 && (
              <span className="roles-dirty-pill">{dirtyCount} 项未保存</span>
            )}
          </div>
        </div>
      </header>

      {/* 错误与状态提示区域 */}
      {(nodesError || rolesError || isNodeOffline || (actionError && !editorOpen) || actionNotice) && (
        <div className="roles-alerts-stack">
          {nodesError && (
            <LoadError title="无法加载节点列表" error={nodesError} interval={REFRESH_MS} />
          )}
          {isNodeOffline && (
            <Alert
              type="warning"
              showIcon
              title="节点离线，无法读取和修改角色"
              description="请确认该执行节点已启动并重新连上平台，或在顶部切换到其他在线节点。"
            />
          )}
          {rolesError && !isNodeOffline && (
            <LoadError title="无法读取节点角色配置" error={rolesError} interval={REFRESH_MS} />
          )}
          {actionError && !editorOpen && (
            <Alert
              id="roles-action-alert"
              type="error"
              showIcon
              closable
              onClose={() => setActionError(null)}
              title="操作未能完成"
              description={actionError}
            />
          )}
          {actionNotice && (
            <Alert
              type="info"
              showIcon
              closable
              onClose={() => setActionNotice(null)}
              title={actionNotice}
            />
          )}
        </div>
      )}

      {readOnlyReason && selectedNodeId && !isNodeOffline && <Alert type="info" showIcon title={readOnlyReason} />}

      {/* 门禁态：未选节点 / 节点离线 / 首次加载中 */}
      {!selectedNodeId ? (
        <section className="roles-gate-card" aria-label="等待选择在线节点">
          <Empty
            description={
              nodes && onlineNodes.length === 0
                ? "当前没有在线节点，请先启动自己的执行节点"
                : "请先在顶部选择一个在线节点"
            }
          />
        </section>
      ) : isNodeOffline ? (
        <section className="roles-gate-card" aria-label="节点离线">
          <h2 className="roles-gate-title">节点离线，无法读取和修改角色</h2>
          <p className="roles-gate-desc">
            节点恢复在线后会自动同步角色配置，你也可以在顶部选择其他在线节点。
          </p>
        </section>
      ) : isInitialLoading ? (
        <section className="roles-panel" aria-label="正在加载角色配置">
          <div className="roles-panel-body">
            <Skeleton active paragraph={{ rows: 7 }} />
          </div>
        </section>
      ) : rolesError && !loadedForNode ? null : (
        <>
          <div className="config-toolbar">
            <Tooltip title={readOnlyReason}><span><Button type="primary" disabled={busy || readOnly} onClick={handleAddRole}>新增角色</Button></span></Tooltip>
            <Button disabled={!checkedRole} onClick={() => checkedRole && openEditor(checkedRole.id)}>修改</Button>
            <Button danger disabled={!checkedRole || busy || readOnly} onClick={() => checkedRole && openDeleteConfirm(checkedRole)}>删除</Button>
            <Button aria-expanded={showApps} onClick={() => setShowApps((v) => !v)}>{showApps ? "收起本机应用" : "本机应用检查"}</Button>
          </div>

          <Table<RoleView>
            rowKey="id"
            columns={columns}
            dataSource={allDisplayRoles}
            pagination={false}
                        rowSelection={{ type: "radio", selectedRowKeys: checkedRole ? [checkedRole.id] : [], onChange: (keys) => setCheckedId(keys.length ? String(keys[0]) : null) }}
            locale={{
              emptyText: (
                <div className="roles-empty-sidebar">
                  该节点还没有配置角色，可以用平台模板一键初始化（不含 Key，之后可修改），或点击「新增角色」自己添加。
                  <Button disabled={busy || readOnly} loading={busyAction === "init"} onClick={() => void executeWrite({ kind: "init" })}>
                    用平台模板初始化
                  </Button>
                </div>
              ),
            }}
          />

          {/* 选应用 → 检查本机环境 → 选模型创建角色；只有节点主人能点（只读时说明原因） */}
          {showApps && (
            <AppsPanel
              nodeId={selectedNodeId}
              userName={trimmedName}
              online={!isNodeOffline}
              existingRoles={serverRoles}
              busy={busy}
              onDraftRole={handleDraftFromApp}
              readOnlyReason={readOnlyReason}
            />
          )}

          <Drawer title="角色配置" open={editorOpen} onClose={() => setEditorOpen(false)} size={760} forceRender>
            <div className="roles-page roles-drawer">
              {actionError && editorOpen && <Alert id="roles-action-alert" type="error" showIcon closable onClose={() => setActionError(null)} title="操作未能完成" description={actionError} />}
            <section className="roles-panel" aria-label="角色配置编辑">
              <div className="roles-panel-head">
                <div className="roles-panel-title-wrap">
                  <h2 className="roles-panel-title">
                    {!activeRoleForForm
                      ? "角色详情与配置"
                      : isEditingNewDraft
                        ? "新增角色"
                        : `编辑角色 · ${activeRoleForForm.name}`}
                  </h2>
                  {activeServerRole && <StatusBadge status={activeServerRole.check.status} />}
                  {activeRoleIsDirty && <span className="roles-dirty-pill">有未保存修改</span>}
                </div>

                {activeRoleForForm && (
                  <div className="roles-editor-actions">
                    {activeRoleIsDirty && (
                      <Button size="small" disabled={busy} onClick={handleResetCurrent}>
                        {isEditingNewDraft ? "放弃新建" : "还原"}
                      </Button>
                    )}
                    <Button
                      size="small"
                      disabled={busy || isEditingNewDraft || isNodeOffline || readOnly}
                      loading={busyAction === "check"}
                      onClick={handleCheckCurrent}
                      title={isEditingNewDraft ? "请先保存角色后再检测" : "让节点真调一次模型检测可用性"}
                    >
                      检测
                    </Button>
                    <Button
                      size="small"
                      danger
                      disabled={busy || isNodeOffline || readOnly}
                      loading={busyAction === "delete"}
                      onClick={handleOpenDeleteConfirm}
                    >
                      删除角色
                    </Button>
                    <Button
                      size="small"
                      type="primary"
                      disabled={busy || isNodeOffline || readOnly}
                      loading={busyAction === "save"}
                      onClick={() => void handleSave()}
                    >
                      保存
                    </Button>
                  </div>
                )}
              </div>

              <div className="roles-panel-body">
                {!activeRoleForForm ? (
                  <Empty description="请在左侧选择一个角色，或点击「新增角色」创建配置" />
                ) : (
                  <>
                    <div className="roles-editor-meta-bar">
                      <div className="roles-editor-meta-items">
                        <span>
                          角色标识：<code className="roles-mono">{activeRoleForForm.id}</code>
                        </span>
                        {activeServerRole?.key_configured && (
                          <span className="roles-key-pill">
                            已配置 Key
                          </span>
                        )}
                      </div>
                      <span className="roles-mono">
                        {activeServerRole?.check.checked_at
                          ? `上次检测：${formatDate(activeServerRole.check.checked_at)}`
                          : isEditingNewDraft
                            ? "保存后可发起检测"
                            : "尚未检测"}
                      </span>
                    </div>

                    <Form<RoleFormValues>
                      form={form}
                      layout="vertical"
                      disabled={busy || isNodeOffline || readOnly}
                      onValuesChange={handleFormValuesChange}
                    >
                      <div className="roles-form-grid">
                        <Form.Item
                          name="name"
                          label="角色名称"
                          rules={[{ required: true, whitespace: true, message: "请输入角色名称" }]}
                        >
                          <Input placeholder="例如：Codex 执行员 / Claude 判定员" maxLength={60} />
                        </Form.Item>

                        <Form.Item
                          name="slot"
                          label="岗位"
                          rules={[{ required: true, message: "请选择岗位" }]}
                          extra={
                            allowedSlots.length === 1
                              ? `当前来源仅支持担任${SLOT_LABEL[allowedSlots[0]]}`
                              : "选择该角色在测试流程中的岗位（每个岗位的数量上限在「参数配置」里设置，满了会置灰）"
                          }
                        >
                          <Segmented<ModelRole["slot"]>
                            block
                            onChange={handleSlotChange}
                            options={[
                              {
                                value: "executor",
                                label: "执行员",
                                disabled: !slotSupported("executor"),
                              },
                              {
                                value: "judge",
                                label: "判定员",
                                disabled: !slotSupported("judge"),
                              },
                              {
                                value: "case_writer",
                                label: "测试用例",
                                disabled: !slotSupported("case_writer"),
                              },
                              {
                                value: "planner",
                                label: "管理员",
                                disabled: !slotSupported("planner"),
                              },
                              {
                                value: "ui_review",
                                label: "UI 走查",
                                disabled: !slotSupported("ui_review"),
                              },
                            ]}
                          />
                        </Form.Item>

                        <Form.Item
                          name="source"
                          label="模型来源"
                          className="roles-form-span-2"
                          rules={[{ required: true, message: "请选择模型来源" }]}
                          extra={selectedSourceMeta?.hint}
                        >
                          <Select<string, SourceOption>
                            onChange={handleSourceChange}
                            optionLabelProp="label"
                            options={ROLE_SOURCES.map((item) => ({
                              value: item.value,
                              label: item.available ? item.label : `${item.label}（${item.hint}）`,
                              disabled: !item.available,
                              hint: item.hint,
                              rawLabel: item.label,
                            }))}
                            optionRender={(option) => (
                              <div className="roles-source-option">
                                <div className="roles-source-option-top">
                                  <span>{option.data.rawLabel}</span>
                                  {option.data.disabled && (
                                    <span className="roles-status-badge roles-tone-que">暂不可用</span>
                                  )}
                                </div>
                                <span className="roles-source-option-hint">
                                  {option.data.hint}
                                </span>
                              </div>
                            )}
                          />
                        </Form.Item>
                      </div>

                      {/* 模型列表 */}
                      <Form.Item label="模型列表" required>
                        <Form.List name="models">
                          {(fields, { add, remove }) => (
                            <div className="roles-models-box">
                              <div className="roles-models-header" aria-hidden="true">
                                <span>模型名称</span>
                                <span>推理强度档位（可留空，回车添加多个标签）</span>
                                <span style={{ textAlign: "right" }}>操作</span>
                              </div>

                              {fields.map((field) => (
                                <div key={field.key} className="roles-model-row">
                                  <Form.Item
                                    name={[field.name, "model"]}
                                    rules={[{ required: true, whitespace: true, message: "请输入模型名" }]}
                                  >
                                    <AutoComplete
                                      aria-label="模型名称"
                                      allowClear
                                      placeholder={sourceModels.length > 0 ? "从下拉里选一个模型（也可以手输）" : "正在检测本机模型…也可以直接手输，例如 gpt-5.4 或 claude-opus-4-6"}
                                      options={sourceModels.map((m) => ({ value: m.id, label: m.display && m.display !== m.id ? `${m.id}（${m.display}）` : m.id }))}
                                      filterOption={(input, option) => String(option?.value ?? "").toLowerCase().includes(input.toLowerCase())}
                                      onSelect={(value: string) => {
                                        // 选中带推理档位的模型时，档位为空就自动带上
                                        const picked = sourceModels.find((m) => m.id === value);
                                        const rows = form.getFieldValue("models") ?? [];
                                        const row = rows[field.name];
                                        if (picked && row && (!row.efforts || row.efforts.length === 0) && picked.efforts.length > 0) {
                                          const copy = rows.slice();
                                          copy[field.name] = { ...row, model: value, efforts: [...picked.efforts] };
                                          form.setFieldValue("models", copy);
                                        }
                                      }}
                                    />
                                  </Form.Item>

                                  <Form.Item name={[field.name, "efforts"]}>
                                    <Select<string[]>
                                      mode="tags"
                                      aria-label="推理强度档位"
                                      tokenSeparators={[",", "，", " "]}
                                      open={false}
                                      suffixIcon={null}
                                      placeholder="留空表示无单独档位；可输入如 low / medium / high"
                                    />
                                  </Form.Item>

                                  <div className="roles-model-remove">
                                    <Button
                                      size="small"
                                      danger
                                      disabled={fields.length <= 1 || busy || isNodeOffline}
                                      onClick={() => {
                                        const rows = (form.getFieldValue("models") as ModelRowField[] | undefined) ?? [];
                                        const removedName = (rows[field.name]?.model ?? "").trim();
                                        remove(field.name);
                                        const afterRows = rows.filter((_, idx) => idx !== field.name);
                                        if (removedName && removedName === watchedDefaultModel.trim()) {
                                          const fallback = afterRows.find((r) => r?.model?.trim());
                                          const fallbackName = fallback?.model.trim() ?? "";
                                          const fallbackEffort = fallback?.efforts?.[0];
                                          form.setFieldsValue({
                                            defaultModel: fallbackName,
                                            defaultEffort: fallbackEffort,
                                          });
                                        }
                                        if (selectedRoleId) {
                                          const snapshot = form.getFieldsValue(true) as RoleFormValues;
                                          setDraftsById((prev) => ({ ...prev, [selectedRoleId]: snapshot }));
                                        }
                                      }}
                                    >
                                      移除
                                    </Button>
                                  </div>
                                </div>
                              ))}

                              <div className="roles-models-foot">
                                <Button
                                  size="small"
                                  disabled={busy || isNodeOffline || readOnly}
                                  onClick={() => add({ model: "", efforts: [] })}
                                >
                                  + 添加模型
                                </Button>
                                {sourceModels.some((m) => !availableModelNames.includes(m.id)) && (
                                  <Button
                                    size="small"
                                    disabled={busy || isNodeOffline || readOnly}
                                    onClick={() => {
                                      // 把本机检测到的、还没在列表里的模型全部加进来（带上各自的推理档位）；空白的那一行先去掉
                                      const rows = ((form.getFieldValue("models") as ModelRowField[] | undefined) ?? []).filter((row) => (row?.model ?? "").trim());
                                      const have = new Set(rows.map((row) => row.model.trim()));
                                      const more = sourceModels.filter((m) => !have.has(m.id)).map((m) => ({ model: m.id, efforts: [...m.efforts] }));
                                      form.setFieldValue("models", [...rows, ...more]);
                                      handleFormValuesChange({}, form.getFieldsValue(true) as RoleFormValues);
                                    }}
                                  >
                                    加入本机检测到的全部模型（{sourceModels.filter((m) => !availableModelNames.includes(m.id)).length} 个）
                                  </Button>
                                )}
                                <span className="roles-models-tip">
                                  推理强度已写进模型名的来源（如 agy）可直接留空档位。
                                </span>
                              </div>
                            </div>
                          )}
                        </Form.List>
                      </Form.Item>

                      {/* 默认模型与默认推理强度 */}
                      <div className="roles-form-grid">
                        <Form.Item
                          name="defaultModel"
                          label="默认模型"
                          rules={[{ required: true, message: "请选择默认模型" }]}
                        >
                          <Select<string>
                            showSearch
                            placeholder={
                              defaultModelOptions.length > 0
                                ? "从下拉里选默认模型（含本机检测到的全部模型）"
                                : "请先在上方填写模型名称，或先检查本机环境"
                            }
                            onChange={handleDefaultModelChange}
                            options={defaultModelOptions}
                          />
                        </Form.Item>

                        <Form.Item
                          name="defaultEffort"
                          label="默认推理强度"
                          extra={
                            defaultModelEfforts.length === 0
                              ? "当前默认模型未配置单独推理强度档位"
                              : undefined
                          }
                        >
                          <Select<string>
                            allowClear
                            disabled={defaultModelEfforts.length === 0 || busy || isNodeOffline}
                            placeholder={
                              defaultModelEfforts.length > 0 ? "选择默认推理强度" : "无单独强度档位"
                            }
                            options={defaultModelEfforts.map((effort) => ({
                              value: effort,
                              label: effort,
                            }))}
                          />
                        </Form.Item>
                      </div>

                      {/* API Key：仅来源 needsKey 时显示，绝不回显 */}
                      {showApiKeyField && (
                        <div className="roles-key-section">
                          <Form.Item
                            name="apiKey"
                            label="API Key"
                            extra="Key 仅随本次保存发往你的节点写入本机，平台不落库、不回显。"
                          >
                            <Input.Password
                              autoComplete="new-password"
                              visibilityToggle={false}
                              placeholder={
                                activeServerRole?.key_configured
                                  ? "已配置，留空表示不更换"
                                  : "请输入 Key"
                              }
                            />
                          </Form.Item>
                        </div>
                      )}
                    </Form>
                  </>
                )}
              </div>
            </section>
            </div>
          </Drawer>
        </>
      )}

      {/* 管理员强制解除节点绑定 */}
      <Modal
        open={adminOpen}
        title="管理员强制解除节点绑定"
        okText="解除"
        cancelText="取消"
        okButtonProps={{ danger: true, loading: adminBusy, disabled: !adminName.trim() || !adminPassword }}
        onOk={() => void forceRelease()}
        onCancel={() => setAdminOpen(false)}
        destroyOnHidden
      >
        <div style={{ display: "grid", gap: 12 }}>
          <Input aria-label="管理员账号" placeholder="管理员账号" value={adminName} onChange={(e) => setAdminName(e.target.value)} autoComplete="off" />
          <Input.Password aria-label="管理员密码" placeholder="管理员密码" value={adminPassword} onChange={(e) => setAdminPassword(e.target.value)} onPressEnter={() => void forceRelease()} autoComplete="new-password" />
        </div>
      </Modal>

      {/* 删除角色二次确认弹窗 */}
      {deleteTarget && (
        <Modal
          open
          title={`删除角色：${deleteTarget.name}`}
          okText="确认删除"
          cancelText="取消"
          okButtonProps={{ danger: true, loading: busyAction === "delete" }}
          cancelButtonProps={{ disabled: busy }}
          onOk={handleConfirmDelete}
          onCancel={() => setDeleteTarget(null)}
        >
          <p>
            {deleteTarget.isDraftNew
              ? "确定放弃这个尚未保存的新建角色吗？"
              : `确定从当前节点配置中删除「${deleteTarget.name}」吗？删除后会立即提交整体角色配置到节点。`}
          </p>
        </Modal>
      )}

      {/* 审核口令弹窗（保存 / 检测 / 删除复用 ReviewTokenDialog） */}
      {pendingWrite && (
        <ReviewTokenDialog
          disabled={busy}
          onConfirm={(token) => void executeWrite(pendingWrite, token)}
          onCancel={() => setPendingWrite(null)}
        />
      )}
    </div>
  );
}
