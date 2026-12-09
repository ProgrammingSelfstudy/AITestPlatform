"""将录制脚本读成 UI 指令。共享源码只作为数据，所有动作都由本机的 Ui 执行。"""
import ast
import inspect
import math
import re
from dataclasses import dataclass

from ..runtime import Ui


_ACTIONS = frozenset({
    "tap", "tap_id", "tap_text", "tap_hint", "tap_xy", "tap_ratio", "tap_near",
    "type_hint", "type_after", "type_at", "back", "swipe", "drag",
    "wait", "wait_text", "wait_gone", "restart_app", "close_popups", "dismiss_debug_overlay",
})


@dataclass(frozen=True)
class Action:
    name: str
    args: tuple
    kwargs: dict
    assertion: str | None


def _invalid(node: ast.AST, reason: str) -> ValueError:
    return ValueError(f"录制脚本第 {getattr(node, 'lineno', 1)} 行：{reason}")


def _literal(node: ast.expr):
    if isinstance(node, ast.Constant) and type(node.value) in (str, bool, int, float):
        if type(node.value) is float and not math.isfinite(node.value):
            raise _invalid(node, "数值必须有限")
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub) and isinstance(node.operand, ast.Constant):
        value = _literal(node.operand)
        if type(value) in (float, int):
            return -value
    if isinstance(node, ast.Tuple) and len(node.elts) == 2:
        pair = tuple(_literal(n) for n in node.elts)
        if all(type(n) in (float, int) for n in pair):
            return pair
    raise _invalid(node, "参数只能是文字、数字、布尔值或一对坐标")


def _valid_argument(key, value, annotation) -> bool:
    number = type(value) in (int, float)
    if key == "offset":
        return isinstance(value, tuple) and all(0 <= n <= 1 for n in value)
    if key == "xy":
        return isinstance(value, tuple) and all(type(n) is int for n in value)
    if key == "by":
        return value in ("desc", "id", "text", "hint")
    if key == "direction":
        return value in ("up", "down", "left", "right")
    if key in ("rx", "ry"):
        return number and 0 <= value <= 1
    if key in ("wait", "seconds", "timeout", "duration"):
        return number and value >= 0
    if annotation is float:
        return number
    return type(value) is annotation


def _action(stmt: ast.stmt) -> Action:
    assertion = None
    if isinstance(stmt, ast.Assert):
        expr = stmt.test
        if stmt.msg is not None and not (isinstance(stmt.msg, ast.Constant) and isinstance(stmt.msg.value, str)):
            raise _invalid(stmt, "断言说明必须是文字")
        assertion = stmt.msg.value if stmt.msg else "页面文字断言失败"
        allowed = {"has"}
    elif isinstance(stmt, ast.Expr):
        expr = stmt.value
        allowed = _ACTIONS
    else:
        raise _invalid(stmt, "只支持 UI 动作和页面文字断言")
    if not (isinstance(expr, ast.Call) and isinstance(expr.func, ast.Attribute)
            and isinstance(expr.func.value, ast.Name) and expr.func.value.id == "ui" and expr.func.attr in allowed):
        raise _invalid(stmt, "不支持此指令，请使用录制器的 UI 动作或 assert ui.has(...)")
    name = expr.func.attr
    args = tuple(_literal(arg) for arg in expr.args)
    kwargs = {}
    for kw in expr.keywords:
        if kw.arg is None or kw.arg in kwargs:
            raise _invalid(stmt, "不支持展开或重复的参数")
        kwargs[kw.arg] = _literal(kw.value)
    try:
        signature = inspect.signature(getattr(Ui, name), eval_str=True)
        bound = signature.bind(None, *args, **kwargs)
    except TypeError as err:
        raise _invalid(stmt, f"ui.{name} 的参数不正确") from err
    for key, value in bound.arguments.items():
        if key != "self" and not _valid_argument(key, value, signature.parameters[key].annotation):
            raise _invalid(stmt, f"ui.{name} 的参数 {key} 类型或取值不正确")
    return Action(name, args, kwargs, assertion)


def parse_script(source: str, case_code: str | None = None) -> list[Action]:
    """先验证整份录制（包括唯一的用例标记），全部成功后才允许执行第一步。"""
    module = ast.parse(source)
    if len(module.body) != 2:
        raise ValueError("录制脚本应包含 import pytest 和一个录制用例")
    imp, fn = module.body
    if not (isinstance(imp, ast.Import) and len(imp.names) == 1 and imp.names[0].name == "pytest"
            and imp.names[0].asname is None and isinstance(fn, ast.FunctionDef) and fn.name.startswith("test_")):
        raise ValueError("录制脚本应包含 import pytest 和一个 test_ 函数")
    args = fn.args
    if not (len(args.args) == 1 and args.args[0].arg == "ui" and args.args[0].annotation is None
            and not (args.posonlyargs or args.defaults or args.vararg or args.kwonlyargs or args.kwarg
                     or fn.returns or fn.type_params)):
        raise _invalid(fn, "录制用例只接受 ui 夹具")
    if len(fn.decorator_list) != 1:
        raise _invalid(fn, "录制用例需要一个 @pytest.mark.case 标记")
    marker = fn.decorator_list[0]
    if not (isinstance(marker, ast.Call) and ast.unparse(marker.func) == "pytest.mark.case"
            and len(marker.args) == 1 and not marker.keywords and isinstance(marker.args[0], ast.Constant)):
        raise _invalid(marker, "需要 @pytest.mark.case 标记及文字编号")
    code = marker.args[0].value
    if not (isinstance(code, str) and re.fullmatch(r"TC-[A-Za-z0-9][A-Za-z0-9-]{0,63}", code)
            and (case_code is None or code == case_code)):
        raise _invalid(marker, "用例标记与录制编号不符")
    return [_action(stmt) for stmt in fn.body]


def run_actions(ui: Ui, actions: list[Action]) -> None:
    for action in actions:
        result = getattr(ui, action.name)(*action.args, **action.kwargs)
        if action.assertion is not None and not result:
            raise AssertionError(action.assertion)
