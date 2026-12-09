"""用法：
    python -m hafa_automation.recorder                       # 起录制服务，到平台「录制测试」页面里选手机录
    python -m hafa_automation.recorder replay 录制目录/test_xxx.py [--serial 15064060]   # 命令行回放
"""
from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path


def _env(serial: str) -> None:
    os.environ["HAFA_SERIAL"] = serial
    os.environ.setdefault("HAFA_APP_PACKAGE", "com.hafa.pikka")
    os.environ.setdefault("HAFA_APP_ACTIVITY", "com.hafa.pikka.MainActivity")
    os.environ.setdefault("HAFA_BOTTOM_SHIFT", "0")


def replay_file(script: Path, ui) -> tuple[bool, str]:
    """回放：不走 pytest 插件（不登录、不开房），直接用 Ui 在手机上按录制的步骤执行，从当前页面开始。"""
    from .plan import parse_script, run_actions

    try:
        run_actions(ui, parse_script(script.read_text(encoding="utf-8")))
    except AssertionError as e:
        return False, f"回放失败：{e}"
    except Exception as e:  # noqa: BLE001  设备命令失败等：原始错误给人看
        return False, f"回放出错：{type(e).__name__}: {e}"
    return True, "回放通过"


def replay(script: Path, serial: str) -> int:
    from ..runtime import Ui

    ok, message = replay_file(script, Ui(serial))
    print(message)
    return 0 if ok else 1


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="hafa_automation.recorder")
    ap.add_argument("action", nargs="?", default="serve", choices=["serve", "replay"])
    ap.add_argument("script", nargs="?", help="replay 用：要回放的脚本")
    ap.add_argument("--serial", help="replay 用：不写就自动找（恰好一台在线手机时用它）")
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--allow-origin", action="append", help="允许调用录制服务的平台前端地址，可重复；默认 http://localhost:5273 和 http://127.0.0.1:5273")
    ap.add_argument("--out", default=str(Path(__file__).resolve().parents[2] / "recordings"))
    a = ap.parse_args(argv)
    from .devices import list_devices, pick_device

    if a.action == "replay":
        if not a.script:
            ap.error("replay 需要脚本路径")
        try:
            dev = pick_device(list_devices(), a.serial)
        except RuntimeError as e:
            print(e, file=sys.stderr)
            return 2
        print(f"找到设备 {dev['serial']}（{dev['model']}）", flush=True)
        _env(dev["serial"])
        return replay(Path(a.script), dev["serial"])
    # 服务启动时还没选手机：设备配置模块要求有个序列号才能导入，先放占位，真正用的是页面里选的那台
    _env("recorder-daemon")
    from ..runtime import Ui
    from .server import DEFAULT_ORIGINS, Daemon, serve

    daemon = Daemon(Path(a.out), lambda serial: Ui(serial), list_devices)
    serve(daemon, a.port, tuple(a.allow_origin or DEFAULT_ORIGINS))
    return 0


if __name__ == "__main__":
    sys.exit(main())
