import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import AccountsPage from "../src/AccountsPage";
import type { PoolAccount } from "../src/api";

const fetchMock = vi.fn<typeof fetch>();

const account = (over: Partial<PoolAccount> = {}): PoolAccount => ({
  id: "11111111-1111-1111-1111-111111111111", project: "hafa", username: "guild-1@x.invalid", password_set: true, status: "idle", identities: [], source: null, ...over,
});

type Item = { code: string; name: string; group?: string; status?: string };

/** 身份选项只来自参数配置「用户类型」这个类型下的配置项 */
const identityConfig = (canWrite: boolean, items: Item[], code = "account_identity") => ({
  type: { id: 9, name: "用户类型", code, remark: "", status: "normal", item_count: items.length, updated_at: "2026-11-24T00:00:00Z", updated_by: null },
  items: {
    total: items.length, page: 1, page_size: 100, can_write: canWrite,
    rows: items.map((i, n) => ({ id: n + 1, name: i.name, code: i.code, value: i.code, label: "", group_name: i.group ?? "", sort: n, remark: "", status: i.status ?? "normal", updated_at: "2026-11-24T00:00:00Z", updated_by: null })),
  },
  can_write: canWrite,
});

function route(canWrite: boolean, items: Item[], accounts: PoolAccount[]) {
  fetchMock.mockImplementation(async (input) => {
    const url = String(input);
    if (url.includes("/api/account-pool")) return url.endsWith("/api/account-pool") && !url.includes("?x") ? Response.json(accounts) : new Response(null, { status: 204 });
    if (url.includes("/api/configs/account_source")) return Response.json(identityConfig(canWrite, [{ code: "natural", name: "自然用户" }, { code: "ad", name: "投流用户" }], "account_source"));
    if (url.includes("/api/configs/account_identity")) return Response.json(identityConfig(canWrite, items));
    return new Response("{}", { status: 200 });
  });
}

/** 取最近一次对某个写接口的请求体 */
const lastBody = (part: string) => {
  const call = [...fetchMock.mock.calls].reverse().find(([url, init]) => String(url).includes(part) && init?.method === "POST");
  return call ? JSON.parse(String(call[1]?.body)) : undefined;
};

beforeEach(() => vi.stubGlobal("fetch", fetchMock));
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); });

test("总览按身份汇总账号数，每个身份能点进去", async () => {
  route(false, [{ code: "voice_guild_leader", name: "语聊公会长", group: "自然用户" }, { code: "ad_normal_user", name: "普通用户", group: "投流用户" }], [
    account({ id: "a", identities: ["voice_guild_leader"] }),
    account({ id: "b", identities: ["voice_guild_leader"], status: "leased" }),
    account({ id: "c", identities: ["ad_normal_user"] }),
    account({ id: "d", identities: [] }),
    account({ id: "e", identities: ["voice_guild_leader", "ad_normal_user"] }),
  ]);
  render(<AccountsPage />);
  const link = await screen.findByRole("link", { name: "语聊公会长" });
  expect(link).toHaveAttribute("href", "#/configs/accounts/voice_guild_leader");
  const row = link.closest("tr")!;
  expect(within(row).getByText("自然用户")).toBeInTheDocument();
  expect(within(row).getAllByText("2").length).toBeGreaterThan(0);
  expect(screen.getByRole("link", { name: "普通用户" })).toHaveAttribute("href", "#/configs/accounts/ad_normal_user");
  expect(screen.getByRole("link", { name: "不区分用户类型" })).toHaveAttribute("href", "#/configs/accounts/none");
});

test("总览：账号上的身份已被配置删除时仍能看到", async () => {
  route(true, [], [account({ identities: ["gone"] })]);
  render(<AccountsPage />);
  expect(await screen.findByRole("link", { name: "gone（已不在配置里）" })).toBeInTheDocument();
});

test("身份页：显示用户名，密码只显示已配置，不出现任何密码文本", async () => {
  route(true, [{ code: "voice_host", name: "语聊主播" }], [account({ identities: ["voice_host"] }), account({ id: "z", username: "other@x.invalid", identities: ["voice_user"] })]);
  render(<AccountsPage identity="voice_host" />);
  expect(await screen.findByText("guild-1@x.invalid")).toBeInTheDocument();
  expect(screen.queryByText("other@x.invalid")).not.toBeInTheDocument();
  expect(screen.getByText("已配置")).toBeInTheDocument();
  expect(screen.getByText("共 1 个账号")).toBeInTheDocument();
  expect(document.body.textContent).not.toMatch(/synthetic|pw-/);
});

test("非管理员：不能新增、改密码、删除、换身份", async () => {
  route(false, [{ code: "voice_host", name: "语聊主播" }], [account({ identities: ["voice_host"] })]);
  render(<AccountsPage identity="voice_host" />);
  await screen.findByText("guild-1@x.invalid");
  expect(screen.getByRole("button", { name: "新增账号" })).toBeDisabled();
  expect(screen.getByRole("button", { name: /修改 .* 的密码/ })).toBeDisabled();
  expect(screen.getByRole("button", { name: /删除 / })).toBeDisabled();
  expect(document.querySelector(".ant-select-disabled")).not.toBeNull();
});

test("管理员新增账号：把账号、密码和当前身份提交给接口", async () => {
  route(true, [{ code: "voice_guild_leader", name: "语聊公会长" }], []);
  const user = userEvent.setup();
  render(<AccountsPage identity="voice_guild_leader" />);
  await user.click(await screen.findByRole("button", { name: "新增账号" }));
  await user.type(await screen.findByLabelText("账号"), "g2@x.invalid");
  await user.type(screen.getByLabelText("密码"), "pw-secret-1");
  await user.click(screen.getByRole("button", { name: /保\s*存/ }));
  await waitFor(() => expect(lastBody("/api/account-pool")).toEqual({ username: "g2@x.invalid", password: "pw-secret-1", identities: ["voice_guild_leader"], source: null, project: "hafa" }));
});

test("账号和密码都必填：空着不提交", async () => {
  route(true, [{ code: "voice_host", name: "语聊主播" }], []);
  const user = userEvent.setup();
  render(<AccountsPage identity="voice_host" />);
  await user.click(await screen.findByRole("button", { name: "新增账号" }));
  await user.click(await screen.findByRole("button", { name: /保\s*存/ }));
  expect(await screen.findByText("请填写账号")).toBeInTheDocument();
  expect(screen.getByText("请填写密码")).toBeInTheDocument();
  expect(fetchMock.mock.calls.some(([, init]) => init?.method === "POST")).toBe(false);
});

test("管理员改密码：只提交新密码，页面不回显", async () => {
  route(true, [{ code: "voice_host", name: "语聊主播" }], [account({ identities: ["voice_host"] })]);
  const user = userEvent.setup();
  render(<AccountsPage identity="voice_host" />);
  await user.click(await screen.findByRole("button", { name: /修改 .* 的密码/ }));
  await user.type(await screen.findByLabelText("新密码"), "pw-new-2");
  await user.click(screen.getByRole("button", { name: /保\s*存/ }));
  await waitFor(() => expect(lastBody("/password")).toEqual({ password: "pw-new-2" }));
  expect(document.body.textContent).not.toContain("pw-new-2");
});

test("管理员删除账号：确认后调删除接口", async () => {
  route(true, [{ code: "voice_host", name: "语聊主播" }], [account({ identities: ["voice_host"] })]);
  const user = userEvent.setup();
  render(<AccountsPage identity="voice_host" />);
  await user.click(await screen.findByRole("button", { name: /删除 guild/ }));
  await user.click(await screen.findByRole("button", { name: "删 除" }));
  await waitFor(() => expect(lastBody("/delete")).toEqual({}));
});

test("管理员给账号加身份：提交账号的全部身份", async () => {
  route(true, [{ code: "voice_host", name: "语聊主播" }, { code: "voice_user", name: "语聊用户" }], [account({ identities: ["voice_host"] })]);
  const user = userEvent.setup();
  render(<AccountsPage identity="voice_host" />);
  await screen.findByText("guild-1@x.invalid");
  await user.click(screen.getByRole("combobox", { name: /的用户类型/ }));
  await user.click(await screen.findByText("语聊用户（voice_user）"));
  // 多选：提交的是账号的全部身份，不是只有新选的那个
  await waitFor(() => expect(lastBody("/identities")).toEqual({ identities: ["voice_host", "voice_user"] }));
});

test("一个账号有多个身份：在每个身份下都能看到，汇总里每个身份都数到它", async () => {
  const multi = account({ id: "m", username: "host-guild@x.invalid", identities: ["voice_host", "voice_guild_leader"] });
  route(false, [{ code: "voice_host", name: "语聊主播" }, { code: "voice_guild_leader", name: "语聊公会长" }], [multi]);
  const { unmount } = render(<AccountsPage identity="voice_host" />);
  expect(await screen.findByText("host-guild@x.invalid")).toBeInTheDocument();
  unmount();
  const second = render(<AccountsPage identity="voice_guild_leader" />);
  expect(await screen.findByText("host-guild@x.invalid")).toBeInTheDocument();
  second.unmount();
  render(<AccountsPage />);
  const host = (await screen.findByRole("link", { name: "语聊主播" })).closest("tr")!;
  const guild = screen.getByRole("link", { name: "语聊公会长" }).closest("tr")!;
  expect(within(host).getAllByText("1").length).toBeGreaterThan(0);
  expect(within(guild).getAllByText("1").length).toBeGreaterThan(0);
  // 有身份的账号不会再算进「不区分用户类型」
  expect(within(screen.getByRole("link", { name: "不区分用户类型" }).closest("tr")!).queryByText("1")).not.toBeInTheDocument();
});

test("新增账号时可以一次选多个身份", async () => {
  route(true, [{ code: "voice_host", name: "语聊主播" }, { code: "voice_guild_leader", name: "语聊公会长" }], []);
  const user = userEvent.setup();
  render(<AccountsPage identity="voice_host" />);
  await user.click(await screen.findByRole("button", { name: "新增账号" }));
  await user.type(await screen.findByLabelText("账号"), "hg@x.invalid");
  await user.type(screen.getByLabelText("密码"), "pw-1");
  await user.click(screen.getByRole("combobox", { name: "新账号的用户类型" }));
  await user.click(await screen.findByText("语聊公会长（voice_guild_leader）"));
  await user.click(screen.getByRole("button", { name: /保\s*存/ }));
  await waitFor(() => expect(lastBody("/api/account-pool")).toEqual({ username: "hg@x.invalid", password: "pw-1", identities: ["voice_host", "voice_guild_leader"], source: null, project: "hafa" }));
});

test("用户名不能重复：已有同名账号时提示并且不提交", async () => {
  route(true, [{ code: "voice_host", name: "语聊主播" }], [account({ username: "dup@x.invalid", identities: ["voice_user"] })]);
  const user = userEvent.setup();
  render(<AccountsPage identity="voice_host" />);
  await user.click(await screen.findByRole("button", { name: "新增账号" }));
  await user.type(await screen.findByLabelText("账号"), " dup@x.invalid ");
  await user.type(screen.getByLabelText("密码"), "pw-1");
  await user.click(screen.getByRole("button", { name: /保\s*存/ }));
  expect(await screen.findByText("这个账号已经存在，用户名不能重复")).toBeInTheDocument();
  expect(fetchMock.mock.calls.some(([, init]) => init?.method === "POST")).toBe(false);
});

test("用户来源：自然用户和投流用户可以单独选，和用户类型是两回事", async () => {
  route(true, [{ code: "normal_user", name: "普通用户" }], [account({ identities: ["normal_user"] })]);
  const user = userEvent.setup();
  render(<AccountsPage identity="normal_user" />);
  await screen.findByText("guild-1@x.invalid");
  await user.click(screen.getByRole("combobox", { name: /的用户来源/ }));
  await user.click(await screen.findByText("投流用户"));
  await waitFor(() => expect(lastBody("/source")).toEqual({ source: "ad" }));
  // 选了类型不会动身份
  expect(lastBody("/identities")).toBeUndefined();
});

test("新增账号时可以直接选用户来源", async () => {
  route(true, [{ code: "normal_user", name: "普通用户" }], []);
  const user = userEvent.setup();
  render(<AccountsPage identity="normal_user" />);
  await user.click(await screen.findByRole("button", { name: "新增账号" }));
  await user.type(await screen.findByLabelText("账号"), "ad1@x.invalid");
  await user.type(screen.getByLabelText("密码"), "pw-1");
  await user.click(screen.getByRole("combobox", { name: "新账号的用户来源" }));
  await user.click(await screen.findByText("投流用户"));
  await user.click(screen.getByRole("button", { name: /保\s*存/ }));
  await waitFor(() => expect(lastBody("/api/account-pool")).toEqual({ username: "ad1@x.invalid", password: "pw-1", identities: ["normal_user"], source: "ad", project: "hafa" }));
});

test("总览显示每个用户类型下各来源的账号数", async () => {
  route(false, [{ code: "normal_user", name: "普通用户" }], [
    account({ id: "a", identities: ["normal_user"], source: "ad" }),
    account({ id: "b", identities: ["normal_user"], source: "ad" }),
    account({ id: "c", identities: ["normal_user"], source: "natural" }),
    account({ id: "d", identities: ["normal_user"], source: null }),
  ]);
  render(<AccountsPage />);
  const row = (await screen.findByRole("link", { name: "普通用户" })).closest("tr")!;
  expect(within(row).getByText("自然用户 1 · 投流用户 2 · 未标来源 1")).toBeInTheDocument();
});
