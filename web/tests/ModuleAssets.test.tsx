import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ModuleCase, ModuleShot } from "../src/api";
import ModuleCases from "../src/ModuleCases";
import ModuleResults, { retryableModuleCaseCodes } from "../src/ModuleResults";
import ModuleShots from "../src/ModuleShots";
import { rememberReviewToken } from "../src/reviewLogic";

const fetchMock = vi.fn<typeof fetch>();
const MOD = "bbbbbbbb-0000-0000-0000-000000000001";

const shot = (id: string, name: string): ModuleShot => ({ id, name, content_type: "image/png", size: 2048, created_at: "2026-11-24T00:00:00Z", created_by: "小明" });
const kase = (code: string, over: Partial<ModuleCase> = {}): ModuleCase => {
  const c: ModuleCase = {
    code, title: `标题-${code}`, targets: ["android_app"], level: "高", preconditions: ["已登录"], origin: "imported", review_status: "approved", review_note: "",
    steps: ["点入口", "点充值"], expected: ["到账", "出现流水"], latest_run: null, ...over,
  };
  return { ...c, latest_runs: over.latest_runs ?? (c.latest_run ? [{ ...c.latest_run, target: c.targets[0] }] : []) };
};
const posts = () => fetchMock.mock.calls.filter(([, init]) => init?.method === "POST");

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  rememberReviewToken("tok-1234");
});
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); rememberReviewToken(""); });

test("UI 图：显示张数和每张图，上传带名字和口令，能删除", async () => {
  let list = [shot("s1", "首页"), shot("s2", "充值页")];
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input);
    if (init?.method === "POST" && path.endsWith("/screenshots")) {
      list = [...list, shot("s3", "新图")];
      return Response.json({ added: 1, duplicates: 0 });
    }
    if (init?.method === "POST" && path.endsWith("/delete")) {
      list = list.filter((s) => !path.includes(s.id));
      return new Response(null, { status: 204 });
    }
    return Response.json(list);
  });
  const user = userEvent.setup();
  render(<ModuleShots moduleId={MOD} userName="小明" />);
  expect(await screen.findByText(/2 \/ 100 张/)).toBeInTheDocument();
  expect(screen.getByAltText("首页")).toHaveAttribute("src", `/api/modules/${MOD}/screenshots/s1`);
  // 上传一张 PNG；不是图片的会被挡在前端
  const file = new File([new Uint8Array([137, 80, 78, 71])], "新图.png", { type: "image/png" });
  await user.upload(screen.getByLabelText("选择 UI 图"), file);
  await waitFor(() => expect(posts()).toHaveLength(1));
  expect(JSON.parse(String(posts()[0][1]?.body)).screenshots[0]).toMatchObject({ name: "新图.png" });
  expect(new Headers(posts()[0][1]?.headers).get("x-review-token")).toBe("tok-1234");
  expect(await screen.findByText(/新增 1 张/)).toBeInTheDocument();
  await userEvent.setup({ applyAccept: false }).upload(screen.getByLabelText("选择 UI 图"), new File(["x"], "a.gif", { type: "image/gif" }));
  expect(await screen.findByText(/不是 PNG \/ JPEG/)).toBeInTheDocument();
  expect(posts()).toHaveLength(1);
  // 删除：点卡片上的删除，再在确认框里确认
  await user.click(screen.getAllByRole("button", { name: /删\s*除/ })[0]);
  const confirm = await waitFor(() => {
    const popover = document.querySelector(".ant-popover:not(.ant-popover-hidden)") as HTMLElement | null;
    if (!popover) throw new Error("确认框还没出现");
    return within(popover).getByRole("button", { name: /删\s*除/ });
  });
  await user.click(confirm);
  await waitFor(() => expect(posts().some(([url]) => String(url).endsWith("/s1/delete"))).toBe(true));
});

test("UI 图：没填名字不发请求并提示", async () => {
  fetchMock.mockImplementation(async () => Response.json([]));
  const user = userEvent.setup();
  render(<ModuleShots moduleId={MOD} userName="" />);
  expect(await screen.findByText(/还没有 UI 图/)).toBeInTheDocument();
  await user.upload(screen.getByLabelText("选择 UI 图"), new File([new Uint8Array([137, 80, 78, 71])], "a.png", { type: "image/png" }));
  expect(await screen.findByText("请先在右上角登录")).toBeInTheDocument();
  expect(posts()).toHaveLength(0);
});

test("测试用例：每条都逐条呈现（步骤、预期按行编号），端有标签；有导出链接", async () => {
  const cases = [kase("T-1"), kase("T-2", { targets: ["android_web"], web_entry: "url", web_url: "/act/1", steps: ["打开链接"], expected: ["看到活动"] }), kase("T-3", { targets: ["ios_app", "ios_web"], web_entry: "in_app" })];
  render(<ModuleCases moduleId={MOD} cases={cases} userName="小明" onChanged={() => {}} />);
  expect(screen.getByText("测试用例（共 3 条）")).toBeInTheDocument();
  for (const code of ["T-1", "T-2", "T-3"]) expect(screen.getByText(code)).toBeInTheDocument();
  for (const text of ["安卓 App", "安卓网页", "iOS App", "iOS 网页", "/act/1", "App 内网页"]) expect(screen.getByText(text)).toBeInTheDocument();
  expect(screen.getAllByText("点充值").length).toBe(2);
  expect(screen.getByRole("link", { name: "导出 CSV" })).toHaveAttribute("href", `/api/modules/${MOD}/cases.csv`);
});

test("测试用例：导入 CSV 发给服务端，成功显示条数并刷新；服务端说哪一行有问题就原样显示", async () => {
  const onChanged = vi.fn();
  let reject = true;
  fetchMock.mockImplementation(async () =>
    reject
      ? new Response("CSV 里有问题，整个文件都没有导入：第 3 行：步骤不能为空", { status: 400 })
      : Response.json({ inserted: 2, updated: 1, unchanged: 0 }),
  );
  const user = userEvent.setup();
  render(<ModuleCases moduleId={MOD} cases={[]} userName="小明" onChanged={onChanged} />);
  await user.click(screen.getByRole("button", { name: /导入 CSV/ }));
  const dialog = within(await screen.findByRole("dialog"));
  await user.click(dialog.getByLabelText("CSV 内容"));
  await user.paste("编号,标题,步骤,预期\nA,b,点,成");
  await user.click(dialog.getByRole("button", { name: /导\s*入/ }));
  expect(await dialog.findByText(/第 3 行：步骤不能为空/)).toBeInTheDocument();
  expect(onChanged).not.toHaveBeenCalled();
  reject = false;
  await user.click(dialog.getByRole("button", { name: /导\s*入/ }));
  expect(await dialog.findByText("导入完成：新增 2 条，更新 1 条，没变 0 条")).toBeInTheDocument();
  expect(onChanged).toHaveBeenCalled();
  expect(JSON.parse(String(posts().at(-1)?.[1]?.body)).csv).toContain("编号,标题,步骤,预期");
});

test("测试结果：每条一行，没跑过写「未执行」，汇总各类条数，未执行不算通过", () => {
  const run = (final_result: "passed" | "failed" | "uncertain" | "blocked" | null) => ({ run_id: "r1", task_id: "t1", status: "finished", final_result, blocked_reason: null, skip_reason: null, queued_at: "2026-11-24T00:00:00Z" });
  render(<ModuleResults cases={[kase("T-1", { latest_run: run("passed") }), kase("T-2", { latest_run: run("failed") }), kase("T-3"), kase("T-4", { latest_run: run(null) })]} />);
  expect(screen.getByText("通过 1")).toBeInTheDocument();
  expect(screen.getByText("失败 1")).toBeInTheDocument();
  expect(screen.getByText("未执行 1")).toBeInTheDocument();
  expect(screen.getByText("进行中 1")).toBeInTheDocument();
  expect(screen.getAllByRole("link", { name: "查看" }).length).toBe(3);
});

test("测试结果：条件不足跳过的单独一类「已跳过」，写出原因，不算受阻也不算通过", () => {
  const skippedRun = { run_id: "r9", task_id: "t1", status: "blocked", final_result: "blocked" as const, blocked_reason: "skipped", skip_reason: "这条用例是 H5 页面，平台还没有 H5 执行器，已跳过", queued_at: "2026-11-24T00:00:00Z" };
  const blockedRun = { ...skippedRun, run_id: "r8", blocked_reason: "link", skip_reason: null };
  render(<ModuleResults cases={[kase("H5-1", { targets: ["android_web"], latest_run: skippedRun }), kase("B-1", { latest_run: blockedRun })]} />);
  expect(screen.getByText("已跳过 1")).toBeInTheDocument();
  expect(screen.getByText("受阻 1")).toBeInTheDocument();
  expect(screen.getByText("通过 0")).toBeInTheDocument();
  expect(screen.getByText(/平台还没有 H5 执行器，已跳过/)).toBeInTheDocument();
});

test("测试用例：支持在线新增、编辑和删除（有历史执行返回归档提示）", async () => {
  const onChanged = vi.fn();
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input);
    if (init?.method === "POST" && path === `/api/modules/${MOD}/cases`) {
      return Response.json({ code: "PROF-01" }, { status: 201 });
    }
    if (init?.method === "POST" && path === `/api/modules/${MOD}/cases/T-1/update`) {
      return Response.json({ updated: true, version: 2 });
    }
    if (init?.method === "POST" && path === `/api/modules/${MOD}/cases/T-1/delete`) {
      return Response.json({ deleted: false, archived: true });
    }
    return new Response("not found", { status: 404 });
  });
  const user = userEvent.setup();
  render(<ModuleCases moduleId={MOD} cases={[kase("T-1")]} userName="小明" onChanged={onChanged} />);

  // 1. 新增单条用例
  await user.click(screen.getByRole("button", { name: /新增用例/ }));
  const createDialog = within(await screen.findByRole("dialog"));
  await user.type(createDialog.getByLabelText("用例编号"), "PROF-01");
  await user.type(createDialog.getByLabelText("用例标题"), "修改昵称");
  await user.type(createDialog.getByLabelText("操作步骤"), "进入编辑页\n输入昵称");
  await user.type(createDialog.getByLabelText("预期结果"), "提示保存成功");
  await user.click(createDialog.getByRole("button", { name: /保存用例/ }));
  expect(await screen.findByText(/已新增用例 PROF-01/)).toBeInTheDocument();
  const createdBody = JSON.parse(String(posts()[0][1]?.body));
  expect(createdBody).toMatchObject({ code: "PROF-01", title: "修改昵称", targets: ["android_app"], web_entry: null, start_state: null, steps: ["进入编辑页", "输入昵称"], expected: ["提示保存成功"] });

  // 2. 编辑已有用例（编号只读）
  await user.click(screen.getByRole("button", { name: /编\s*辑/ }));
  const editDialog = within(await screen.findByRole("dialog"));
  expect(editDialog.getByLabelText("用例编号")).toBeDisabled();
  await user.clear(editDialog.getByLabelText("用例标题"));
  await user.type(editDialog.getByLabelText("用例标题"), "修改后的标题");
  // 标成登录类用例：从未登录开始
  await user.click(editDialog.getByRole("checkbox", { name: /登录类用例/ }));
  expect(editDialog.getByRole("combobox", { name: "公共流程" })).toBeInTheDocument();
  expect(editDialog.getByText(/从未登录的登录页开始，前置准备不登录/)).toBeInTheDocument();
  await user.click(editDialog.getByRole("button", { name: /保存修改/ }));
  expect(await screen.findByText(/已更新用例 T-1（版本 v2）/)).toBeInTheDocument();
  expect(JSON.parse(String(posts()[1][1]?.body))).toMatchObject({ title: "修改后的标题", start_state: "logged_out", shared_flow: null });

  // 3. 删除已有用例 → 后端返回 archived=true 时展示归档提示
  await user.click(screen.getByRole("button", { name: /删\s*除/ }));
  const confirm = await waitFor(() => {
    const popover = document.querySelector(".ant-popover:not(.ant-popover-hidden)") as HTMLElement | null;
    if (!popover) throw new Error("确认框还没出现");
    return within(popover).getByRole("button", { name: /删\s*除/ });
  });
  await user.click(confirm);
  expect(await screen.findByText(/已有历史执行或脚本记录，已归档隐藏/)).toBeInTheDocument();
  expect(onChanged).toHaveBeenCalledTimes(3);
}, 20000);

test("测试结果：一键重跑只挑已批准且终态未通过的非跳过用例", async () => {
  const mkRun = (status: string, final_result: "passed" | "failed" | "uncertain" | "blocked" | null, blocked_reason: string | null = null) => ({
    run_id: `r-${status}-${final_result ?? "x"}`, task_id: "t1", status, final_result, blocked_reason, skip_reason: null, queued_at: "2026-11-24T00:00:00Z",
  });
  const cases = [
    kase("PASS-1", { latest_run: mkRun("finished", "passed") }),
    kase("FAIL-1", { latest_run: mkRun("finished", "failed") }),
    kase("UNC-1", { latest_run: mkRun("finished", "uncertain") }),
    kase("BLK-1", { latest_run: mkRun("blocked", "blocked", "stuck") }),
    kase("SKIP-1", { latest_run: mkRun("blocked", "blocked", "skipped") }),
    kase("RUN-1", { latest_run: mkRun("running", null) }),
    kase("DRAFT-1", { review_status: "needs_human", latest_run: mkRun("finished", "failed") }),
    kase("NONE-1", { latest_run: null }),
  ];
  expect(retryableModuleCaseCodes(cases)).toEqual(["FAIL-1", "UNC-1", "BLK-1"]);
  const onRerun = vi.fn();
  const user = userEvent.setup();
  render(<ModuleResults cases={cases} onRerun={onRerun} />);
  await user.click(screen.getByRole("button", { name: /重跑未通过用例（3）/ }));
  expect(onRerun).toHaveBeenCalledWith(["FAIL-1", "UNC-1", "BLK-1"], ["android_app"]);
});

test("测试结果：一条用例勾多个端，每个端一行分开算，重跑只带没通过的端", async () => {
  const run = (target: "android_app" | "android_web", final_result: "passed" | "failed") => ({ target, run_id: `r-${target}`, task_id: "t1", status: "finished", final_result, blocked_reason: null, skip_reason: null, queued_at: "2026-11-24T00:00:00Z" });
  const cases = [kase("M-1", { targets: ["android_app", "ios_app", "android_web"], latest_runs: [run("android_app", "passed"), run("android_web", "failed")] })];
  const onRerun = vi.fn();
  render(<ModuleResults cases={cases} onRerun={onRerun} />);
  for (const text of ["通过 1", "失败 1", "未执行 1"]) expect(screen.getByText(text)).toBeInTheDocument();
  expect(screen.getAllByText("M-1")).toHaveLength(3);
  await userEvent.setup().click(screen.getByRole("button", { name: /重跑未通过用例（1）/ }));
  expect(onRerun).toHaveBeenCalledWith(["M-1"], ["android_web"]);
});
