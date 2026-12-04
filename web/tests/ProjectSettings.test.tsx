import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import ProjectSettingsDialog from "../src/ProjectSettingsDialog";
import { rememberUserName } from "../src/identity";
import { rememberReviewToken } from "../src/reviewLogic";

const fetchMock = vi.fn<typeof fetch>();
beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  rememberUserName("小明");
  rememberReviewToken("tok-1234");
});
afterEach(() => { vi.unstubAllGlobals(); fetchMock.mockReset(); localStorage.clear(); rememberReviewToken(""); });

test("项目配置：读出已有的 web 测试链接，改完保存带口令", async () => {
  fetchMock.mockImplementation(async () => Response.json({ web_url: "https://old.example.com" }));
  const onClose = vi.fn();
  const user = userEvent.setup();
  render(<ProjectSettingsDialog project="hafa" onClose={onClose} />);
  const input = await screen.findByLabelText("web 测试链接");
  expect(input).toHaveValue("https://old.example.com");
  await user.clear(input);
  await user.type(input, "https://new.example.com");
  await user.click(screen.getByRole("button", { name: /保\s*存/ }));
  await waitFor(() => expect(onClose).toHaveBeenCalled());
  const [url, init] = fetchMock.mock.calls.find(([, i]) => i?.method === "POST")!;
  expect(String(url)).toBe("/api/projects/hafa/settings");
  expect(JSON.parse(String(init?.body))).toEqual({ web_url: "https://new.example.com" });
  expect(new Headers(init?.headers).get("x-review-token")).toBe("tok-1234");
});
