"""关房：房主点 Close；不是房主（菜单里只有 Exit）就退出房间；退不出去必须报失败，不能当成功。"""
import pytest

from hafa_automation import setup_env
from tests.conftest import FakeDev, el


def _pages(exit_leads_home: bool):
    return {
        "room": [el("No.2")],
        "menu": [el("RoomMoreMenu"), el("Report"), el("Block"), el("Minimize"), el("Exit")],
        "home": [el("Recommend"), el("Message / Message")],
    }


def _dev(exit_leads_home: bool) -> FakeDev:
    def on_tap(cur, x, y, dev):
        if cur == "room":
            return "menu"          # 点右上角 … 打开菜单
        if cur == "menu":
            return "home" if exit_leads_home else "menu"   # 点 Exit
        return cur

    return FakeDev(_pages(exit_leads_home), "room", on_tap=on_tap)


def test_别人的房间只有_exit_也能退出(install, monkeypatch):
    dev = install(_dev(True))
    # tap_text 在假设备上按文字找元素并点击
    setup_env.close_room()
    assert dev.cur == "home"


def test_退出后没回到首页要报失败(install):
    install(_dev(False))
    with pytest.raises(SystemExit):
        setup_env.close_room()


def test_关房弹的是离开房间确认也能点确认(install):
    pages = {
        "room": [el("No.2")],
        "menu": [el("RoomMoreMenu"), el("Close")],
        "leave": [el("Leave the room?"), el("Confirm"), el("Cancel")],
        "home": [el("Recommend"), el("Message / Message")],
    }
    nxt = {"room": "menu", "menu": "leave", "leave": "home"}
    dev = install(FakeDev(pages, "room", on_tap=lambda cur, x, y, d: nxt.get(cur, cur)))
    setup_env.close_room()
    assert dev.cur == "home"


def test_open_room_参数会在登录后开播(install, monkeypatch):
    calls = []
    monkeypatch.setattr(setup_env, "ensure_awake", lambda: None)
    monkeypatch.setattr(setup_env, "ensure_account", lambda *a, **k: calls.append("account"))
    monkeypatch.setattr(setup_env, "go_home", lambda: calls.append("home"))
    monkeypatch.setattr(setup_env, "close_room", lambda: calls.append("close"))
    monkeypatch.setattr(setup_env, "open_room", lambda: calls.append("open"))
    code = setup_env.main(["--case", "GEN-X-01", "--account-id", "a1", "--open-room"])
    assert code == 0 and calls == ["account", "home", "close", "open"], calls
    calls.clear()
    assert setup_env.main(["--case", "GEN-X-01", "--account-id", "a1"]) == 0 and calls == ["account"], calls


def test_麦位都有人时也认得出在房间里_登录后自动进房会先退出房间():
    # 三星实测：登录后 App 自动回到上次的房间，2～4 号麦位有人，页面上只有 No.5 以后
    from hafa_automation import ui as uimod

    room = [el("Close"), el("virgin / ID:1078075"), el("Announcement"), el("No.5"), el("No.6"), el("Chat"), el("Game")]
    home = [el("Recommend"), el("Message / Message")]
    original = uimod.page_labels
    try:
        uimod.page_labels = lambda: [e.description for e in room]
        assert setup_env.in_room()
        uimod.page_labels = lambda: [e.description for e in home]
        assert not setup_env.in_room()
        uimod.page_labels = lambda: ["Announcement: Welcome!", "Chat"]
        assert setup_env.in_room()
    finally:
        uimod.page_labels = original
