"""setup 共用的 UI 小工具（不经过模型，直接用设备层）。

按 content-desc 找元素，找不到才报错，不猜坐标。
配置全部来自环境变量，由 Rust 节点在调起时设置；这里不读任何配置文件。
"""
from __future__ import annotations

import os
import sys
import time

from .device.android import MAX_DUMP_ATTEMPTS, AndroidDevice
from .device.base import Device, Element


def _env(name: str, default: str | None = None) -> str:
    v = os.environ.get(name, default)
    if v is None or v == "":
        print(f"缺少环境变量 {name}", file=sys.stderr)
        raise SystemExit(2)
    return v


# 设备平台：android（默认，adb 真机）/ ios_sim（本机 iOS 模拟器的 Safari，走 Appium）
PLATFORM = os.environ.get("HAFA_PLATFORM", "android") or "android"
if PLATFORM not in ("android", "ios_sim"):
    print(f"HAFA_PLATFORM 只能是 android 或 ios_sim，现在是 {PLATFORM}", file=sys.stderr)
    raise SystemExit(2)
SERIAL = _env("HAFA_SERIAL")
PKG = _env("HAFA_APP_PACKAGE", "com.apple.mobilesafari" if PLATFORM == "ios_sim" else None)
# iOS 没有 Activity 的概念
ACT = _env("HAFA_APP_ACTIVITY") if PLATFORM == "android" else os.environ.get("HAFA_APP_ACTIVITY", "")
# 网页用例的链接：有它就是网页模式（打开链接代替启动 App）
APP_URL = os.environ.get("HAFA_APP_URL", "").strip()
# 底部坐标的设备偏移：带三键导航栏的机型底部内容上移；主测试机为 0
BOTTOM_SHIFT = int(os.environ.get("HAFA_BOTTOM_SHIFT", "0") or 0)


def make_device(serial: str) -> Device:
    """按 HAFA_PLATFORM 建设备：Android 用 uiautomator2，iOS 模拟器用 Appium。"""
    if PLATFORM == "ios_sim":
        from .device.ios_sim import IosSimDevice

        return IosSimDevice(serial)
    return AndroidDevice(serial)


dev = make_device(SERIAL)


def normalize_label(text: str) -> str:
    return (text or "").replace("\n", " / ")


def label(element: Element, *, description_only: bool = False) -> str:
    return normalize_label(element.description if description_only else element.description or element.text)


def elements(retry: int = 4, *, device: Device | None = None) -> list[Element]:
    """过滤状态栏；空树重试由设备层统一处理。"""
    source = dev if device is None else device
    observed = source.elements() if retry >= MAX_DUMP_ATTEMPTS else source.elements(retry)
    return [element for element in observed if not element.in_status_bar]


def page_labels() -> list[str]:
    return [label(e) for e in elements() if label(e)]


def page_text() -> str:
    return "\n".join(page_labels())


def has(text: str) -> bool:
    return text in page_text()


def wait_for(text: str, timeout: float = 10) -> bool:
    end = time.time() + timeout
    while time.time() < end:
        if has(text):
            return True
        time.sleep(1)
    return False


def wait_for_any(texts: list[str] | tuple[str, ...], timeout: float = 10) -> bool:
    """页面上出现任意一个文字就算到了（同一个页面不同账号看到的文字可能不一样，不能只认一个）。"""
    end = time.time() + timeout
    while time.time() < end:
        if any(has(t) for t in texts):
            return True
        time.sleep(1)
    return False


def find(text: str, exact: bool = False, *, candidates: list[Element] | None = None,
         clickable: bool | None = None, description_only: bool = False) -> Element | None:
    """返回第一个 content-desc 命中的元素；优先可点击的。"""
    if description_only:
        text = normalize_label(text).strip()
    hits = []
    for element in elements() if candidates is None else candidates:
        if clickable is not None and element.clickable != clickable:
            continue
        candidate = label(element, description_only=description_only)
        if description_only:
            candidate = candidate.strip()
            if not candidate:
                continue
        if candidate == text if exact else text in candidate:
            hits.append(element)
    return min(hits, key=lambda element: not element.clickable, default=None)


def tap_text(text: str, exact: bool = False, wait: float = 1.5):
    e = find(text, exact)
    if e is None:
        raise LookupError(f"页面上找不到「{text}」")
    dev.tap(*e.center)
    time.sleep(wait)
    return e


REF_W, REF_H = 720, 1600   # 写死的坐标都是在这台尺寸的主测试机（OPPO）上量的


def scale(x: int, y: int, *, device: Device | None = None) -> tuple[int, int]:
    """把主测试机（720×1600）上量的坐标按当前手机的屏幕尺寸等比换算。取不到尺寸就原样返回。"""
    source = dev if device is None else device
    try:
        w, h = source.window_size()
    except Exception:  # noqa: BLE001  假设备、取尺寸失败：按原坐标
        return x, y
    return round(x * w / REF_W), round(y * h / REF_H)


def tap_ref(x: int, y: int, wait: float = 1.5, *, device: Device | None = None):
    """点没有标签的图标：坐标是在主测试机上量的，按当前手机等比换算后再点（换手机不会点偏到别处）。"""
    tap_xy(*scale(x, y, device=device), wait, device=device)


def find_hint(hint: str, candidates: list[Element] | None = None) -> Element | None:
    """按输入框的提示文字（hint）找输入框，如「Enter your email」。"""
    items = elements() if candidates is None else candidates
    return next((e for e in items if normalize_label(getattr(e, "hint", "")).strip() == hint), None)


def tap_xy(x: int, y: int, wait: float = 1.5, *, device: Device | None = None):
    source = dev if device is None else device
    source.tap(x, y)
    time.sleep(wait)
