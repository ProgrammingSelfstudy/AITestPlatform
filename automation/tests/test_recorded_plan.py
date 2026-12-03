"""录制器与执行节点共享的只读脚本格式。使用假设备验证完整解析先于操作。"""
from unittest.mock import Mock

import pytest

from hafa_automation.recorder import core
from hafa_automation.recorder.plan import parse_script, run_actions


def _script(body):
    return f'import pytest\n@pytest.mark.case("TC-REC")\ndef test_login(ui):\n    {body}\n'


def test_录制与旧脚本都能在受限入口执行():
    src = core.render_script("TC-REC", "录制", [core.swipe_step("up"), core.assert_step("完成")])
    ui = Mock()
    ui.has.return_value = True
    run_actions(ui, parse_script(src, "TC-REC"))
    ui.swipe.assert_called_once_with("up")
    ui.wait_text.assert_called_once_with("完成", timeout=10)
    ui.has.assert_called_once_with("完成")
    run_actions(ui, parse_script(_script('ui.tap("设置", xy=(640, 220))'), "TC-REC"))
    ui.tap.assert_called_once_with("设置", xy=(640, 220))
    ui.has.return_value = False
    with pytest.raises(AssertionError, match="页面没有出现"):
        run_actions(ui, parse_script(src))


@pytest.mark.parametrize("line", [
    "import math", "ui.elements()", "ui.wait(1 + 2)", 'ui.tap("设置", offset=(2, 0))',
    'ui.back(wait="0")', 'ui.swipe("sideways")', 'assert True',
])
def test_整份录制解析失败时不执行之前的步骤(line):
    ui = Mock()
    with pytest.raises(ValueError):
        run_actions(ui, parse_script(_script(f"ui.back()\n    {line}")))
    assert not ui.mock_calls


def test_只接受一个与领取编号相符的标记用例():
    src = _script("ui.back()")
    for invalid in [src.replace("TC-REC", "TC-OTHER"), src.replace("@pytest.mark.case", "@pytest.mark.skip\n@pytest.mark.case"),
                    src + "\ndef test_another(ui):\n    ui.back()\n"]:
        with pytest.raises(ValueError):
            parse_script(invalid, "TC-REC")
