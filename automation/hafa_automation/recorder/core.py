"""录制的核心逻辑：认控件、记步骤、生成脚本和用例。不碰设备，方便测试。

定位方式的优先级：控件 ID（resource-id）→ 描述（content-desc）→ 文字（text）→ 输入框提示文字（hint）→ 坐标。
有控件 ID 就按 ID（不随文案、语言变化，最稳）；没有 ID 才按描述。
- 脚本里**不写像素坐标**：按 ID / 描述 / 文字 / 提示文字 / 相对锚点找，找不到直接报错，不乱点；
- 什么标签都没有、附近也没锚点，才按屏幕比例点（tap_ratio），步骤标「坐标」提醒，要研发补标签。
Hafa 是 Flutter：默认没有控件 ID，要研发给控件加 `Semantics(identifier: ...)` 才会有。
"""
from __future__ import annotations

import json
import re
from dataclasses import dataclass, field, replace

from ..device.base import Element

# 铺满屏幕的外层容器不当作被点的控件（H5 页面的根节点会把整页文字拼在一起）
MAX_AREA_RATIO = 0.4
_DYNAMIC = re.compile(r"^[\d\s:./%,$¥+\-–]+$|\d{1,2}:\d{2}|\d{4}-\d{2}-\d{2}|ID\s*:?\s*\d{4,}|\d+\.\d+|\d{4,}|\d{1,3}(,\d{3})+", re.I)
_SECRET = re.compile(r"\{\{\s*account|password|密码", re.I)
_CREDENTIAL_ID = re.compile(r"password|passwd|(?:^|_)pwd(?:_|$)|username|user_name|login_email|login_account", re.I)
_CREDENTIAL_HINT = re.compile(r"\b(?:pass(?:word|code)|user\s*name|e-?mail)\b|密码|用户名|账号|邮箱", re.I)
_CREDENTIAL_LABEL = re.compile(r"(?:(?:enter|confirm|repeat|new|current)\s+)*(?:your\s+)?"
                               r"(?:password|passcode|user\s*name|e-?mail(?: address)?|login account)"
                               r"|(?:请输入|确认|新|当前)?(?:密码|用户名|账号|邮箱)", re.I)


def credential_field(e: Element) -> bool:
    return (e.sensitive_input or bool(_CREDENTIAL_ID.search(e.resource_id.rsplit("/", 1)[-1]))
            or bool(_CREDENTIAL_HINT.search(e.hint))
            or any(_CREDENTIAL_LABEL.fullmatch(value.strip()) for value in (e.description, e.text)))


def recording_element(e: Element) -> Element:
    """Android 和 Flutter 均可能把输入值放在 text 或 content-desc，不用这些值高亮或生成定位器。"""
    if credential_field(e):
        return replace(e, text="", description="", sensitive_input=True)
    return e


def norm(text: str) -> str:
    return (text or "").replace("\n", " / ")


def one_line(text: str) -> str:
    """压成一行：写进脚本注释和用例文本的内容不能带换行（换行会截断注释，后面的内容就成了代码）。"""
    return " ".join((text or "").split())


def is_dynamic(label: str) -> bool:
    """金额、时间、ID 这类每次都会变的文字，不适合当选择器或断言。"""
    return bool(label) and bool(_DYNAMIC.search(label))


def area(e: Element) -> int:
    l, t, r, b = e.bounds
    return max(0, r - l) * max(0, b - t)


BLOCKED_WARN = ("App 的调试面板遮罩（全屏的 Close）挡住了控件树，控件树还是上一页的，和画面对不上；"
                "这一步只能按坐标。先在 App 里关掉调试面板再录，才能按描述认控件")


def tree_blocked(elements: list[Element], screen: tuple[int, int]) -> bool:
    """语音调试面板的全屏 Close 遮罩：它在时 Flutter 的控件树不更新，按树认控件会认成上一页的。"""
    w, h = screen
    return any(norm(e.description).strip() == "Close" and e.bounds[0] <= 0 and e.bounds[1] <= 0
               and e.bounds[2] >= w * 0.95 and e.bounds[3] >= h * 0.95 for e in elements)


def pick_element(elements: list[Element], x: int, y: int, screen: tuple[int, int]) -> Element | None:
    """点 (x, y) 处被点中的控件：带任意标签（控件 ID、描述、文字、提示文字）的最小控件；都没有才取可点击的最小控件。
    先认「点中的是哪个控件」，再由 tap_step 按 ID → 描述 → 文字 → 提示文字选定位方式，
    这样外层容器有 ID 时，不会跳过里面真正被点的按钮。"""
    limit = screen[0] * screen[1] * MAX_AREA_RATIO
    hit = [e for e in elements if not e.in_status_bar and 0 < area(e) <= limit
           and e.bounds[0] <= x <= e.bounds[2] and e.bounds[1] <= y <= e.bounds[3]]
    for key in (lambda e: bool(e.resource_id or e.description or e.text or e.hint), lambda e: e.clickable):
        pool = [e for e in hit if key(e)]
        if pool:
            return min(pool, key=area)
    return None


def prev_label(elements: list[Element], target: Element) -> str:
    """控件树里排在目标前面、最近的一个有 content-desc 的控件（输入框用它定位）。"""
    idx = next((i for i, e in enumerate(elements) if e is target or e.index == target.index and e.bounds == target.bounds), None)
    if idx is None:
        return ""
    return next((norm(e.description) for e in reversed(elements[:idx]) if e.description), "")


@dataclass
class Step:
    kind: str                 # tap / input / swipe / back / assert
    code: str                 # 脚本里的一行
    text: str                 # 用例步骤里的一句话（kind=assert 时是预期）
    level: str = "desc"       # id / desc / text / hint / rel（按附近控件的相对位置）/ coord（坐标）/ n/a
    warns: list[str] = field(default_factory=list)
    meta: dict = field(default_factory=dict)   # 执行时要用、但不进脚本的信息（比如输入框前面的文字）

    def to_dict(self) -> dict:
        return {"kind": self.kind, "code": self.code, "text": self.text, "level": self.level, "warns": self.warns,
                "suggest": self.meta.get("suggest"), "convertible": self.kind == "tap" and self.level in ("coord", "rel")}


def rx(x: int, screen: tuple[int, int]) -> float:
    """横坐标换成屏宽的比例（脚本里不写像素坐标：换台分辨率不同的手机就不对了）。"""
    return round(x / screen[0], 4)


def ry(y: int, screen: tuple[int, int]) -> float:
    return round(y / screen[1], 4)


def q(s: str) -> str:
    """生成合法的 Python 字符串字面量。"""
    return json.dumps(s, ensure_ascii=False)


ANCHOR_RADIUS = 0.35   # 锚点离点击位置最远多少（屏宽的比例）：太远的控件和这个图标不一定一起动


def _anchor_kinds(e: Element) -> list[tuple[str, str]]:
    """一个控件能当锚点的找法，按 ID → 描述 → 文字 → 提示文字。"""
    out = []
    if e.resource_id:
        out.append(("id", e.resource_id))
    if e.description:
        out.append(("desc", norm(e.description).strip()))
    if e.text:
        out.append(("text", norm(e.text).strip()))
    if e.hint:
        out.append(("hint", norm(e.hint).strip()))
    return out


def find_anchor(elements: list[Element], x: int, y: int, screen: tuple[int, int], package: str = ""):
    """离 (x, y) 最近、页面上唯一、文字不会变的带标签控件；返回 (找法, 值, 控件)，找不到返回 None。
    package 给了就只在同一个应用里找：系统栏、输入法的控件和 App 里的图标不会一起动，不能当锚点。"""
    w = screen[0]
    limit = screen[0] * screen[1] * MAX_AREA_RATIO
    counts: dict[tuple[str, str], int] = {}
    for e in elements:
        for k in _anchor_kinds(e):
            counts[k] = counts.get(k, 0) + 1
    best = None
    for e in elements:
        if e.in_status_bar or area(e) > limit or (package and e.package != package):
            continue
        for by, value in _anchor_kinds(e):
            if counts[(by, value)] != 1 or (by != "id" and is_dynamic(value)) or len(value) > 60:
                continue
            cx, cy = e.center
            d = ((cx - x) ** 2 + (cy - y) ** 2) ** 0.5
            if d <= ANCHOR_RADIUS * w and (best is None or d < best[0]):
                best = (d, by, value, e)
            break   # 同一个控件只用它最好的那种找法
    return None if best is None else best[1:]


def looks_like_back(x: int, y: int, screen: tuple[int, int]) -> bool:
    """左上角的无标签点击，多半是页面的返回箭头「<」。"""
    return x <= screen[0] * 0.2 and y <= screen[1] * 0.15


def back_from(step: Step) -> Step:
    """把一条点击改成系统返回键（用户确认过这是返回箭头）。"""
    b = back_step()
    b.text = f"按返回键（录制时是{step.text}，已改用返回键）"
    return b


def tap_step(elements: list[Element], x: int, y: int, screen: tuple[int, int]) -> Step:
    if tree_blocked(elements, screen):
        return Step("tap", f"ui.tap_ratio({rx(x, screen)}, {ry(y, screen)})  # 录制时控件树被调试遮罩挡住，按屏幕比例", f"点击屏幕位置 ({x}, {y})", "coord", [BLOCKED_WARN])
    el = pick_element(elements, x, y, screen)
    offset = ""
    if el is not None and (x, y) != el.center:
        left, top, right, bottom = el.bounds
        offset = f", offset=({round((x - left) / (right - left), 4)}, {round((y - top) / (bottom - top), 4)})"
    if el is not None and el.resource_id:
        rid = el.resource_id
        warns = []
        if sum(1 for e in elements if e.resource_id == rid) > 1:
            warns.append(f"页面上有多个控件 ID「{rid}」（常见于列表项），回放时点的是第一个")
        name = norm(el.text) or rid.split("/")[-1]
        return Step("tap", f"ui.tap_id({q(rid)}{offset})", f"点击「{name}」（控件 ID {rid}）", "id", warns)
    if el is not None and el.description:
        label = norm(el.description)
        warns = []
        if is_dynamic(label):
            warns.append(f"「{label}」像是会变的内容（金额、时间、ID），换一次数据脚本就找不到了")
        if sum(1 for e in elements if norm(e.description) == label) > 1:
            warns.append(f"页面上有多个「{label}」，回放时点的是第一个")
        return Step("tap", f"ui.tap({q(label)}{offset})", f"点击「{label}」", "desc", warns)
    if el is not None and el.text:
        t = norm(el.text)
        warns = []
        if is_dynamic(t):
            warns.append(f"「{t}」像是会变的内容（金额、时间、ID），换一次数据脚本就找不到了")
        if sum(1 for e in elements if norm(e.text) == t) > 1:
            warns.append(f"页面上有多个文字「{t}」，回放时点的是第一个")
        return Step("tap", f"ui.tap_text({q(t)}{offset})", f"点击「{one_line(t)}」", "text", warns)
    if el is not None and el.hint:
        h = one_line(el.hint)
        return Step("tap", f"ui.tap_hint({q(h)}{offset})", f"点击「{h}」输入框", "hint", [])
    suggest = {"suggest": "back"} if looks_like_back(x, y, screen) else {}
    anchor = find_anchor(elements, x, y, screen, el.package if el is not None else "")
    if anchor is not None:
        by, value, a = anchor
        dx, dy = round((x - a.center[0]) / screen[0], 4), round((y - a.center[1]) / screen[0], 4)
        by_arg = "" if by == "desc" else f", by={q(by)}"
        name = value if by != "id" else (norm(a.description) or norm(a.text) or value.split("/")[-1])
        return Step("tap", f"ui.tap_near({q(value)}, {dx}, {dy}{by_arg})",
                    f"点击「{one_line(name)}」{_side(x - a.center[0], y - a.center[1])}的图标", "rel",
                    ["没有标签，按附近控件的相对位置定位；附近控件改了位置或文案时会点偏"], suggest)
    return Step("tap", f"ui.tap_ratio({rx(x, screen)}, {ry(y, screen)})  # 没有标签，附近也没有可当锚点的控件，按屏幕比例", f"点击屏幕位置 ({x}, {y})",
                "coord", ["没有标签，附近也没有可当锚点的控件，只能按坐标，换机型可能点偏。要稳定，需要研发给这个控件加语义标签或 ID"], suggest)


def _side(dx: int, dy: int) -> str:
    if abs(dx) >= abs(dy):
        return "右侧" if dx > 0 else "左侧"
    return "下方" if dy > 0 else "上方"


def input_step(elements: list[Element], x: int, y: int, text: str, screen: tuple[int, int]) -> Step:
    """输入框定位：提示文字（hint）最稳；没有就用前面最近的描述；都没有才按坐标聚焦。"""
    if _SECRET.search(text) or any(credential_field(e) and e.bounds[0] <= x < e.bounds[2]
                                   and e.bounds[1] <= y < e.bounds[3] for e in elements):
        raise ValueError("凭证输入框请使用「输入账号」或「输入密码」模式，只记录占位符")
    blocked = tree_blocked(elements, screen)
    el = None if blocked else pick_element(elements, x, y, screen)
    if el is not None and el.hint:
        h = one_line(el.hint)
        return Step("input", f"ui.type_hint({q(h)}, {q(text)})", f"在「{h}」输入框输入「{text}」", "hint", [], {"hint": h})
    prev = prev_label(elements, el) if el is not None else ""
    warns = [BLOCKED_WARN] if blocked else [] if prev else ["找不到输入框的提示文字或前面的文字，只能按坐标聚焦"]
    where = f"「{prev}」下方的输入框" if prev else f"位置 ({x}, {y}) 的输入框"
    code = f"ui.type_after({q(prev)}, {q(text)})" if prev else f"ui.type_at({rx(x, screen)}, {ry(y, screen)}, {q(text)})  # 输入框没有标签，按屏幕比例"
    return Step("input", code, f"在{where}输入「{text}」", "desc" if prev else "coord", warns, {"prev": prev})


SECRET_NAMES = {"username": "账号", "password": "密码"}


def secret_step(elements: list[Element], x: int, y: int, which: str, screen: tuple[int, int]) -> Step:
    """输入账号 / 密码：脚本里只写占位符 {{account.xxx}}，执行时由节点注入。录制工具不接触真实值，
    录制时只帮人聚焦输入框，真实账号密码由人在手机上自己输入。"""
    if which not in SECRET_NAMES:
        raise ValueError("只能是账号或密码")
    placeholder = "{{account.%s}}" % which
    name = SECRET_NAMES[which]
    blocked = tree_blocked(elements, screen)
    el = None if blocked else pick_element(elements, x, y, screen)
    if el is not None and el.hint:
        h = one_line(el.hint)
        return Step("input", f"ui.type_hint({q(h)}, {q(placeholder)})", f"在「{h}」输入框输入{name} {placeholder}",
                    "hint", [], {"secret": which})
    prev = prev_label(elements, el) if el is not None else ""
    warns = [BLOCKED_WARN] if blocked else [] if prev else ["找不到输入框的提示文字或前面的文字，只能按坐标聚焦"]
    where = f"「{prev}」下方的输入框" if prev else f"位置 ({x}, {y}) 的输入框"
    code = (f"ui.type_after({q(prev)}, {q(placeholder)})" if prev
            else f"ui.type_at({rx(x, screen)}, {ry(y, screen)}, {q(placeholder)})  # 输入框没有标签，按屏幕比例")
    return Step("input", code, f"在{where}输入{name} {placeholder}", "desc" if prev else "coord", warns, {"secret": which})


def swipe_step(direction: str) -> Step:
    names = {"up": "向上", "down": "向下", "left": "向左", "right": "向右"}
    if direction not in names:
        raise ValueError("方向只能是 up / down / left / right")
    return Step("swipe", f"ui.swipe({q(direction)})", f"{names[direction]}滑动页面", "n/a")


def drag_swipe_step(x1: int, y1: int, x2: int, y2: int) -> Step:
    """画面上拖动 = 手指在手机上滑动：按主要方向记成整页滑动（换机型也通用，不依赖具体坐标）。"""
    dx, dy = x2 - x1, y2 - y1
    if max(abs(dx), abs(dy)) < 20:
        raise ValueError("拖动距离太短，当作点击请直接点")
    direction = ("left" if dx < 0 else "right") if abs(dx) > abs(dy) else ("up" if dy < 0 else "down")
    return swipe_step(direction)


def back_step() -> Step:
    return Step("back", "ui.back()", "按返回键", "n/a")


def assert_step(text: str) -> Step:
    label = norm(text).strip()
    if not label:
        raise ValueError("断言文字不能为空")
    warns = [f"「{label}」像是会变的内容，断言可能时过时不过"] if is_dynamic(label) else []
    # 先等页面加载出来，再写显式 assert：平台的静态校验（规则 8）只认 assert 语句，wait_text 抛的异常不算
    code = f"ui.wait_text({q(label)}, timeout=10)\n    assert ui.has({q(label)}), {q('页面没有出现「' + label + '」')}"
    return Step("assert", code, f"页面出现「{label}」", "n/a", warns)


def slug(code: str) -> str:
    return re.sub(r"[^a-z0-9]+", "_", code.lower()).strip("_") or "rec"


def render_script(code: str, title: str, steps: list[Step]) -> str:
    """生成 pytest 脚本；写法对齐平台生成的脚本（`@pytest.mark.case`、`ui` 夹具、只用 `Ui` 的方法）。"""
    lines = ["import pytest", "", "", f"@pytest.mark.case({q(code)})", f"def test_{slug(code)}(ui):",
             f"    # {one_line(title)}（录制生成。起始状态由试跑决定；脚本里没有凭证，账号密码只写占位符）"]
    n = 0
    for s in steps:
        if s.kind == "assert":
            lines.append(f"    # 预期：{one_line(s.text)}")
        else:
            n += 1
            lines.append(f"    # 步骤 {n}：{one_line(s.text)}")
        lines.append(f"    {s.code}")
    if not steps:
        lines.append("    pass")
    return "\n".join(lines) + "\n"


def render_case(code: str, title: str, preconditions: list[str], steps: list[Step]) -> dict:
    """用例文本：字段同下发给节点的 CaseSpec。步骤来自录制动作，预期来自断言。"""
    return {
        "code": code,
        "title": one_line(title),
        "preconditions": [one_line(p) for p in preconditions],
        "steps": [one_line(s.text) for s in steps if s.kind != "assert"],
        "expected": [{"idx": i + 1, "text": one_line(s.text)} for i, s in enumerate(x for x in steps if x.kind == "assert")],
        "data": {},
    }


def summary(steps: list[Step]) -> dict:
    """识别质量统计：这次试验最关心的数字。"""
    acts = [s for s in steps if s.level != "n/a"]
    return {"total": len(steps), "by_desc": sum(1 for s in acts if s.level == "desc"),
            "by_id": sum(1 for s in acts if s.level == "id"), "by_text": sum(1 for s in acts if s.level in ("text", "hint")),
            "by_rel": sum(1 for s in acts if s.level == "rel"), "by_coord": sum(1 for s in acts if s.level == "coord")}
