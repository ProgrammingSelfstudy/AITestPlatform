"""录制服务：只监听本机，界面在平台前端的「录制测试」页面里。

防止别的网页借你的浏览器去点你的手机（两层）：
1. 校验 Host（挡 DNS 重绑定）；
2. 只接受白名单来源（平台前端）的请求，并且要求带自定义头 `X-Recorder`：
   浏览器对带自定义头的跨域请求会先发预检，预检只对白名单来源放行，别的网页发不出带这个头的请求。
"""
from __future__ import annotations

import base64
import json
import re
import secrets
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

from . import core

CODE_RE = re.compile(r"TC-[A-Za-z0-9][A-Za-z0-9-]{0,63}")   # 和 pytest 插件认的用例号一致
MAX_BODY = 64 * 1024
FRAME_WIDTH = 540   # 实时画面的宽度：够看清控件，单帧几十 KB


class Session:
    """一次录制：持有手机、步骤和最近一次给人看的画面（点击按这一份控件树认控件，和人看到的一致）。"""

    def __init__(self, ui, out_dir: Path, device: dict | None = None):
        self.ui, self.out_dir, self.device = ui, out_dir, device or {}
        self.steps: list[core.Step] = []
        self.last: tuple[list, tuple[int, int]] | None = None
        self.lock = threading.Lock()
        self.started_at = time.time()
        self.activity = "idle"       # idle / screen（取画面）/ acting（在手机上执行动作）/ replaying（回放）

    @contextmanager
    def doing(self, what: str):
        """持锁做一件事，期间对外显示正在做什么（状态接口不拿锁，录制中也能随时查）。"""
        with self.lock:
            self.activity = what
            try:
                yield
            finally:
                self.activity = "idle"

    def status(self) -> dict:
        return {**self.device, "since": int(self.started_at), "activity": self.activity, "steps": len(self.steps)}

    def _fresh(self) -> tuple[list, tuple[int, int]]:
        """现取控件树和屏幕尺寸，并记下来给高亮和点击用。"""
        elements = [core.recording_element(e) for e in self.ui.elements() if not e.in_status_bar]
        size = tuple(self.ui.dev.window_size())
        self.last = (elements, size)
        return elements, size

    def tree(self) -> dict:
        """控件树（不含截图）：页面每隔几秒取一次，用来高亮鼠标下的控件。"""
        elements, size = self._fresh()
        return {
            "w": size[0], "h": size[1], "blocked": core.tree_blocked(elements, size),
            "elements": [{"d": core.norm(e.description), "r": e.resource_id, "t": core.norm(e.text), "h": e.hint, "c": e.clickable, "b": list(e.bounds)} for e in elements],
            **self.state(),
        }

    def frame(self) -> tuple[bytes, str]:
        """一帧画面：缩到宽 540、JPEG 压缩，页面连续取，看起来接近实时。
        不拿会话锁：执行动作期间（动作后要等页面稳定）画面也照常刷新，才看得到手机在动。"""
        d = getattr(self.ui.dev, "d", None)
        if d is not None:
            import io

            img = d.screenshot()
            if img.width > FRAME_WIDTH:
                img = img.resize((FRAME_WIDTH, round(img.height * FRAME_WIDTH / img.width)))
            buf = io.BytesIO()
            img.convert("RGB").save(buf, format="JPEG", quality=60)
            return buf.getvalue(), "image/jpeg"
        return self.ui.dev.screenshot(), "image/png"

    def recordings(self) -> dict:
        """已保存的录制（每个编号一个目录，里面有脚本和 case.json）。"""
        items = []
        if self.out_dir.is_dir():
            for d in sorted(self.out_dir.iterdir()):
                if d.is_dir() and CODE_RE.fullmatch(d.name) and (d / f"test_{core.slug(d.name)}.py").is_file():
                    items.append(d.name)
        return {"recordings": items, "device": self.device}

    def recording(self, code: str) -> dict:
        """已保存录制的内容：脚本源码和用例 JSON，给页面查看。只读 recordings 目录里按编号命名的文件。"""
        if not CODE_RE.fullmatch(code):
            raise ValueError("编号不合法")
        d = self.out_dir / code
        script = d / f"test_{core.slug(code)}.py"
        if not script.is_file():
            raise ValueError(f"没有找到 {code} 的录制")
        case_file = d / "case.json"
        case = json.loads(case_file.read_text(encoding="utf-8")) if case_file.is_file() else None
        return {"code": code, "dir": str(d), "script_path": str(script), "script": script.read_text(encoding="utf-8"), "case": case}

    def replay(self, body: dict) -> dict:
        """在手机上回放已保存的脚本（从当前页面开始，不登录不开房）。回放期间不接受别的操作。"""
        code = str(body.get("code", ""))
        if not CODE_RE.fullmatch(code):
            raise ValueError("编号不合法")
        script = self.out_dir / code / f"test_{core.slug(code)}.py"
        if not script.is_file():
            raise ValueError(f"没有找到 {code} 的脚本")
        with self.doing("replaying"):
            from .__main__ import replay_file

            ok, message = replay_file(script, self.ui)
            return {"ok": ok, "message": message}

    def state(self) -> dict:
        return {"steps": [s.to_dict() for s in self.steps], "summary": core.summary(self.steps)}

    def act(self, body: dict) -> dict:
        with self.doing("acting"):
            action = body.get("action")
            # 点击时现取控件树再认控件：画面是实时的，页面上的控件树可能已经旧了，按旧树会认错控件
            elements, size = self._fresh() if action in ("tap", "input", "secret", "assert_at") else (self.last or ([], (0, 0)))
            x, y = int(body.get("x", 0)), int(body.get("y", 0))
            if action == "tap":
                step = core.tap_step(elements, x, y, size)
                self.ui.tap_xy(x, y, wait=1.2)
            elif action == "input":
                step = core.input_step(elements, x, y, str(body.get("text", "")), size)
                if "hint" in step.meta:
                    self.ui.type_hint(step.meta["hint"], str(body["text"]), xy=(x, y))
                else:
                    self.ui.type_after(step.meta["prev"], str(body["text"]), xy=(x, y))
            elif action == "secret":
                # 账号 / 密码：只聚焦输入框、记占位符，不往手机输入任何东西（工具不接触真实值，人在手机上自己输入）
                step = core.secret_step(elements, x, y, str(body.get("which", "")), size)
                self.ui.tap_xy(x, y, wait=0.6)
            elif action == "swipe":
                step = core.swipe_step(str(body.get("direction", "")))
                self.ui.swipe(body["direction"])
            elif action == "drag":
                # 画面上拖动：照着手指的轨迹在手机上滑，脚本里记成整页滑动方向
                x2, y2 = int(body.get("x2", 0)), int(body.get("y2", 0))
                step = core.drag_swipe_step(x, y, x2, y2)
                self.ui.drag(x, y, x2, y2, duration=0.4, wait=0.8)
            elif action == "back":
                step = core.back_step()
                self.ui.back()
            elif action in ("assert", "assert_at"):
                text = str(body.get("text", ""))
                if action == "assert_at":
                    el = core.pick_element(elements, x, y, size)
                    text = core.norm(el.description or el.text) if el is not None else ""
                    if not text:
                        raise ValueError("点中的位置没有文字，不能当断言；请在输入框里手写断言文字")
                step = core.assert_step(text)
            else:
                raise ValueError("不认识的动作")
            self.steps.append(step)
            return self.state()

    def convert(self, body: dict) -> dict:
        """把某条坐标 / 相对位置的点击改成系统返回键：只改脚本，不动手机。"""
        with self.lock:
            try:
                i = int(body.get("index", -1))
            except (TypeError, ValueError):
                raise ValueError("步骤编号不对") from None
            if not 0 <= i < len(self.steps):
                raise ValueError("步骤编号不对")
            step = self.steps[i]
            if body.get("to") != "back" or not (step.kind == "tap" and step.level in ("coord", "rel")):
                raise ValueError("只有按坐标或相对位置的点击能改成返回键")
            self.steps[i] = core.back_from(step)
            return self.state()

    def undo(self) -> dict:
        with self.lock:
            if self.steps:
                self.steps.pop()
            return self.state()

    def save(self, body: dict) -> dict:
        with self.lock:
            code = str(body.get("code", "")).strip()
            if not CODE_RE.fullmatch(code):
                raise ValueError("编号要写成 TC-xxx（字母数字和横线），例如 TC-REC-01")
            title = str(body.get("title", "")).strip()
            if not title:
                raise ValueError("请填标题")
            if not self.steps:
                raise ValueError("请先录制至少一个动作或断言")
            pre = [p.strip() for p in str(body.get("preconditions", "")).splitlines() if p.strip()]
            d = self.out_dir / code
            if (d / f"test_{core.slug(code)}.py").exists() and not body.get("overwrite"):
                # 不悄悄覆盖：编号重了多半是忘了改编号（录制页默认编号曾经固定是 TC-REC-01）
                raise ValueError(f"本机已经有 {code} 的录制：换一个编号，或确认覆盖")
            d.mkdir(parents=True, exist_ok=True)
            script = d / f"test_{core.slug(code)}.py"
            script.write_text(core.render_script(code, title, self.steps), encoding="utf-8")
            case = d / "case.json"
            case.write_text(json.dumps(core.render_case(code, title, pre, self.steps), ensure_ascii=False, indent=2), encoding="utf-8")
            return {"script": str(script), "case": str(case), **self.state()}


# 平台前端的本机地址（vite 默认 5273）；别的网页一律不放行
DEFAULT_ORIGINS = ("http://localhost:5273", "http://127.0.0.1:5273")


class Daemon:
    """常驻的录制服务：页面里选哪台手机，就为哪台建一个录制会话。手机必须是 adb 里在线的。"""

    def __init__(self, out_dir: Path, ui_factory, list_devices):
        self.out_dir, self.ui_factory, self.list_devices = out_dir, ui_factory, list_devices
        self.session: Session | None = None
        self.lock = threading.Lock()

    def devices(self) -> dict:
        return {"devices": self.list_devices(), "current": self.session.status() if self.session else None}

    def connect(self, body: dict) -> dict:
        from .devices import pick_device

        with self.lock:
            device = pick_device(self.list_devices(), str(body.get("serial", "")) or None)
            self.session = Session(self.ui_factory(device["serial"]), self.out_dir, device)
            return {"device": device}

    def disconnect(self) -> dict:
        with self.lock:
            self.session = None
            return {}

    def need(self) -> Session:
        if self.session is None:
            raise ValueError("请先在页面里选一台手机")
        return self.session


def make_handler(daemon: Daemon, token: str | None, port: int, origins: tuple[str, ...] = DEFAULT_ORIGINS):
    hosts = {f"127.0.0.1:{port}", f"localhost:{port}"}

    class H(BaseHTTPRequestHandler):
        def log_message(self, *a):  # 不打印请求（里面可能有输入的文字）
            pass

        def _send(self, code: int, body: bytes, ctype: str = "application/json; charset=utf-8"):
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            origin = self.headers.get("Origin")
            if origin in origins:   # 只回显白名单里的来源，不用 *
                self.send_header("Access-Control-Allow-Origin", origin)
                self.send_header("Vary", "Origin")
            self.end_headers()
            self.wfile.write(body)

        def _json(self, code: int, obj):
            self._send(code, json.dumps(obj, ensure_ascii=False).encode())

        def _ok(self) -> bool:
            if self.headers.get("Host") not in hosts:
                self._json(403, {"error": "Host 不对"})
                return False
            origin = self.headers.get("Origin")
            if origin not in origins:   # 没有来源（本机别的程序）和别的网页一律不接受
                self._json(403, {"error": "只接受平台页面的请求；前端不在 5273 端口时，启动时加 --allow-origin"})
                return False
            if self.headers.get("X-Recorder") != "1":
                self._json(403, {"error": "缺少 X-Recorder 请求头"})
                return False
            if token is not None:
                given = self.headers.get("X-Token") or (parse_qs(urlparse(self.path).query).get("t") or [""])[0]
                if not secrets.compare_digest(given, token):
                    self._json(403, {"error": "令牌不对"})
                    return False
            return True

        def do_OPTIONS(self):
            """浏览器跨域预检：只有白名单来源、且 Host 对，才允许带令牌头的请求。"""
            origin = self.headers.get("Origin")
            if origin not in origins or self.headers.get("Host") not in hosts:
                return self._json(403, {"error": "来源不在白名单里"})
            self.send_response(204)
            self.send_header("Access-Control-Allow-Origin", origin)
            self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
            self.send_header("Access-Control-Allow-Headers", "X-Recorder, X-Token, Content-Type")
            self.send_header("Access-Control-Max-Age", "600")
            self.send_header("Vary", "Origin")
            self.end_headers()

        def do_GET(self):
            if not self._ok():
                return
            path = urlparse(self.path).path
            if path == "/api/frame":
                try:
                    data, ctype = daemon.need().frame()
                except ValueError as e:
                    return self._json(400, {"error": str(e)})
                except Exception as e:  # noqa: BLE001  设备命令失败：原始错误给人看
                    return self._json(500, {"error": f"{type(e).__name__}: {e}"})
                return self._send(200, data, ctype)
            routes = {"/api/ping": lambda: {"ok": True}, "/api/devices": daemon.devices,
                      "/api/tree": lambda: daemon.need().tree(), "/api/recordings": lambda: daemon.need().recordings(),
                      "/api/recording": lambda: daemon.need().recording((parse_qs(urlparse(self.path).query).get("code") or [""])[0])}
            if path not in routes:
                return self._json(404, {"error": "没有这个地址"})
            self._guard(routes[path])

        def do_POST(self):
            # 先读完请求体再校验：没读完就回 403 并关连接，对方会收到连接被重置，看不到拒绝原因
            n = int(self.headers.get("Content-Length") or 0)
            if n > MAX_BODY:
                self.close_connection = True
                return self._json(413, {"error": "请求太大"})
            raw = self.rfile.read(n)
            if not self._ok():
                return
            try:
                body = json.loads(raw or b"{}")
            except ValueError:
                return self._json(400, {"error": "请求不是合法 JSON"})
            routes = {"/api/connect": lambda: daemon.connect(body), "/api/disconnect": daemon.disconnect,
                      "/api/act": lambda: daemon.need().act(body), "/api/save": lambda: daemon.need().save(body),
                      "/api/replay": lambda: daemon.need().replay(body), "/api/undo": lambda: daemon.need().undo(),
                      "/api/convert": lambda: daemon.need().convert(body)}
            path = urlparse(self.path).path
            if path not in routes:
                return self._json(404, {"error": "没有这个地址"})
            self._guard(routes[path])

        def _guard(self, fn):
            try:
                self._json(200, fn())
            except ValueError as e:      # 用户输入问题：原样告诉页面
                self._json(400, {"error": str(e)})
            except Exception as e:       # 设备命令失败：原始错误给人看
                self._json(500, {"error": f"{type(e).__name__}: {e}"})

    return H


def serve(daemon: Daemon, port: int = 8765, origins: tuple[str, ...] = DEFAULT_ORIGINS, token: str | None = None) -> None:
    srv = ThreadingHTTPServer(("127.0.0.1", port), make_handler(daemon, token, port, origins))
    print(f"录制服务已启动：http://127.0.0.1:{port}（只接受 {', '.join(origins)} 的请求）", flush=True)
    print("到平台页面的「录制测试」里选手机开始录；Ctrl+C 退出。", flush=True)
    if token:
        print(f"令牌：{token}", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        srv.server_close()
