"""网页公共登录流程：按页面一步步走，凭证只用来输入、不进上报文字（不连模拟器）。"""
import pytest

from hafa_automation import web_setup

USER, PASSWORD = "tester@example.com", "s3cret-pass"


class FakePage:
    """模拟 Hafa 网页登录：欢迎页 → 协议弹窗 → 邮箱登录页 → Safari 存密码提示 → 签到弹窗 → 首页。"""

    def __init__(self, login_ok=True):
        self.page = "welcome"
        self.login_ok = login_ok
        self.focused = None
        self.typed = {}

    def labels(self):
        return {
            "welcome": ["Welcome to Hafa", "Email Login"],
            "agree": ["Email Login", "I agree"],
            "form": ["Email Login", "Enter your email", "Password", "Login"],
            "save_password": ["存储密码", "以后"],
            "sign_in": ["Recommend", "Close sign-in"],
            "home": ["Recommend", "Mine"],
        }[self.page]

    def find(self, text, exact=False):
        return text if text in self.labels() else None

    def tap_text(self, text, exact=False, wait=0):
        assert text in self.labels(), f"{self.page} 上没有 {text}"
        nxt = {("welcome", "Email Login"): "agree", ("agree", "I agree"): "form",
               ("form", "Login"): "save_password" if self.login_ok else "form",
               ("save_password", "以后"): "sign_in", ("sign_in", "Close sign-in"): "home"}
        self.page = nxt.get((self.page, text), self.page)

    def wait_for(self, text, timeout=0):
        return text in self.labels()

    def wait_for_any(self, texts, timeout=0):
        return any(t in self.labels() for t in texts)

    # 设备
    def tap_input(self, field):
        self.focused = field

    def input_text(self, text, clear=True):
        self.typed[self.focused] = text


@pytest.fixture
def page(monkeypatch):
    fake = FakePage()
    for name in ("find", "tap_text", "wait_for", "wait_for_any"):
        monkeypatch.setattr(web_setup.ui, name, getattr(fake, name))
    monkeypatch.setattr(web_setup.ui, "dev", fake)
    monkeypatch.setattr(web_setup.time, "sleep", lambda _: None)
    return fake


def steps_into(log):
    def step(msg, ok=True):
        log.append((msg, ok))
        if not ok:
            raise SystemExit(4)
    return step


def test_登录走完整个流程_弹窗都关掉_停在首页(page):
    log = []
    web_setup.login(steps_into(log), {"username": USER, "password": PASSWORD})
    assert page.page == "home"
    assert page.typed == {"Enter your email": USER, "Password": PASSWORD}
    assert log[-1] == ("登录成功，进入首页", True)
    assert all(USER not in msg and PASSWORD not in msg for msg, _ in log), "上报文字里不能有凭证"


def test_登录失败停在登录页就报失败(page):
    page.login_ok = False
    log = []
    with pytest.raises(SystemExit):
        web_setup.login(steps_into(log), {"username": USER, "password": PASSWORD})
    assert log[-1] == ("登录成功，进入首页", False)


class FakeSim(web_setup.IosSimDevice):
    """不连 Appium 的模拟器：只记调用。"""

    def __init__(self):
        self.udid = "SIM"
        self.calls = []
        self._sid = None

    def stop_app(self, package):
        self.calls.append("stop")

    def open_url(self, url, wait=0):
        self.calls.append("open")

    def reset_web_state(self):
        self.calls.append("reset")


@pytest.mark.parametrize("start, expect_logout, expect_reset", [("home", True, False), ("welcome", False, False), ("blank", False, True)])
def test_网页前置_已登录走公共退出流程_认不出页面才清数据(monkeypatch, start, expect_logout, expect_reset):
    from hafa_automation import setup_env

    sim = FakeSim()
    state = {"page": start}
    labels = {"home": ["Recommend", "Mine Mine"], "welcome": ["Welcome to Hafa"], "blank": []}
    monkeypatch.setattr(web_setup.ui, "dev", sim)
    monkeypatch.setattr(web_setup.ui, "APP_URL", "https://test.example.com/")
    monkeypatch.setattr(web_setup.ui, "find", lambda text, exact=False: text if text in labels[state["page"]] else None)
    monkeypatch.setattr(web_setup.ui, "wait_for_any", lambda texts, timeout=0: any(t in labels[state["page"]] for t in texts))
    monkeypatch.setattr(web_setup.ui, "wait_for", lambda text, timeout=0: state.update(page="welcome") or True)
    monkeypatch.setattr(web_setup, "ensure_english_keyboard", lambda udid: None)
    monkeypatch.setattr(web_setup, "ensure_test_env", lambda dev: True)
    logged_out = []
    monkeypatch.setattr(setup_env, "logout", lambda: logged_out.append(True))
    log = []
    web_setup.setup(steps_into(log))
    assert bool(logged_out) == expect_logout
    assert ("reset" in sim.calls) == expect_reset
    assert log[-1] == ("页面处于测试环境", True)


def _shared_dir(tmp_path, kind, body):
    pkg = tmp_path / kind / "generated"
    pkg.mkdir(parents=True)
    (pkg / "__init__.py").write_text("")
    (pkg / f"test_{kind}.py").write_text(body)
    (tmp_path / kind / "LABEL").write_text("WEB-PRE-LOGIN v3")
    return tmp_path


LOGIN_SCRIPT = '''import pytest
from hafa_automation import runtime


@pytest.mark.case("WEB-PRE-LOGIN")
def test_login():
    # 公共流程模式：凭证经 stdin 交给运行时，占位符能换成真实值
    assert runtime._resolve_anchor("{{account.username}}") == "tester@example.com"
'''


def test_有获准的公共登录脚本就用它_凭证只经stdin_不进上报文字(tmp_path, monkeypatch):
    monkeypatch.setenv("HAFA_SHARED_DIR", str(_shared_dir(tmp_path, "login", LOGIN_SCRIPT)))
    log = []
    assert web_setup.run_shared("login", steps_into(log), {"username": USER, "password": PASSWORD}, "acc-1")
    assert log[-1][1], log
    assert "WEB-PRE-LOGIN v3" in log[-1][0]
    assert all(PASSWORD not in msg for msg, _ in log)


def test_公共脚本失败就报步骤失败_没有脚本返回False兜底(tmp_path, monkeypatch):
    monkeypatch.setenv("HAFA_SHARED_DIR", str(_shared_dir(tmp_path, "logout", "def test_x():\n    assert False, '找不到 Log out'\n")))
    log = []
    with pytest.raises(SystemExit):
        web_setup.run_shared("logout", steps_into(log))
    assert "找不到 Log out" in log[-1][0] and not log[-1][1]
    assert not web_setup.run_shared("login", steps_into([])), "没有登录脚本：交给手写流程"


def test_前置退出登录时公共脚本失败_不报错_改为清网页数据(tmp_path, monkeypatch):
    """旧版公共退出脚本失效（网页改版）时，前置准备要能自己兜底，否则连修它的新版本都没法自检。"""
    monkeypatch.setenv("HAFA_SHARED_DIR", str(_shared_dir(tmp_path, "logout", "def test_x():\n    assert False, '找不到 Log out'\n")))
    sim = FakeSim()
    monkeypatch.setattr(web_setup.ui, "dev", sim)
    monkeypatch.setattr(web_setup.ui, "wait_for_any", lambda texts, timeout=0: True)
    log = []
    web_setup._log_out(steps_into(log))
    assert "reset" in sim.calls, "公共脚本失败要清网页数据退出"
    assert all(ok for _, ok in log), f"兜底成功就不算步骤失败：{log}"
    assert any("找不到 Log out" in msg for msg, _ in log), "公共脚本的失败输出要如实记下来"


def test_前置退出登录时没有公共脚本_用手写流程(monkeypatch):
    from hafa_automation import setup_env

    monkeypatch.delenv("HAFA_SHARED_DIR", raising=False)
    sim = FakeSim()
    monkeypatch.setattr(web_setup.ui, "dev", sim)
    called = []
    monkeypatch.setattr(setup_env, "logout", lambda: called.append(True))
    web_setup._log_out(steps_into([]))
    assert called and "reset" not in sim.calls
