import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { rememberUserName } from "../src/identity";
import ProjectDocsDialog, { stem } from "../src/ProjectDocsDialog";

const fetchMock = vi.fn<typeof fetch>();
const list = {
  summary_role_set: false,
  modules: [
    { module_id: "m1", module: "语聊房音乐", doc: { id: "d1", title: "音乐需求", chars: 1200, items: 9, versions: 2, created_at: "2026-12-04T10:00:00Z", uploaded_by: "敖", summary: "做音乐播放", keywords: ["歌单"], summary_status: "failed", summary_error: "OpenAI 本月上限快用完了", } },
    { module_id: "m2", module: "房间激励", doc: null },
  ],
};

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  rememberUserName("admin");
});
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); window.localStorage.clear(); });

test("文件名去扩展名", () => {
  expect(stem("需求/国庆活动.md")).toBe("国庆活动");
  expect(stem("v1.2版")).toBe("v1.2版");
});

test("列出各模块当前文档、摘要状态；没选摘要角色有提示", async () => {
  fetchMock.mockImplementation(async () => Response.json(list));
  render(<ProjectDocsDialog project="hafa" onClose={() => {}} />);
  expect(await screen.findByText("音乐需求")).toBeInTheDocument();
  expect(screen.getByText("摘要失败")).toBeInTheDocument();
  expect(screen.getByText("还没传")).toBeInTheDocument();
  expect(screen.getByText(/还没在「参数配置 → OpenAI」里选写摘要用的角色/)).toBeInTheDocument();
});

test("拖进两份：同名的归已有模块，不同名的新建；一起上传带同一个批次号", async () => {
  fetchMock.mockImplementation(async (_url, init) =>
    init?.method === "POST" ? Response.json({ doc_id: "x", module: "m", items: 3, duplicate: false }, { status: 201 }) : Response.json(list),
  );
  const user = userEvent.setup();
  render(<ProjectDocsDialog project="hafa" onClose={() => {}} />);
  await screen.findByText("音乐需求");
  const input = document.querySelector("input[type=file]") as HTMLInputElement;
  await user.upload(input, [new File(["# a\nb"], "房间激励.md", { type: "text/markdown" }), new File(["# c\nd"], "国庆活动.md", { type: "text/markdown" })]);
  expect(await screen.findByText("国庆活动.md")).toBeInTheDocument();
  expect(screen.getByText("新建模块「国庆活动」")).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: /上传 2 份/ }));
  await waitFor(() => expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(2));
  const bodies = fetchMock.mock.calls.filter(([, init]) => init?.method === "POST").map(([, init]) => JSON.parse(String(init?.body)));
  expect(bodies.find((b) => b.module_id === "m2")).toBeTruthy();
  expect(bodies.find((b) => b.new_module === "国庆活动")).toBeTruthy();
  expect(bodies[0].batch_id).toBe(bodies[1].batch_id);
  expect(await screen.findAllByText(/已入库到/)).toHaveLength(2);
});

test("局域网 HTTP 访问没有 crypto.randomUUID 时也能生成批次号", async () => {
  const { newBatchId } = await import("../src/ProjectDocsDialog");
  const original = crypto.randomUUID;
  Object.defineProperty(crypto, "randomUUID", { value: undefined, configurable: true });
  try {
    const id = newBatchId();
    expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(newBatchId()).not.toBe(id);
  } finally {
    Object.defineProperty(crypto, "randomUUID", { value: original, configurable: true });
  }
});
