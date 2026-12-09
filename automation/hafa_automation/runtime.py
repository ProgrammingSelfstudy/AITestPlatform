"""生成脚本使用的 UI 接口：以 content-desc 定位，坐标和 XPath 兜底。"""
from __future__ import annotations

import re
import time

from .device.base import Element, Locator

LIST_TOP, LIST_BOTTOM = 163, 1487

# 账号占位符：脚本里只写它，真实值只在平台执行时由 pytest 插件（从执行节点经 stdin 拿到）注入，用完即清。
_PLACEHOLDER = re.compile(r"^\{\{account\.(username|password)\}\}$")
_credentials: dict[str, str] | None = None


def use_credentials(credentials: dict[str, str] | None) -> None:
    """pytest 插件在领到账号租约时设置、用例结束时清空。其它地方不要调用。"""
    global _credentials
    _credentials = dict(credentials) if credentials else None


def resolve_input(text: str) -> str:
    """把 {{account.username}} / {{account.password}} 换成真实值；没有凭证时报错（不猜、不留空）。
    报错信息里只出现占位符，不出现真实值。"""
    match = _PLACEHOLDER.match(text)
    if match is None:
        return text
    if not _credentials or not _credentials.get(match.group(1)):
        raise AssertionError(f"这一步要输入 {text}，但当前没有注入账号凭证：只有在平台执行、领到账号租约时才会注入，本地回放做不了这一步")
    return _credentials[match.group(1)]


def _resolve_anchor(label: str) -> str:
    """锚点文字是 {{account.xxx}} 占位符时换成真实值（有凭证才换）；不是占位符原样返回。"""
    match = _PLACEHOLDER.match(label.strip())
    if match is None or not _credentials:
        return label
    return _credentials.get(match.group(1)) or label


class Ui:
    """Page Object 共用的设备操作和断言等待。"""

    def __init__(self, serial: str | None = None):
        # 延后加载设备配置，让收集脚本和导出契约不依赖设备环境变量。
        from . import ui

        self.serial = serial or ui._env("HAFA_SERIAL")
        self.pkg, self.act = ui.PKG, ui.ACT
        self.dev = ui.dev if self.serial == ui.SERIAL else ui.make_device(self.serial)
        self._ui = ui

    def elements(self, retry: int = 4):
        """读取非状态栏元素；每次读取最多请求三次控件树。"""
        return self._ui.elements(retry, device=self.dev)

    def _labels(self, elements: list[Element]) -> list[str]:
        return [self._ui.label(element).strip() for element in elements if element.description or element.text]

    def labels(self) -> list[str]:
        """返回页面文字，换行统一为「 / 」。没有描述时可读取原生文字。"""
        return self._labels(self.elements())

    def _find(self, text: str, exact: bool, candidates: list[Element], clickable: bool | None = None):
        return self._ui.find(text, exact, candidates=candidates, clickable=clickable, description_only=True)

    def find(self, text: str, *, exact: bool = True, clickable: bool | None = None):
        """按 content-desc 找元素，优先返回可点元素；没有匹配则返回 None。"""
        return self._find(_resolve_anchor(text), exact, self.elements(), clickable)

    def has(self, text: str, *, exact: bool = False) -> bool:
        """检查页面文字，不等待。"""
        text = self._ui.normalize_label(_resolve_anchor(text)).strip()
        return any((label == text if exact else text in label) for label in self.labels() if label)

    def read(self, pattern: str) -> str | None:
        """返回第一条匹配正则的页面文字。"""
        regex = re.compile(pattern)
        return next((label for label in self.labels() if regex.search(label)), None)

    def wait_text(self, text: str, timeout: float = 10, *, exact: bool = False) -> None:
        """等到页面出现该文字，超时抛出断言错误。"""
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.has(text, exact=exact):
                return
            time.sleep(0.5)
        raise AssertionError(f"等待超时：页面没有出现「{text}」。当前页面文字：{self.labels()[:15]}")

    def wait_gone(self, text: str, timeout: float = 10) -> None:
        """等到页面上的文字消失。"""
        deadline = time.time() + timeout
        while time.time() < deadline:
            if not self.has(text):
                return
            time.sleep(0.5)
        raise AssertionError(f"等待超时：页面上的「{text}」没有消失")

    def wait_any(self, texts: list[str], timeout: float = 10) -> str:
        """等到任一候选文字出现，按参数顺序返回先匹配的候选。"""
        deadline = time.time() + timeout
        while time.time() < deadline:
            for text in texts:
                if self.has(text):
                    return text
            time.sleep(0.5)
        raise AssertionError(f"等待超时：{texts} 都没有出现。当前页面文字：{self.labels()[:15]}")

    def tap_xy(self, x: int, y: int, wait: float = 1.0) -> None:
        """点击没有描述的固定位置图标。"""
        self._ui.tap_xy(int(x), int(y), wait, device=self.dev)

    def tap(self, text: str, *, xy: tuple[int, int] | None = None, exact: bool = True,
            scroll: bool = False, wait: float = 1.0, offset: tuple[float, float] | None = None) -> None:
        """先按描述定位。原坐标还在命中范围内时点原坐标，否则点元素中心。

        找不到描述才用坐标；两者都没有时，text 为显式路径（以 / 或 .// 开头）才尝试 XPath。
        """
        target = self.scroll_to(text, exact=exact) if scroll else self.find(text, exact=exact)
        if target is not None or xy is not None:
            self._tap_found(target, xy, wait, f"「{text}」", offset)
            return
        if text.startswith(("/", ".//")):
            try:
                self.dev.tap_element([Locator("xpath", text)])
            except LookupError:
                pass
            else:
                self.wait(wait)
                return
        raise AssertionError(f"找不到「{text}」。当前页面文字：{self.labels()[:15]}")

    def _tap_found(self, target, xy, wait: float, what: str, offset: tuple[float, float] | None = None) -> None:
        """有录制触点时按元素内比例还原；手写脚本仍可用 xy 或元素中心。"""
        if target is not None:
            left, top, right, bottom = target.bounds
            if offset is not None:
                rx, ry = offset
                if not (0 <= rx <= 1 and 0 <= ry <= 1):
                    raise ValueError("控件内触点比例必须在 0～1 之间")
                x = min(left + round(rx * (right - left)), max(left, right - 1))
                y = min(top + round(ry * (bottom - top)), max(top, bottom - 1))
                xy = (x, y)
            elif xy is None or not (left <= xy[0] <= right and top <= xy[1] <= bottom):
                xy = target.center
        if xy is None:
            raise AssertionError(f"找不到{what}。当前页面文字：{self.labels()[:15]}")
        self.tap_xy(*xy, wait=wait)

    def tap_id(self, resource_id: str, *, xy: tuple[int, int] | None = None, wait: float = 1.0,
               offset: tuple[float, float] | None = None) -> None:
        """按控件 ID（resource-id）点击，同 ID 有多个时点第一个可点击的；找不到时用 xy 兜底。"""
        found = [e for e in self.elements() if e.resource_id == resource_id]
        target = next((e for e in found if e.clickable), found[0] if found else None)
        self._tap_found(target, xy, wait, f"控件 ID「{resource_id}」", offset)

    def tap_text(self, text: str, *, xy: tuple[int, int] | None = None, exact: bool = True, wait: float = 1.0,
                 offset: tuple[float, float] | None = None) -> None:
        """按控件文字（text 属性，原生控件和系统界面常见）点击；找不到时用 xy 兜底。"""
        want = self._ui.normalize_label(text).strip()
        found = [e for e in self.elements()
                 if e.text and ((self._ui.normalize_label(e.text).strip() == want) if exact else want in self._ui.normalize_label(e.text))]
        target = next((e for e in found if e.clickable), found[0] if found else None)
        self._tap_found(target, xy, wait, f"文字「{text}」", offset)

    def _by_hint(self, hint: str):
        want = self._ui.normalize_label(hint).strip()
        return next((e for e in self.elements() if self._ui.normalize_label(e.hint).strip() == want), None)

    def tap_hint(self, hint: str, *, xy: tuple[int, int] | None = None, wait: float = 1.0,
                 offset: tuple[float, float] | None = None) -> None:
        """按输入框的提示文字（hint，如「Enter your email」）点击；找不到时用 xy 兜底。"""
        self._tap_found(self._by_hint(hint), xy, wait, f"提示文字为「{hint}」的输入框", offset)

    def type_hint(self, hint: str, text: str, *, xy: tuple[int, int] | None = None) -> None:
        """在提示文字为 hint 的输入框里输入；清空旧值并收起键盘。找不到时用 xy 兜底聚焦。"""
        target = self._by_hint(hint)
        if target is not None:
            self.dev.tap_input(target)
        elif xy is not None:
            self.tap_xy(*xy, wait=0)
        else:
            raise AssertionError(f"找不到提示文字为「{hint}」的输入框。当前页面文字：{self.labels()[:15]}")
        self.wait(0.6)
        self.dev.input_text(resolve_input(text))

    def tap_near(self, anchor: str, dx: float, dy: float, *, by: str = "desc",
                 xy: tuple[int, int] | None = None, wait: float = 1.0) -> None:
        """点没有标签的图标（如弹窗的 X）：先找有标签的锚点控件，再按相对它中心的偏移点击。
        by 是锚点的找法：desc（描述）/ id（控件 ID）/ text（文字）/ hint（提示文字）。
        dx、dy 以屏幕宽度为单位（0.1 = 屏宽的 10%），720 和 1080 宽的手机都适用；找不到锚点时用 xy 兜底。"""
        norm = self._ui.normalize_label
        want = norm(anchor).strip()
        field = {"desc": "description", "id": "resource_id", "text": "text", "hint": "hint"}.get(by)
        if field is None:
            raise ValueError(f"不支持的锚点找法：{by}")
        target = next((e for e in self.elements() if norm(getattr(e, field, "") or "").strip() == want), None)
        if target is not None:
            width = self.dev.window_size()[0] if hasattr(self.dev, "window_size") else 720
            cx, cy = target.center
            xy = (round(cx + dx * width), round(cy + dy * width))
        if xy is None:
            raise AssertionError(f"找不到锚点「{anchor}」。当前页面文字：{self.labels()[:15]}")
        self.tap_xy(*xy, wait=wait)

    def _screen(self) -> tuple[int, int]:
        return tuple(self.dev.window_size()) if hasattr(self.dev, "window_size") else (720, 1600)

    def tap_ratio(self, rx: float, ry: float, *, wait: float = 1.0) -> None:
        """点没有任何标签、附近也没有锚点的位置：按屏幕比例（0～1）点，不写像素坐标，分辨率不同的手机也对得上。
        只是比写死像素好，界面一改版还是会点偏：这类控件要让研发补语义标签或 ID。"""
        if not (0 <= rx <= 1 and 0 <= ry <= 1):
            raise ValueError(f"屏幕比例要在 0～1 之间：({rx}, {ry})")
        w, h = self._screen()
        self.tap_xy(round(rx * w), round(ry * h), wait=wait)

    def type_at(self, rx: float, ry: float, text: str) -> None:
        """在没有任何标签的输入框里输入：按屏幕比例点它聚焦，再输入（清空旧值并收起键盘）。"""
        self.tap_ratio(rx, ry, wait=0.6)
        self.dev.input_text(resolve_input(text))

    def scroll_to(self, text: str, *, exact: bool = True, max_swipes: int = 10):
        """向上滑动，直到描述匹配的元素完整可见、页面不动或达到上限。"""
        if max_swipes < 0:
            return None
        elements = self.elements()
        for swipes in range(max_swipes + 1):
            target = self._find(text, exact, elements)
            if target is not None:
                _, top, _, bottom = target.bounds
                # 可见区是在 1600 高的主测试机上量的，按当前屏幕高度等比换算（iOS 模拟器是 2622 高）
                k = self._screen()[1] / 1600
                if bottom - top >= 100 * k:
                    visible = top >= LIST_TOP * k and bottom <= LIST_BOTTOM * k
                else:
                    visible = top >= 100 * k and bottom <= 1480 * k
                if visible:
                    return target
            if swipes == max_swipes:
                break
            self.swipe()
            next_elements = self.elements()
            if self._labels(next_elements) == self._labels(elements):
                return None
            elements = next_elements
        return None

    def type_after(self, prev_label: str, text: str, *, xy: tuple[int, int] | None = None) -> None:
        """在控件树中指定描述后的第一个可点输入框输入；清空旧值并收起键盘。"""
        elements = self.elements()
        # 轨迹里输过账号的输入框，标签被脱敏成了占位符；回放时页面上是真实值，要换回来才对得上
        anchor = self._ui.normalize_label(_resolve_anchor(prev_label)).strip()
        index = next((index for index, element in enumerate(elements)
                      if anchor and self._ui.label(element, description_only=True).strip() == anchor), None)
        if index is None and anchor and _PLACEHOLDER.match(prev_label.strip()):
            # 锚点是填过账号的输入框：iOS 上内容在 value（Element.text）里，描述是空的或提示文字。
            # 只在占位符锚点、且命中的确实是输入框时按内容找，普通文字仍只认描述
            index = next((index for index, element in enumerate(elements)
                          if "Field" in (element.class_name or "")
                          and self._ui.normalize_label(element.text or "").strip() == anchor), None)
        target = None
        if index is not None:
            target = next((element for element in elements[index + 1:] if element.clickable), None)
        if target is not None:
            self.dev.tap_input(target)
        elif xy is not None:
            self.tap_xy(*xy, wait=0)
        else:
            raise AssertionError(f"找不到「{prev_label}」后面的输入框。当前页面文字：{self._labels(elements)[:15]}")
        self.wait(0.6)
        self.dev.input_text(resolve_input(text))

    def drag(self, x1: int, y1: int, x2: int, y2: int, duration: float = 0.8, wait: float = 1.0) -> None:
        """按住拖动；滑块的起点和终点应远离屏幕边缘。"""
        self.dev.drag(int(x1), int(y1), int(x2), int(y2), duration)
        self.wait(wait)

    def swipe(self, direction: str = "up", wait: float = 0.8) -> None:
        """滑动整个页面，方向为 up / down / left / right。"""
        self.dev.swipe(direction)
        self.wait(wait)

    def back(self, wait: float = 1.0) -> None:
        """按系统返回键。"""
        self.dev.back()
        self.wait(wait)

    def restart_app(self, wait: float = 6) -> None:
        """强行停止后冷启动应用；网页用例是关掉浏览器后重新打开链接（登录状态保留）。"""
        self.dev.stop_app(self.pkg)
        self.wait(1.5)
        if self._ui.APP_URL and hasattr(self.dev, "open_url"):
            self.dev.open_url(self._ui.APP_URL, wait=wait)
            return
        self.dev.launch_app(self.pkg, self.act)
        self.wait(wait)

    def wait(self, seconds: float) -> None:
        """固定等待；只用于本来就要等时间的步骤。"""
        time.sleep(seconds)

    def debug_overlay_up(self) -> bool:
        """检测语音调试面板的全屏 Close 遮罩。"""
        return any(self._ui.label(element).strip() == "Close" and element.bounds == (0, 0, 720, 1600)
                   for element in self.elements())

    def dismiss_debug_overlay(self) -> bool:
        """最多尝试关闭语音调试面板三次，返回是否点击过关闭按钮。"""
        closed = False
        for _ in range(3):
            if not self.debug_overlay_up():
                break
            self.tap_xy(668, 1005, wait=1.5)
            closed = True
        return closed

    def close_popups(self) -> None:
        """关闭语音调试、首页活动和签到弹窗，不执行签到。"""
        self.dismiss_debug_overlay()
        for _ in range(4):
            if self.has("Close activities"):
                self.tap_xy(360, 1265, wait=1.5)
            elif self.has("Close sign-in"):
                self.tap("Close sign-in", exact=True)
            else:
                break
