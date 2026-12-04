import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import IdentityHint from "../src/IdentityHint";
import { NEED_LOGIN_MESSAGE, readUserName, readUserToken } from "../src/identity";

const fetchMock = vi.fn<typeof fetch>();

beforeEach(() => vi.stubGlobal("fetch", fetchMock));
afterEach(() => {
  vi.unstubAllGlobals();
  fetchMock.mockReset();
});

const posts = () => fetchMock.mock.calls.filter(([, init]) => init?.method === "POST");

test("这里不能建名字；需要登录时输密码，失败可以重试，密码不落浏览器存储", async () => {
  const name = "小明";
  const password = crypto.randomUUID();
  const token = "ab".repeat(32);
  const onLogin = vi.fn();
  let attempts = 0;
  fetchMock.mockImplementation(async () => {
    attempts += 1;
    if (attempts === 1) return new Response("名字或密码不对", { status: 403 });
    return Response.json({ name, token });
  });
  const user = userEvent.setup();
  render(<IdentityHint userName={name} expiresAt={null} nameProblem={NEED_LOGIN_MESSAGE} onForget={() => {}} onLogin={onLogin} />);
  expect(screen.queryByRole("button", { name: "创建名字" })).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "登录" }));
  const dialog = within(await screen.findByRole("dialog"));
  await user.type(dialog.getByLabelText("密码"), password);
  await user.click(dialog.getByRole("button", { name: "登录" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("名字或密码不对");
  expect(dialog.getByLabelText("密码")).toHaveValue("");
  await user.type(dialog.getByLabelText("密码"), password);
  await user.click(dialog.getByRole("button", { name: "登录" }));
  await waitFor(() => expect(onLogin).toHaveBeenCalled());
  expect(posts().map(([path]) => path)).toEqual(["/api/login", "/api/login"]);
  expect(readUserName()).toBe(name);
  expect(readUserToken(name) === token).toBe(true);
  expect(Object.values(window.localStorage).some((value) => value.includes(password))).toBe(false);
});
