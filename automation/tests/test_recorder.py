"""录制工具：认控件、生成脚本和用例、页面接口的令牌和 Host 校验。用假手机，不碰真机。"""
import ast
import json
import threading
from http.server import ThreadingHTTPServer

import pytest

from hafa_automation.device.base import Element
from hafa_automation.recorder import core
from hafa_automation.recorder.server import Daemon, Session, make_handler

SCREEN = (720, 1600)


def el(desc="", text="", bounds=(0, 200, 720, 300), clickable=True, index=0, rid="", hint="", pkg=""):
    return Element(index=index, description=desc, text=text, resource_id=rid, class_name="android.view.View",
                   clickable=clickable, bounds=bounds, hint=hint, package=pkg)


def test_点中有描述的控件_按描述生成并保留控件内触点():
    els = [el("整页", bounds=(0, 100, 720, 1600)), el("Hafa Center", bounds=(40, 1300, 680, 1420), index=1)]
    s = core.tap_step(els, 300, 1350, SCREEN)
    assert s.level == "desc" and s.code == 'ui.tap("Hafa Center", offset=(0.4062, 0.4167))' and s.text == "点击「Hafa Center」"


def test_定位顺序_控件id_描述_文字_最后才是坐标():
    by_id = core.tap_step([el(rid="com.android.systemui:id/clear_all", text="全部关闭", bounds=(200, 1400, 520, 1480))], 300, 1440, SCREEN)
    assert by_id.level == "id" and by_id.code == 'ui.tap_id("com.android.systemui:id/clear_all", offset=(0.3125, 0.5))' and "全部关闭" in by_id.text
    by_text = core.tap_step([el(text="确定", bounds=(10, 210, 200, 400))], 50, 300, SCREEN)
    assert by_text.level == "text" and by_text.code == 'ui.tap_text("确定", offset=(0.2105, 0.4737))' and not by_text.warns
    nothing = core.tap_step([], 360, 800, SCREEN)
    assert nothing.level == "coord" and "只能按坐标" in nothing.warns[0] and "suggest" not in nothing.meta
    # 有控件 ID 就按 ID，没有 ID 才按描述
    both = core.tap_step([el("返回", rid="x:id/back", bounds=(0, 100, 120, 200))], 60, 150, SCREEN)
    assert both.level == "id" and both.code == 'ui.tap_id("x:id/back")'
    # 外层容器有 ID、里面被点的按钮只有描述：认里面的按钮，按描述
    nested = [el(rid="x:id/panel", bounds=(0, 100, 700, 600), index=0), el("确定", bounds=(100, 200, 300, 300), index=1)]
    assert core.tap_step(nested, 150, 250, SCREEN).code == 'ui.tap("确定", offset=(0.25, 0.5))'



def test_铺满屏幕的容器不算被点的控件():
    els = [el("整页文字很多", bounds=(0, 100, 720, 1600))]
    assert core.pick_element(els, 360, 800, SCREEN) is None


def test_动态文字和重名会提醒():
    s = core.tap_step([el("Withdrawable Earnings: 468.56K", bounds=(0, 200, 700, 300))], 100, 250, SCREEN)
    assert s.level == "desc" and any("会变" in w for w in s.warns)
    dup = core.tap_step([el("Add", bounds=(0, 200, 100, 300)), el("Add", bounds=(0, 400, 100, 500), index=1)], 50, 250, SCREEN)
    assert any("多个" in w for w in dup.warns)


def test_输入框用前面最近的描述定位_拒绝录入账号密码():
    els = [el("Room Name", bounds=(0, 200, 700, 260)), el("", bounds=(0, 270, 700, 340), index=1)]
    s = core.input_step(els, 100, 300, "My Room", SCREEN)
    assert s.code == 'ui.type_after("Room Name", "My Room")' and s.meta["prev"] == "Room Name"
    for bad in ("{{account.password}}", "my password is 1"):
        with pytest.raises(ValueError):
            core.input_step(els, 100, 300, bad, SCREEN)


def test_生成的脚本是合法的_python_且只用_ui_方法():
    steps = [core.tap_step([el("Mine / Mine", bounds=(600, 1500, 700, 1590))], 630, 1545, SCREEN), core.swipe_step("up"),
             core.back_step(), core.assert_step('Say "hi"')]
    src = core.render_script("TC-REC-01", "测试\n标题", steps)
    tree = ast.parse(src)
    fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef))
    assert fn.name == "test_tc_rec_01" and "@pytest.mark.case(\"TC-REC-01\")" in src
    called = {n.func.attr for n in ast.walk(fn) if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute)
              and isinstance(n.func.value, ast.Name) and n.func.value.id == "ui"}
    from hafa_automation.runtime import Ui
    assert called <= {m for m in dir(Ui) if not m.startswith("_")}, called


def test_每条断言都生成显式_assert_满足平台规则8():
    steps = [core.assert_step("Settings"), core.assert_step("Log out")]
    fn = next(n for n in ast.parse(core.render_script("TC-REC-01", "t", steps)).body if isinstance(n, ast.FunctionDef))
    assert sum(isinstance(n, ast.Assert) for n in ast.walk(fn)) == 2


def test_用例文本_步骤和预期分开():
    steps = [core.tap_step([el("Mine / Mine", bounds=(600, 1500, 700, 1590))], 630, 1545, SCREEN), core.assert_step("Settings")]
    case = core.render_case("TC-REC-01", "进个人页", ["已登录"], steps)
    assert case["steps"] == ["点击「Mine / Mine」"] and case["expected"] == [{"idx": 1, "text": "页面出现「Settings」"}]
    assert core.summary(steps) == {"total": 2, "by_desc": 1, "by_id": 0, "by_text": 0, "by_rel": 0, "by_coord": 0}


class FakeUi:
    class _Dev:
        def window_size(self): return SCREEN
        def screenshot(self): return b"\x89PNG"
        @property
        def d(self):   # 模拟 uiautomator2：截图返回 PIL 图片
            from PIL import Image

            class D:
                def screenshot(self): return Image.new("RGB", SCREEN, "white")
            return D()
    def __init__(self):
        self.dev, self.calls = self._Dev(), []
        self.els = [el("Hafa Center", bounds=(40, 1300, 680, 1420))]
    def elements(self): return list(self.els)
    def tap_xy(self, x, y, wait=1.0): self.calls.append(("tap", x, y))
    def swipe(self, d, wait=0.8): self.calls.append(("swipe", d))
    def back(self, wait=1.0): self.calls.append(("back",))
    def drag(self, x1, y1, x2, y2, duration=0.8, wait=1.0): self.calls.append(("drag", x1, y1, x2, y2))
    def type_after(self, prev, text, xy=None): self.calls.append(("type", prev, text, xy))
    def type_hint(self, hint, text, xy=None): self.calls.append(("type_hint", hint, text, xy))


WEB = "http://localhost:5273"
DEVICES = [{"serial": "15064060", "state": "device", "model": "CPH2631"}]


@pytest.fixture
def served(tmp_path):
    ui = FakeUi()
    daemon = Daemon(tmp_path, lambda serial: ui, lambda: list(DEVICES))
    srv = ThreadingHTTPServer(("127.0.0.1", 0), lambda *a, **k: None)
    port = srv.server_address[1]
    srv.RequestHandlerClass = make_handler(daemon, None, port)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    call(port, "/api/connect", {"serial": "15064060"})
    yield ui, daemon, port
    srv.shutdown()
    srv.server_close()


def call(port, path, body=None, host=None, origin=WEB, method=None, raw=False, marker=True):
    import http.client

    c = http.client.HTTPConnection("127.0.0.1", port)
    c.putrequest(method or ("POST" if body is not None else "GET"), path, skip_host=True)
    if origin:
        c.putheader("Origin", origin)
    if marker:
        c.putheader("X-Recorder", "1")
    c.putheader("Host", host or f"127.0.0.1:{port}")
    data = b"" if body is None else json.dumps(body).encode()
    c.putheader("Content-Length", str(len(data)))
    c.endheaders(data)
    r = c.getresponse()
    if raw:
        r.read()
        return r.status, dict(r.getheaders())
    return r.status, json.loads(r.read())


def test_别的网页和本机其它程序都不能调_只认平台页面(served):
    ui, _, port = served
    ui.calls.clear()
    assert call(port, "/api/act", {"action": "back"}, origin="http://evil.example.com")[0] == 403
    assert call(port, "/api/act", {"action": "back"}, origin=None)[0] == 403, "没有来源的请求（本机别的程序）不接受"
    assert call(port, "/api/act", {"action": "back"}, marker=False)[0] == 403, "缺自定义头：可能是绕过预检的简单请求"
    assert call(port, "/api/tree", host="evil.example.com")[0] == 403
    assert ui.calls == [], "被拒绝时不能动手机"


def test_没选手机前不能录_选了才能(tmp_path):
    ui = FakeUi()
    daemon = Daemon(tmp_path, lambda serial: ui, lambda: list(DEVICES))
    with pytest.raises(ValueError, match="选一台手机"):
        daemon.need()
    assert daemon.devices() == {"devices": DEVICES, "current": None}
    with pytest.raises(RuntimeError, match="没有找到"):
        daemon.connect({"serial": "NOPE"})
    assert daemon.connect({"serial": "15064060"})["device"]["model"] == "CPH2631"
    cur = daemon.devices()["current"]
    assert cur["serial"] == "15064060" and cur["activity"] == "idle" and cur["steps"] == 0 and cur["since"] > 0
    daemon.disconnect()
    assert daemon.session is None


def test_录制流程_点击滑动断言保存(served, tmp_path):
    ui, session, port = served
    code, scr = call(port, "/api/tree")
    assert code == 200 and scr["w"] == 720 and "png" not in scr
    code, st = call(port, "/api/act", {"action": "tap", "x": 300, "y": 1350})
    assert code == 200 and st["steps"][0]["code"] == 'ui.tap("Hafa Center", offset=(0.4062, 0.4167))' and ui.calls == [("tap", 300, 1350)]
    call(port, "/api/act", {"action": "swipe", "direction": "up"})
    code, st = call(port, "/api/act", {"action": "assert_at", "x": 300, "y": 1350})
    assert code == 200 and st["summary"] == {"total": 3, "by_desc": 1, "by_id": 0, "by_text": 0, "by_rel": 0, "by_coord": 0}
    assert call(port, "/api/act", {"action": "swipe", "direction": "diagonal"})[0] == 400
    assert call(port, "/api/save", {"code": "../evil", "title": "x"})[0] == 400, "编号不合法不能写文件"
    code, res = call(port, "/api/save", {"code": "TC-REC-01", "title": "进主播中心", "preconditions": "已登录\n在首页"})
    assert code == 200
    assert (tmp_path / "TC-REC-01" / "test_tc_rec_01.py").exists()
    case = json.loads((tmp_path / "TC-REC-01" / "case.json").read_text(encoding="utf-8"))
    assert case["preconditions"] == ["已登录", "在首页"] and case["expected"][0]["text"] == "页面出现「Hafa Center」"
    assert call(port, "/api/undo", {})[1]["summary"]["total"] == 2


def test_换行不能破坏脚本_标题和输入文字里的换行不会变成代码():
    evil = "标题\nimport os; os.system('x')"
    steps = [core.input_step([el("Name", bounds=(0, 200, 700, 260)), el("", bounds=(0, 270, 700, 340), index=1)], 100, 300, "a\nb", SCREEN)]
    src = core.render_script("TC-REC-01", evil, steps)
    fn = next(n for n in ast.parse(src).body if isinstance(n, ast.FunctionDef))
    assert not any(isinstance(n, (ast.Import, ast.ImportFrom)) for n in ast.walk(fn)), src
    assert "\n" not in core.render_case("TC-REC-01", evil, ["a\nb"], steps)["title"]


def test_找设备_解析_选定_和多台时不替人猜():
    from hafa_automation.recorder.devices import parse_adb_devices, pick_device

    out = ("List of devices attached\n15064060 device usb:1 product:CPH2631 model:CPH2631 device:OP transport_id:1\n"
           "ABC unauthorized usb:2 transport_id:2\n* daemon started *\n")
    devs = parse_adb_devices(out)
    assert [(d["serial"], d["state"], d["model"]) for d in devs] == [("15064060", "device", "CPH2631"), ("ABC", "unauthorized", "")]
    assert pick_device(devs)["serial"] == "15064060"                       # 恰好一台在线：直接用
    with pytest.raises(RuntimeError, match="USB 调试"):
        pick_device(devs, "ABC")
    with pytest.raises(RuntimeError, match="没有找到在线"):
        pick_device([])
    two = devs[:1] + [{"serial": "X2", "state": "device", "model": "M"}]
    with pytest.raises(RuntimeError, match="--serial"):
        pick_device(two)


def test_页面接口_列出录制和回放(served, tmp_path):
    ui, session, port = served
    call(port, "/api/tree")
    call(port, "/api/act", {"action": "swipe", "direction": "up"})
    call(port, "/api/act", {"action": "back"})
    call(port, "/api/save", {"code": "TC-REC-02", "title": "滑一下再返回"})
    assert call(port, "/api/recordings")[1]["recordings"] == ["TC-REC-02"]
    ui.calls.clear()
    code, res = call(port, "/api/replay", {"code": "TC-REC-02"})
    assert code == 200 and res["ok"] is True and ui.calls == [("swipe", "up"), ("back",)], (res, ui.calls)
    assert call(port, "/api/replay", {"code": "../x"})[0] == 400
    assert call(port, "/api/replay", {"code": "TC-NOPE"})[0] == 400


def test_跨域_只放行平台前端的来源(served):
    _, _, port = served
    code, h = call(port, "/api/tree", method="OPTIONS", raw=True, marker=False)
    assert code == 204 and h["Access-Control-Allow-Origin"] == WEB and "X-Recorder" in h["Access-Control-Allow-Headers"]
    assert call(port, "/api/tree", method="OPTIONS", origin="http://evil.example.com", marker=False)[0] == 403
    assert call(port, "/api/tree", method="OPTIONS", host="evil.example.com", marker=False)[0] == 403
    assert call(port, "/api/devices", raw=True)[1]["Access-Control-Allow-Origin"] == WEB


def test_录制状态_执行动作时对外显示_做完回到空闲(tmp_path):
    seen = []

    class SlowUi(FakeUi):
        def back(self, wait=1.0):
            seen.append(daemon.devices()["current"]["activity"])   # 动作进行中去查状态
            super().back()

    ui = SlowUi()
    daemon = Daemon(tmp_path, lambda serial: ui, lambda: list(DEVICES))
    daemon.connect({"serial": "15064060"})
    daemon.need().tree()
    daemon.need().act({"action": "back"})
    assert seen == ["acting"]
    cur = daemon.devices()["current"]
    assert cur["activity"] == "idle" and cur["steps"] == 1


def test_实时画面_缩小压成_jpeg_不拿会话锁(served):
    import http.client

    ui, daemon, port = served
    with daemon.need().lock:   # 模拟动作执行中持锁：画面照样能取
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        c.request("GET", "/api/frame", headers={"Origin": WEB, "X-Recorder": "1", "Host": f"127.0.0.1:{port}"})
        r = c.getresponse()
        data = r.read()
    assert r.status == 200 and r.getheader("Content-Type") == "image/jpeg" and data[:2] == b"\xff\xd8"
    from io import BytesIO

    from PIL import Image
    assert Image.open(BytesIO(data)).width == 540


def test_点击时现取控件树_不按旧树认控件(served):
    ui, daemon, port = served
    call(port, "/api/tree")                       # 页面拿到的旧树：Hafa Center
    ui.els = [el("Settings", bounds=(40, 1300, 680, 1420))]   # 手机画面已经变了
    code, st = call(port, "/api/act", {"action": "tap", "x": 300, "y": 1350})
    assert code == 200 and st["steps"][-1]["text"] == "点击「Settings」", st


class _RtDev:
    def __init__(self, els): self.els, self.taps = els, []
    def elements(self, retry=None): return list(self.els)
    def tap(self, x, y): self.taps.append((x, y))


def _rt(els):
    from hafa_automation.runtime import Ui

    u = Ui.__new__(Ui)
    from hafa_automation import ui as uimod
    u._ui, u.dev, u.serial = uimod, _RtDev(els), "T"
    return u


def test_运行时_按控件_id_和文字点击_找不到用坐标兜底_都没有就报错(monkeypatch):
    import time as _t

    monkeypatch.setattr(_t, "sleep", lambda s: None)
    u = _rt([el(rid="a:id/ok", bounds=(100, 200, 300, 300)), el(text="确定", bounds=(400, 200, 600, 300))])
    u.tap_id("a:id/ok")
    u.tap_text("确定", xy=(450, 250))          # 原坐标在元素内：点原坐标
    u.tap_id("a:id/none", xy=(9, 9))           # 找不到：坐标兜底
    assert u.dev.taps == [(200, 250), (450, 250), (9, 9)]
    with pytest.raises(AssertionError, match="找不到"):
        u.tap_text("没有这个字")


def test_调试遮罩挡住控件树时_不按旧树认控件_记坐标并说明():
    stale = [el("Close", bounds=(0, 0, 720, 1604), index=0), el("Welcome to Hafa", bounds=(195, 702, 525, 750), index=1)]
    assert core.tree_blocked(stale, (720, 1604))
    s = core.tap_step(stale, 300, 720, (720, 1604))
    assert s.level == "coord" and "Welcome" not in s.text and "调试面板" in s.warns[0]
    i = core.input_step(stale, 300, 720, "abc", (720, 1604))
    assert i.level == "coord" and "调试面板" in i.warns[0]
    # 小的 Close 按钮不算遮罩
    assert not core.tree_blocked([el("Close", bounds=(600, 100, 700, 200))], (720, 1604))


def test_拖动画面_按主要方向记成滑动_并在手机上照轨迹滑(served):
    ui, _, port = served
    call(port, "/api/tree")
    code, st = call(port, "/api/act", {"action": "drag", "x": 360, "y": 1200, "x2": 380, "y2": 400})
    assert code == 200 and st["steps"][-1]["code"] == 'ui.swipe("up")' and ui.calls[-1] == ("drag", 360, 1200, 380, 400)
    assert call(port, "/api/act", {"action": "drag", "x": 10, "y": 10, "x2": 15, "y2": 12})[0] == 400
    assert core.drag_swipe_step(600, 800, 100, 820).code == 'ui.swipe("left")'


def test_输入框按提示文字认_点击和输入都用_hint():
    # 三星上实测：Flutter 的邮箱输入框只有 hint，没有描述和文字
    els = [el("Email Login", bounds=(126, 232, 595, 342)), el(hint="Enter your email", bounds=(129, 673, 951, 821), index=1),
           el(hint="Password", bounds=(129, 859, 841, 1008), index=2)]
    s = core.tap_step(els, 400, 750, (1080, 2340))
    assert s.level == "hint" and s.code == 'ui.tap_hint("Enter your email", offset=(0.3297, 0.5203))' and s.text == "点击「Enter your email」输入框"
    els[1].hint = "Room name"
    i = core.input_step(els, 400, 750, "New room", (1080, 2340))
    assert i.level == "hint" and i.code == 'ui.type_hint("Room name", "New room")' and i.meta == {"hint": "Room name"}


def test_录制输入_有_hint_时在手机上按_hint_输入(served):
    ui, _, port = served
    ui.els = [el(hint="Room name", bounds=(129, 673, 951, 821))]
    call(port, "/api/tree")
    code, st = call(port, "/api/act", {"action": "input", "x": 400, "y": 750, "text": "abc"})
    assert code == 200 and ui.calls[-1] == ("type_hint", "Room name", "abc", (400, 750))


def test_运行时_按_hint_点击和输入(monkeypatch):
    import time as _t

    monkeypatch.setattr(_t, "sleep", lambda s: None)
    u = _rt([el(hint="Enter your email", bounds=(100, 600, 900, 800))])
    typed = []
    u.dev.tap_input = lambda e: u.dev.taps.append(e.input_point)
    u.dev.input_text = lambda t, clear=True: typed.append(t)
    u.tap_hint("Enter your email")
    u.type_hint("Enter your email", "abc")
    assert u.dev.taps[0] == (500, 700) and typed == ["abc"]
    with pytest.raises(AssertionError, match="提示文字"):
        u.type_hint("没有", "x")


def test_解析控件树时读出_hint():
    from hafa_automation.device.android import AndroidDevice

    xml = """<hierarchy><node class="android.widget.EditText" hint="Enter your email" text="" content-desc="" resource-id=""
             clickable="true" bounds="[129,673][951,821]" /></hierarchy>"""
    dev = AndroidDevice.__new__(AndroidDevice)
    dev.hierarchy = lambda retry=None: xml
    [e] = dev.elements()
    assert e.hint == "Enter your email"


def test_密码字段从控件树到保存都不会记录明文(served, tmp_path):
    from hafa_automation.device.android import AndroidDevice

    ui, _, port = served
    value = "test-value-749"
    device = AndroidDevice.__new__(AndroidDevice)
    device.hierarchy = lambda retry=None: f'''<hierarchy>
        <node password="true" bounds="[50,400][650,500]" text="{value}" content-desc="{value}"/>
        </hierarchy>'''
    ui.els = device.elements()
    assert ui.els[0].sensitive_input
    _, tree = call(port, "/api/tree")
    assert value not in json.dumps(tree)
    code, err = call(port, "/api/act", {"action": "input", "x": 200, "y": 450, "text": value})
    assert code == 400 and value not in str(err) and ui.calls == []
    code, state = call(port, "/api/act", {"action": "secret", "which": "password", "x": 200, "y": 450})
    assert code == 200 and "{{account.password}}" in state["steps"][0]["code"]
    assert call(port, "/api/save", {"code": "TC-PWD", "title": "登录"})[0] == 200
    for path in (tmp_path / "TC-PWD").iterdir():
        assert value not in path.read_text()


@pytest.mark.parametrize("field", [el(hint="Password"), el(desc="密码"), el(rid="p:id/edit_password"),
                                   el(hint="Enter your email"), el(hint="Username")])
def test_普通输入也检查被点控件及其父容器(field):
    child = el(rid="p:id/edit", bounds=(100, 220, 400, 260))
    with pytest.raises(ValueError, match="占位符"):
        core.input_step([field, child], 200, 250, "example-749", SCREEN)


@pytest.mark.parametrize("attrs", [{"desc": "Settings"}, {"text": "Settings"}, {"rid": "p:id/settings"}, {"hint": "Settings"}])
def test_回放在移动放大后的控件中仍点到右侧齿轮(attrs, tmp_path):
    from hafa_automation.recorder.__main__ import replay_file

    step = core.tap_step([el(bounds=(0, 200, 720, 300), **attrs)], 672, 250, SCREEN)
    script = tmp_path / "test_gear.py"
    script.write_text(core.render_script("TC-GEAR", "打开设置", [step]))
    u = _rt([el(bounds=(20, 600, 1100, 800), **attrs)])
    assert replay_file(script, u)[0]
    assert u.dev.taps == [(1028, 700)]


SAMSUNG = (1080, 2340)
# 三星 Email Login 页实测的控件（左上角返回箭头没有任何标签）
EMAIL_PAGE = [el("", bounds=(0, 100, 132, 221), index=0), el("Email Login", bounds=(126, 232, 595, 342), clickable=False, index=1),
              el("Enter your email and password to log in", bounds=(126, 374, 929, 439), clickable=False, index=2),
              el(hint="Enter your email", bounds=(129, 673, 951, 821), index=3)]


def test_没标签的图标按附近控件的相对位置定位_左上角提示改用返回键():
    s = core.tap_step(EMAIL_PAGE, 66, 160, SAMSUNG)
    assert s.level == "rel" and s.meta == {"suggest": "back"}
    assert s.code == 'ui.tap_near("Email Login", -0.2722, -0.1176)', s.code
    assert s.text == "点击「Email Login」左侧的图标" and s.to_dict()["convertible"] is True


def test_锚点要唯一_文字不会变_离得够近():
    dup = [el("Add", bounds=(0, 300, 100, 400), index=0), el("Add", bounds=(0, 500, 100, 600), index=1)]
    assert core.find_anchor(dup, 150, 350, SCREEN) is None                 # 重名不当锚点
    money = [el("$468.56", bounds=(100, 300, 300, 400))]
    assert core.find_anchor(money, 350, 350, SCREEN) is None               # 会变的文字不当锚点
    far = [el("标题", bounds=(0, 1400, 100, 1500))]
    assert core.find_anchor(far, 700, 200, SCREEN) is None                 # 太远
    assert core.tap_step(far, 700, 200, SCREEN).level == "coord"


def test_运行时_按锚点相对位置点击_换分辨率也对得上(monkeypatch):
    import time as _t

    monkeypatch.setattr(_t, "sleep", lambda s: None)
    # 录制在 1080 宽的手机上：锚点中心 (360, 287)，偏移 (-0.2722, -0.1176) 屏宽
    u = _rt([el("Email Login", bounds=(84, 155, 397, 228))])               # 回放在 720 宽的手机上，布局等比缩小
    u.dev.window_size = lambda: (720, 1560)
    u.tap_near("Email Login", -0.2722, -0.1176)
    (x, y), = u.dev.taps                                                   # 1080 上的 (66, 160) 等比到 720 约是 (44, 106.7)
    assert abs(x - 44) <= 1 and abs(y - 107) <= 1, u.dev.taps
    u.tap_near("没有这个", 0.1, 0.1, xy=(5, 6))                            # 找不到锚点：坐标兜底
    assert u.dev.taps[-1] == (5, 6)
    with pytest.raises(AssertionError, match="锚点"):
        u.tap_near("没有这个", 0.1, 0.1)


def test_改用返回键_只改脚本不动手机(served):
    ui, daemon, port = served
    ui.els = list(EMAIL_PAGE)
    call(port, "/api/tree")
    call(port, "/api/act", {"action": "tap", "x": 66, "y": 160})
    call(port, "/api/act", {"action": "assert", "text": "Welcome to Hafa"})
    n = len(ui.calls)
    assert call(port, "/api/convert", {"index": 1, "to": "back"})[0] == 400, "断言不能改成返回键"
    code, st = call(port, "/api/convert", {"index": 0, "to": "back"})
    assert code == 200 and st["steps"][0]["code"] == "ui.back()" and "已改用返回键" in st["steps"][0]["text"]
    assert len(ui.calls) == n, "改脚本不能动手机"
    assert call(port, "/api/convert", {"index": 9, "to": "back"})[0] == 400


def test_锚点只在同一个应用里找_不拿系统栏的时钟当锚点():
    # 三星实测：状态栏高 100，时钟离左上角返回箭头最近，但它属于系统界面
    app = "com.hafa.pikka"
    els = [el(rid="com.android.systemui:id/left_clock_container", bounds=(67, 28, 168, 100), clickable=False, pkg="com.android.systemui"),
           el("", bounds=(0, 100, 132, 221), index=1, pkg=app),
           el("Email Login", bounds=(126, 232, 595, 342), clickable=False, index=2, pkg=app)]
    s = core.tap_step(els, 66, 160, SAMSUNG)
    assert s.level == "rel" and s.code.startswith('ui.tap_near("Email Login"'), s.code


def test_输入账号密码_脚本只写占位符_手机上只聚焦不输入(served):
    ui, _, port = served
    ui.els = [el(hint="Enter your email", bounds=(129, 673, 951, 821)), el(hint="Password", bounds=(129, 859, 841, 1008), index=1)]
    call(port, "/api/tree")
    n = len(ui.calls)
    code, st = call(port, "/api/act", {"action": "secret", "which": "password", "x": 400, "y": 930})
    assert code == 200
    step = st["steps"][-1]
    assert step["code"] == 'ui.type_hint("Password", "{{account.password}}")' and "输入密码 {{account.password}}" in step["text"]
    assert ui.calls[n:] == [("tap", 400, 930)], "只聚焦输入框，不能往手机输入任何东西"
    assert call(port, "/api/act", {"action": "secret", "which": "token", "x": 400, "y": 930})[0] == 400


def test_运行时_占位符只在注入凭证后换成真值_没有凭证就报错且不泄露(monkeypatch):
    import time as _t

    from hafa_automation import runtime

    monkeypatch.setattr(_t, "sleep", lambda s: None)
    u = _rt([el(hint="Password", bounds=(100, 600, 900, 800))])
    typed = []
    u.dev.tap_input = lambda e: None
    u.dev.input_text = lambda t, clear=True: typed.append(t)
    runtime.use_credentials(None)
    with pytest.raises(AssertionError) as err:
        u.type_hint("Password", "{{account.password}}")
    assert "本地回放" in str(err.value) and typed == []
    runtime.use_credentials({"username": "qa@example.com", "password": "s3cret-pass"})
    try:
        u.type_hint("Password", "{{account.password}}")
        u.type_hint("Password", "普通文字")
    finally:
        runtime.use_credentials(None)
    assert typed == ["s3cret-pass", "普通文字"]
    assert runtime.resolve_input("{{account.password}}x") == "{{account.password}}x", "只认完整的占位符"


def test_查看已保存的录制_脚本和用例_编号不合法不读文件(served, tmp_path):
    ui, _, port = served
    call(port, "/api/tree")
    call(port, "/api/act", {"action": "back"})
    call(port, "/api/save", {"code": "TC-REC-03", "title": "返回", "preconditions": "在首页"})
    code, r = call(port, "/api/recording?code=TC-REC-03")
    assert code == 200 and "ui.back()" in r["script"] and r["case"]["preconditions"] == ["在首页"]
    assert r["script_path"].endswith("TC-REC-03/test_tc_rec_03.py")
    assert call(port, "/api/recording?code=../../etc")[0] == 400
    assert call(port, "/api/recording?code=TC-NOPE")[0] == 400


def test_生成的脚本里没有像素坐标_没标签的按屏幕比例():
    steps = [core.tap_step(EMAIL_PAGE, 400, 750, SAMSUNG), core.tap_step(EMAIL_PAGE, 66, 160, SAMSUNG),
             core.tap_step([], 540, 1170, SAMSUNG), core.input_step([], 540, 1170, "abc", SAMSUNG)]
    src = core.render_script("TC-REC-09", "t", steps)
    assert "xy=" not in src and "tap_xy" not in src, src
    assert 'ui.tap_ratio(0.5, 0.5)' in src and 'ui.type_at(0.5, 0.5, "abc")' in src


def test_运行时_按屏幕比例点_换分辨率也对得上(monkeypatch):
    import time as _t

    monkeypatch.setattr(_t, "sleep", lambda s: None)
    u = _rt([])
    u.dev.window_size = lambda: (720, 1600)
    u.tap_ratio(0.5, 0.25)
    assert u.dev.taps == [(360, 400)]
    with pytest.raises(ValueError):
        u.tap_ratio(1.5, 0.2)


def test_本机保存不悄悄覆盖同编号_确认后才覆盖(served, tmp_path):
    _, _, port = served
    call(port, "/api/tree")
    call(port, "/api/act", {"action": "back"})
    assert call(port, "/api/save", {"code": "TC-REC-05", "title": "第一条"})[0] == 200
    code, err = call(port, "/api/save", {"code": "TC-REC-05", "title": "第二条"})
    assert code == 400 and "已经有 TC-REC-05" in err["error"]
    assert json.loads((tmp_path / "TC-REC-05" / "case.json").read_text(encoding="utf-8"))["title"] == "第一条"
    assert call(port, "/api/save", {"code": "TC-REC-05", "title": "第二条", "overwrite": True})[0] == 200
    assert json.loads((tmp_path / "TC-REC-05" / "case.json").read_text(encoding="utf-8"))["title"] == "第二条"
