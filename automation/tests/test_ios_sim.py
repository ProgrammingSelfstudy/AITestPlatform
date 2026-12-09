"""iOS 模拟器设备层：元素树解析、坐标换算、WDA 端口（不连模拟器）。"""
from hafa_automation.device.ios_sim import parse_source, png_size, wda_port

SOURCE = """<?xml version="1.0" encoding="UTF-8"?><AppiumAUT>
<XCUIElementTypeApplication name="Safari" label="Safari" visible="true" x="0" y="0" width="402" height="874" traits="">
 <XCUIElementTypeOther visible="true" x="0" y="0" width="402" height="874" traits="">
  <XCUIElementTypeOther visible="true" x="0" y="-99937" width="1" height="1" traits=""/>
  <XCUIElementTypeStaticText value="Welcome to Hafa" name="Welcome to Hafa" label="Welcome to Hafa" visible="true" x="118" y="372" width="165" height="24" traits="StaticText"/>
  <XCUIElementTypeButton name="Email Login" label="Email Login" visible="true" x="24" y="620" width="354" height="50" traits="Button"/>
  <XCUIElementTypeTextField label="Enter your email" visible="true" x="24" y="300" width="354" height="50" traits=""/>
  <XCUIElementTypeSecureTextField label="Password" value="••••" visible="true" x="24" y="360" width="354" height="50" traits=""/>
  <XCUIElementTypeButton name="Hidden" label="Hidden" visible="false" x="0" y="0" width="50" height="50" traits="Button"/>
 </XCUIElementTypeOther>
</XCUIElementTypeApplication></AppiumAUT>"""


def test_元素树按截图像素给位置_跳过看不见和屏幕外的():
    els = {e.description: e for e in parse_source(SOURCE, 3.0)}
    assert "Hidden" not in els
    assert els["Welcome to Hafa"].text == "" and not els["Welcome to Hafa"].clickable
    login = els["Email Login"]
    assert login.clickable and login.bounds == (72, 1860, 1134, 2010)
    assert login.center == (603, 1935)


def test_输入框的提示文字和密码框():
    els = {e.description: e for e in parse_source(SOURCE, 3.0)}
    assert els["Enter your email"].hint == "Enter your email" and els["Enter your email"].clickable
    pwd = els["Password"]
    assert pwd.sensitive_input and pwd.hint == "" and pwd.text == "••••"


def test_wda_端口和_rust_一致():
    # 同一台模拟器 Rust 和 Python 必须用同一个 WebDriverAgent 端口
    assert wda_port("58970FBD-A644-419F-8933-A70E01C81397") == 8178


def test_png_宽高():
    head = b"\x89PNG\r\n\x1a\n" + b"\x00\x00\x00\x0dIHDR" + (1206).to_bytes(4, "big") + (2622).to_bytes(4, "big")
    assert png_size(head) == (1206, 2622)
    assert png_size(b"nope") is None
