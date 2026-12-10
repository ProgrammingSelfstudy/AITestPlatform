"""网页用例的前置准备和收尾（目前只支持 iOS 模拟器的 Safari）。

AI 执行网页用例时节点也调这里（`crates/node/src/real.rs` 的 setup_web），前置准备只有这一份：
关掉 Safari → 打开测试链接 → 模拟器只留英文键盘 → 已登录就走公共退出登录流程 → 切到测试环境。
每条用例都先回到「未登录、测试环境」。要求账号的用例接着由这里的 `login()` 登录好再交给脚本，
脚本只写用例本身的步骤；**网页登录流程只有这一份**（AI 执行和回归脚本都调它），登录页改版只改这里。
登录类用例（起始状态 logged_out）不登录，账号由脚本自己用 {{account.xxx}} 占位符输入。

只在测试环境里测：确认不了在测试环境就报失败，绝不在正式环境继续。
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import time
from pathlib import Path

from . import ui
from .device.ios_sim import SWITCH_TO_DEBUG, SWITCH_TO_RELEASE, IosSimDevice, simctl

EN_KEYBOARD = "en_US@sw=QWERTY;hw=Automatic"


def ensure_english_keyboard(udid: str) -> None:
    """中文系统默认拼音输入法会把「.」换成「。」，邮箱、网址就输错了。只改键盘列表，不动系统语言。"""
    try:
        current = simctl("spawn", udid, "defaults", "read", "-g", "AppleKeyboards")
    except (RuntimeError, subprocess.TimeoutExpired):
        current = ""
    first = current.split('"')[1] if current.count('"') >= 2 else ""
    if first == EN_KEYBOARD and "Pinyin" not in current:
        return
    simctl("spawn", udid, "defaults", "write", "-g", "AppleKeyboards", "-array", EN_KEYBOARD, "emoji@sw=Emoji")


def ensure_test_env(dev: IosSimDevice, attempts: int = 3) -> bool:
    """登录页上写「Switch to release environment」说明已在测试环境；写「切到 debug」就点它切过去。"""
    for _ in range(attempts):
        labels = {e.description for e in dev.elements()}
        if SWITCH_TO_RELEASE in labels:
            return True
        if SWITCH_TO_DEBUG in labels:
            dev.click_label(SWITCH_TO_DEBUG)
            time.sleep(8)   # 切换后页面重新加载
        else:
            time.sleep(3)
    return False


_WELCOME = "Welcome to Hafa"


def setup(step) -> None:
    """step(msg, ok) 是 setup_env 的步骤上报：ok 为假时它会报错退出。

    打开链接后看页面：已登录就用公共的退出登录流程（`setup_env.logout`，和 App 同一份）退出，
    回到欢迎页再确认测试环境。页面认不出来（没加载完、停在奇怪的页）才清网页数据兜底。"""
    from . import setup_env

    dev = ui.dev
    if not isinstance(dev, IosSimDevice):
        step("网页脚本目前只支持 iOS 模拟器（安卓浏览器的登录状态还没法清理）", False)
    dev.stop_app(ui.PKG)
    dev.open_url(ui.APP_URL, wait=5)
    step("已用 Safari 打开测试链接")
    ensure_english_keyboard(dev.udid)
    # 第一次连 Appium 建会话就要十几二十秒，等得太短会把正常的页面当成「认不出来」
    ui.wait_for_any((_WELCOME, setup_env.tab("Mine")) + _HOME_MARKS, 45)
    if ui.find(setup_env.tab("Mine"), exact=True):
        _log_out(step)
    elif not ui.find(_WELCOME, exact=True):
        try:
            dev.reset_web_state()
            step("页面认不出来，已清掉网页数据重新加载")
        except RuntimeError as e:
            # 页面还没加载好时 Safari 不让脚本碰存储（SecurityError），改成重新打开链接再认一次
            dev.open_url(ui.APP_URL, wait=5)
            step(f"页面认不出来，清网页数据失败（{str(e)[-120:]}），已重新打开测试链接")
        ui.wait_for_any((_WELCOME, setup_env.tab("Mine")) + _HOME_MARKS, 30)
        if ui.find(setup_env.tab("Mine"), exact=True):
            _log_out(step)
    step("停在欢迎页", ui.wait_for(_WELCOME, 15))
    step("页面处于测试环境", ensure_test_env(dev))


def _log_out(step) -> None:
    """已登录：先用脚本库的公共退出登录脚本，没有就用手写流程。公共脚本失败（多半是网页改版）不直接报错，
    改为清网页数据退出：不然旧脚本一失效，连修它的新版本都没法自检（准备环境这步就过不去）。"""
    from . import setup_env

    step("页面已登录，先退出登录")
    outcome = run_shared("logout", step, fallback_ok=True)
    if outcome is None:
        setup_env.logout()
    elif outcome is False:
        ui.dev.reset_web_state()
        step("已清掉网页数据退出登录（公共退出登录脚本没跑通）")
        ui.wait_for_any((_WELCOME,) + _HOME_MARKS, 30)


def teardown(step) -> None:
    dev = ui.dev
    dev.stop_app(ui.PKG)
    step("已关闭 Safari")


def shared_label(kind: str) -> str | None:
    """节点放好的公共流程脚本（脚本库里已获准的登录 / 退出登录脚本）；没有返回 None，调用方用手写流程兜底。"""
    root = os.environ.get("HAFA_SHARED_DIR")
    if not root or not (Path(root) / kind / "generated").is_dir():
        return None
    label = Path(root) / kind / "LABEL"
    return label.read_text(encoding="utf-8").strip() if label.is_file() else kind


def run_shared(kind: str, step, creds: dict | None = None, account_id: str | None = None, timeout: int = 300,
               fallback_ok: bool = False) -> bool | None:
    """跑脚本库里的公共流程脚本（kind 是 login / logout）。

    没有获准的脚本：fallback_ok 时返回 None，否则返回 False（老调用方按「没跑」处理）。
    跑通返回 True。脚本失败：默认直接报步骤失败（退出）；fallback_ok 时如实记一笔并返回 False，由调用方兜底。

    在单独的 pytest 进程里跑，插件处于「公共流程」模式（不做 setup / teardown）；凭证只经 stdin 交过去。"""
    label = shared_label(kind)
    if label is None:
        return None if fallback_ok else False
    name = {"login": "登录", "logout": "退出登录"}[kind]
    root = Path(os.environ["HAFA_SHARED_DIR"]) / kind
    env = {k: v for k, v in os.environ.items() if k != "HAFA_ARTIFACT_DIR"}
    env.update(HAFA_SHARED_STEP="1", PYTEST_DISABLE_PLUGIN_AUTOLOAD="1", PYTHONPATH=str(Path(__file__).resolve().parents[1]))
    env.pop("HAFA_ACCOUNT_ID", None)
    if creds is not None and account_id:
        env["HAFA_ACCOUNT_ID"] = account_id
    # 子进程会新建自己的 Appium 会话，并把同一台模拟器上的旧会话删掉；这边先关掉自己的，
    # 跑完下次操作时重新建（附着方式建会话不会重启 Safari，页面状态不受影响）
    close = getattr(ui.dev, "close", None)
    if callable(close):
        close()
    try:
        done = subprocess.run(
            [sys.executable, "-m", "pytest", "-p", "hafa_automation.pytest_plugin", "-p", "no:cacheprovider", "-q", "--strict-markers", "generated"],
            cwd=root, env=env, input=json.dumps(creds) if creds is not None and account_id else "", capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        step(f"公共{name}脚本（{label}）超过 {timeout} 秒没跑完" + ("，改用兜底" if fallback_ok else ""), fallback_ok)
        return False if fallback_ok else True
    # 上报文字由 setup_env 的 emit 把凭证换成占位符
    tail = (done.stdout + done.stderr).strip()[-1200:]
    ok = done.returncode == 0
    if not ok and fallback_ok:
        step(f"用脚本库的公共{name}脚本（{label}）失败，退出码 {done.returncode}，改用兜底：\n{tail}")
        return False
    step(f"用脚本库的公共{name}脚本（{label}）" + ("完成" if ok else f"失败，退出码 {done.returncode}：\n{tail}"), ok)
    return True


# 登录后可能弹出的东西：Safari 问要不要存密码、App 的每日签到弹窗
_AFTER_LOGIN_DISMISS = ("以后", "Not Now", "Close sign-in")
_HOME_MARKS = ("Recommend", "Mine")


def login(step, creds: dict) -> None:
    """在测试环境的欢迎页用邮箱登录 creds 里的账号，停在首页。

    凭证只用来输入，不出现在任何上报文字里。每一步都检查页面，没到就报失败（不在半路继续猜）。"""
    dev = ui.dev
    if ui.find("Later", exact=True):
        ui.tap_text("Later", exact=True, wait=1)
    step("欢迎页上有「Email Login」", ui.wait_for("Email Login", 10))
    ui.tap_text("Email Login", exact=True, wait=2)
    # 新会话第一次点登录会弹服务条款，出来得可能比较晚：等条款或登录页任意一个出现
    ui.wait_for_any(("I agree", "Enter your email"), 10)
    if ui.find("I agree", exact=True):
        ui.tap_text("I agree", exact=True, wait=2)
    step("进入邮箱登录页", ui.wait_for("Enter your email", 8))
    for hint, key in (("Enter your email", "username"), ("Password", "password")):
        field = ui.find(hint, exact=True)
        step(f"找到「{hint}」输入框", field is not None)
        dev.tap_input(field)
        time.sleep(1)
        dev.input_text(str(creds[key]))
        time.sleep(0.5)
    ui.tap_text("Login", exact=True, wait=3)
    # 登录有加载圈；弹窗可能一个接一个出来，最多处理 3 轮
    for _ in range(3):
        ui.wait_for_any(_HOME_MARKS + _AFTER_LOGIN_DISMISS, 10)
        hit = next((t for t in _AFTER_LOGIN_DISMISS if ui.find(t, exact=True)), None)
        if hit is None:
            break
        ui.tap_text(hit, exact=True, wait=2)
    step("登录成功，进入首页", ui.wait_for_any(_HOME_MARKS, 10))
