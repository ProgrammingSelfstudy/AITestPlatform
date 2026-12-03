"""节点放入独立 pytest 目录的固定入口。平台传来的录制文件只作为数据读取。"""
import os
from pathlib import Path

import pytest

from hafa_automation.recorder.plan import parse_script, run_actions


CASE = os.environ["HAFA_TRIAL_CASE"]
ACTIONS = parse_script(Path("recording.txt").read_text(encoding="utf-8"), CASE)


@pytest.mark.case(CASE)
def test_recorded_case(ui):
    run_actions(ui, ACTIONS)
