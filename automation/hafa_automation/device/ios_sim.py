"""iOS 模拟器 Safari 的设备实现（Appium XCUITest）。

和 Rust 的 `crates/device/src/ios_sim.rs` 保持同一套做法：
- 一个 Safari 会话，平时停在原生上下文（NATIVE_APP）读元素树、点按；
- 元素树的位置是「点」，对外一律换成截图像素（和截图、Android 的坐标同一个单位）；
- Hafa 网页是 Flutter：刚打开时只有一个「Enable accessibility」按钮，读元素树时发现它就自动打开无障碍元素；
- 环境开关（Switch to debug environment）只认 XCUITest 的元素点击，按坐标点没反应。
"""
from __future__ import annotations

import base64
import json
import os
import struct
import subprocess
import time
import urllib.request
import xml.etree.ElementTree as ET

from .base import Device, Element, Locator

SAFARI = "com.apple.mobilesafari"
FLUTTER_ENABLE_A11Y = "Enable accessibility"
SWITCH_TO_DEBUG = "Switch to debug environment"
SWITCH_TO_RELEASE = "Switch to release environment"
DEFAULT_APPIUM = "http://127.0.0.1:4723"
MAX_ATTEMPTS = 3

# 点 Flutter 的无障碍占位元素：点击要落在它正中心，Flutter 才认
_ENABLE_A11Y_JS = ("var p=document.querySelector('flt-semantics-placeholder'); if(!p) return false; "
                   "var r=p.getBoundingClientRect(); p.dispatchEvent(new MouseEvent('click',{clientX:r.left+r.width/2,"
                   "clientY:r.top+r.height/2,bubbles:true,cancelable:true})); return true;")
_CLICKABLE = {"Button", "Link", "Cell", "TextField", "SecureTextField", "SearchField", "Switch", "Image"}


def wda_port(udid: str) -> int:
    """每台模拟器固定一个 WebDriverAgent 端口，算法和 Rust 一致（同一台模拟器两边用同一个端口）。"""
    acc = 0
    for b in udid.encode():
        acc = (acc * 31 + b) & 0xFFFFFFFF
    return 8100 + acc % 100


def _norm(s: str) -> str:
    """原样保留换行（和 Android 的 content-desc 一样），由 ui.normalize_label 统一换成「 / 」。"""
    return (s or "").strip()


def parse_source(xml: str, scale: float) -> list[Element]:
    """XCUITest 页面源码（单位：点）→ 元素列表（单位：截图像素）。
    看不见的、在屏幕外的（Flutter 会把节点放到 y=-99937）、没文字又不可点的容器都不要。"""
    root = ET.fromstring(xml)
    out: list[Element] = []
    px = lambda v: round(v * scale)  # noqa: E731
    for i, n in enumerate(root.iter()):
        tag = n.tag
        if not tag.startswith("XCUIElementType") or n.get("visible") == "false":
            continue
        try:
            x, y, w, h = (float(n.get(k, "")) for k in ("x", "y", "width", "height"))
        except ValueError:
            continue
        if w <= 1 or h <= 1 or y + h <= 0 or x + w <= 0:
            continue
        cls = tag.removeprefix("XCUIElementType")
        label, name, value = _norm(n.get("label", "")), _norm(n.get("name", "")), _norm(n.get("value", ""))
        traits = n.get("traits", "")
        field = "Field" in cls
        clickable = cls in _CLICKABLE and ("Button" in traits or "Link" in traits or field or cls in ("Cell", "Switch"))
        desc = label or name
        text = value if value != desc else ""
        placeholder = _norm(n.get("placeholderValue", ""))
        if not desc and not text and not clickable:
            continue
        out.append(Element(
            index=i, description=desc, text=text, resource_id=name, class_name=cls, clickable=clickable,
            bounds=(px(x), px(y), px(x + w), px(y + h)),
            # 输入框的提示文字：XCUITest 的 placeholderValue；Flutter 输入框没填时提示文字就是 label
            hint=placeholder or (desc if field and not value else ""),
            package=SAFARI, sensitive_input=cls == "SecureTextField",
        ))
    return out


def png_size(png: bytes) -> tuple[int, int] | None:
    if len(png) < 24 or png[:8] != b"\x89PNG\r\n\x1a\n":
        return None
    return struct.unpack(">II", png[16:24])


def simctl(*args: str, timeout: float = 60) -> str:
    r = subprocess.run(["xcrun", "simctl", *args], capture_output=True, text=True, timeout=timeout)
    if r.returncode != 0:
        raise RuntimeError(f"xcrun simctl {' '.join(args)} 失败（退出码 {r.returncode}）：{r.stderr.strip()}")
    return r.stdout


class IosSimDevice(Device):
    """一台已启动的 iOS 模拟器里的 Safari。坐标一律是截图像素。"""

    def __init__(self, udid: str, appium: str | None = None):
        self.udid = udid
        self.appium = (appium or os.environ.get("HAFA_APPIUM_URL") or DEFAULT_APPIUM).rstrip("/")
        self._sid: str | None = None
        self._scale = 1.0

    # ---------- WebDriver ----------
    def _call(self, method: str, path: str, body: dict | None = None, timeout: float = 120):
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.appium + path, data=data, method=method,
                                     headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                payload = json.loads(resp.read() or b"{}")
        except urllib.error.HTTPError as e:
            try:
                v = json.loads(e.read() or b"{}").get("value", {})
                msg = v.get("message") or v.get("error") or ""
            except ValueError:
                msg = ""
            raise RuntimeError(f"Appium {method} {path} 失败（HTTP {e.code}）：{msg[:500]}") from None
        except OSError as e:
            raise RuntimeError(f"连不上 Appium（{self.appium}）：{e}。请先在这台 Mac 上运行 appium") from None
        return payload.get("value")

    def _drop_stale_sessions(self) -> None:
        """同一台模拟器上残留的会话（如 AI 执行留下、还没超时回收的）会抢 WebDriverAgent，先关掉。"""
        try:
            sessions = self._call("GET", "/appium/sessions", timeout=10) or []
        except RuntimeError:
            return
        for s in sessions:
            caps = s.get("capabilities") or {}
            if caps.get("udid") == self.udid or caps.get("appium:udid") == self.udid:
                try:
                    self._call("DELETE", f"/session/{s['id']}", timeout=60)
                except RuntimeError:
                    pass

    def session(self) -> str:
        if self._sid:
            return self._sid
        self._drop_stale_sessions()
        caps = {"capabilities": {"alwaysMatch": {
            "platformName": "iOS", "appium:automationName": "XCUITest", "appium:udid": self.udid,
            # 不用 browserName=Safari：那种会话每次新建都会重启 Safari（开无痕标签页），测试环境开关和登录状态全丢。
            # 按 App 附着到已经开着的 Safari，不重启、不清数据；includeSafariInWebviews 让网页上下文还能用
            "appium:bundleId": SAFARI, "appium:forceAppLaunch": False, "appium:shouldTerminateApp": False,
            "appium:noReset": True, "appium:includeSafariInWebviews": True,
            "appium:newCommandTimeout": 300, "appium:wdaLaunchTimeout": 480000, "appium:wdaLocalPort": wda_port(self.udid),
        }}}
        v = self._call("POST", "/session", caps, timeout=600)
        sid = v["sessionId"]
        try:
            self._call("POST", f"/session/{sid}/context", {"name": "NATIVE_APP"})
            rect = self._call("GET", f"/session/{sid}/window/rect")
            shot = base64.b64decode(self._call("GET", f"/session/{sid}/screenshot"))
        except Exception:
            # 会话建好了但没初始化完：删掉，不留着占 WebDriverAgent
            try:
                self._call("DELETE", f"/session/{sid}", timeout=60)
            except RuntimeError:
                pass
            raise
        size = png_size(shot)
        self._scale = max(1.0, size[0] / float(rect.get("width") or 1)) if size else 1.0
        self._sid = sid
        return sid

    def close(self) -> None:
        if self._sid:
            try:
                self._call("DELETE", f"/session/{self._sid}", timeout=60)
            except RuntimeError:
                pass
            self._sid = None

    def _web_context(self, sid: str) -> str:
        contexts = self._call("GET", f"/session/{sid}/contexts") or []
        web = [c for c in contexts if isinstance(c, str) and c.startswith("WEBVIEW")]
        if not web:
            raise RuntimeError("Safari 里没有可用的网页")
        return web[-1]

    def exec_web(self, script: str):
        """在网页上下文里执行一段脚本，执行完切回原生上下文。"""
        sid = self.session()
        self._call("POST", f"/session/{sid}/context", {"name": self._web_context(sid)})
        try:
            return self._call("POST", f"/session/{sid}/execute/sync", {"script": script, "args": []})
        finally:
            self._call("POST", f"/session/{sid}/context", {"name": "NATIVE_APP"})

    # ---------- 网页 ----------
    def open_url(self, url: str, wait: float = 6) -> None:
        simctl("openurl", self.udid, url)
        time.sleep(wait)

    def reset_web_state(self) -> None:
        """清掉网页的登录状态（cookie、localStorage、sessionStorage）并重新加载：回到「未登录、正式环境」。"""
        sid = self.session()
        self._call("POST", f"/session/{sid}/context", {"name": self._web_context(sid)})
        try:
            self._call("DELETE", f"/session/{sid}/cookie")
            self._call("POST", f"/session/{sid}/execute/sync", {"script": (
                "localStorage.clear(); sessionStorage.clear(); setTimeout(function(){location.reload();}, 50); return true;"),
                "args": []})
        finally:
            self._call("POST", f"/session/{sid}/context", {"name": "NATIVE_APP"})
        time.sleep(6)

    def click_label(self, label: str) -> None:
        """按标签找元素并用 XCUITest 的元素点击（Hafa 的环境开关只认这种点击）。"""
        sid = self.session()
        found = self._call("POST", f"/session/{sid}/element", {"using": "accessibility id", "value": label})
        el = next(iter(found.values())) if isinstance(found, dict) and found else None
        if not el:
            raise LookupError(f"找不到「{label}」")
        self._call("POST", f"/session/{sid}/element/{el}/click", {})

    # ---------- 应用 ----------
    def launch_app(self, package: str, activity: str | None = None) -> None:
        simctl("launch", self.udid, package)

    def stop_app(self, package: str) -> None:
        try:
            simctl("terminate", self.udid, package)
        except RuntimeError as e:
            if "found nothing to terminate" not in str(e) and "not running" not in str(e):
                raise
        self.close()   # Safari 关了，原来的会话也不能用了

    # ---------- 观察 ----------
    def screenshot(self) -> bytes:
        sid = self.session()
        return base64.b64decode(self._call("GET", f"/session/{sid}/screenshot"))

    def hierarchy(self, retry: int | None = None) -> str:
        sid = self.session()
        return self._call("GET", f"/session/{sid}/source") or ""

    def elements(self, retry: int | None = None) -> list[Element]:
        attempts = min(retry or MAX_ATTEMPTS, MAX_ATTEMPTS)
        els: list[Element] = []
        for attempt in range(attempts):
            els = parse_source(self.hierarchy(), self._scale)
            if any(e.description == FLUTTER_ENABLE_A11Y and e.clickable for e in els):
                self.exec_web(_ENABLE_A11Y_JS)
                time.sleep(1.5)
                continue
            if els:
                return els
            if attempt + 1 < attempts:
                time.sleep(0.8)
        return els

    def window_size(self) -> tuple[int, int]:
        size = png_size(self.screenshot())
        if size is None:
            raise RuntimeError("截图不是 PNG")
        return size

    # ---------- 操作 ----------
    def _touch(self, points: list[tuple[int, int]], move_ms: int, hold_ms: int) -> None:
        sid = self.session()
        pt = lambda v: round(v / self._scale)  # noqa: E731
        acts = [{"type": "pointerMove", "duration": 0, "x": pt(points[0][0]), "y": pt(points[0][1])},
                {"type": "pointerDown", "button": 0}, {"type": "pause", "duration": hold_ms}]
        acts += [{"type": "pointerMove", "duration": move_ms, "x": pt(x), "y": pt(y)} for x, y in points[1:]]
        acts.append({"type": "pointerUp", "button": 0})
        self._call("POST", f"/session/{sid}/actions", {"actions": [
            {"type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": acts}]})

    def tap(self, x: int, y: int) -> None:
        self._touch([(int(x), int(y))], 0, 80)

    def tap_element(self, locators: list[Locator]) -> Locator:
        els = self.elements()
        for loc in locators:
            if loc.by == "point":
                self.tap(*loc.value)
                return loc
            match = None
            if loc.by == "description":
                match = next((e for e in els if e.description == loc.value), None)
            elif loc.by == "description_contains":
                match = next((e for e in els if loc.value in e.description), None)
            elif loc.by == "text":
                match = next((e for e in els if e.text == loc.value), None)
            elif loc.by == "resource_id":
                match = next((e for e in els if e.resource_id == loc.value), None)
            if match is not None:
                self.tap_center(match)
                return loc
        raise LookupError(f"所有定位都失效: {[l.to_dict() for l in locators]}")

    def input_text(self, text: str, clear: bool = True) -> None:
        """往当前聚焦的输入框输入（中英文都行）。先点一下输入框让它聚焦。"""
        sid = self.session()
        active = self._call("GET", f"/session/{sid}/element/active")
        el = next(iter(active.values())) if isinstance(active, dict) and active else None
        if not el:
            raise RuntimeError("没有聚焦的输入框：先点一下输入框")
        if clear:
            self._call("POST", f"/session/{sid}/element/{el}/clear", {})
        self._call("POST", f"/session/{sid}/element/{el}/value", {"text": text})
        self._wait_value(sid, el, text, clear)

    def _wait_value(self, sid: str, el: str, text: str, cleared: bool, timeout: float = 5) -> None:
        """Flutter 网页回写输入框的值比较慢：刚输完就读页面会读到半截（还可能把半截账号带进报错）。
        等到框里的值长度对上再返回（密码框的值是同样个数的圆点）；超时不报错，交给后面的步骤判断。"""
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                value = self._call("GET", f"/session/{sid}/element/{el}/attribute/value", timeout=10) or ""
            except RuntimeError:
                return   # 元素已经不在了（页面变了）：没法再确认
            if (len(value) >= len(text)) if not cleared else (len(value) == len(text)):
                return
            time.sleep(0.3)

    def swipe(self, direction: str, scale: float = 0.6) -> None:
        w, h = self.window_size()
        cx, cy = w // 2, h // 2
        dist = int(min(w, h) * scale / 2)
        mapping = {"up": (cx, cy + dist, cx, cy - dist), "down": (cx, cy - dist, cx, cy + dist),
                   "left": (cx + dist, cy, cx - dist, cy), "right": (cx - dist, cy, cx + dist, cy)}
        if direction not in mapping:
            raise ValueError(f"不支持的滑动方向: {direction}")
        sx, sy, ex, ey = mapping[direction]
        self._touch([(sx, sy), (ex, ey)], 400, 50)

    def back(self) -> None:
        """iOS 没有返回键：从屏幕左边缘往右滑（Safari 的返回手势）。"""
        w, h = self.window_size()
        self._touch([(2, h // 2), (w * 3 // 4, h // 2)], 300, 0)

    def drag(self, x1: int, y1: int, x2: int, y2: int, duration: float = 0.8) -> None:
        self._touch([(int(x1), int(y1)), (int(x2), int(y2))], int(duration * 1000), 300)

    def tap_input(self, element: Element) -> None:
        # iOS 输入框的节点就是框本身，不会把上面的标题包进来：点中心
        self.tap_center(element)
