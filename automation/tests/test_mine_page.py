"""进入 Mine 页的判断：不同账号的 Mine 页文字不一样，不能只认「Following」。"""
from hafa_automation import setup_env, ui


def test_没有_following_的_mine_页也算进了(monkeypatch):
    # 真机上出现过：这个账号的 Mine 页有 Wallet、Backpack、Level，但页面上没有「Following」
    monkeypatch.setattr(ui, "page_text", lambda: "Wallet / 2,001,284,667 Backpack Level / Lv6 Family Check-in Tasks Hafa Center")
    assert not ui.has("Following")
    assert ui.wait_for_any(setup_env.MINE_PAGE_MARKERS, timeout=1)


def test_不是_mine_页就不算(monkeypatch):
    monkeypatch.setattr(ui, "page_text", lambda: "Welcome to Hafa Google Facebook Email Login")
    assert not ui.wait_for_any(setup_env.MINE_PAGE_MARKERS, timeout=1)


def test_退出登录按_settings_元素定位而不是写死坐标(install):
    """Mine 页布局因账号不同上下偏移：齿轮要点 Settings 整行的最右侧，而不是 (650,158)（曾点到 Wallet）。"""
    from tests.conftest import FakeDev, el

    def on_tap(cur, x, y, dev):
        if cur == "mine" and abs(x - 672) <= 20 and 400 <= y <= 460:   # 只有齿轮小图标（行右端往里 48px，约 ±20px）才响应
            return "settings"
        if cur == "mine" and y < 300 and x > 600:   # 旧的写死坐标 (650,158) 会落在这里，点到 Wallet
            return "wallet"
        return cur

    pages = {
        "mine": [el("Mine / Mine"), el("Following"), el("Settings", bounds=(0, 400, 720, 460))],
        "settings": [el("Log out")],
        "wallet": [el("Top-Up")],
    }
    dev = install(FakeDev(pages, "mine", on_tap=on_tap))
    # logout 的后续步骤（确认等）不是这里要测的，只看点完 Settings 后是否进了设置页
    try:
        setup_env.logout()
    except SystemExit:
        pass
    assert dev.cur != "wallet", "不能点到 Wallet"
    assert abs(dev.taps[1][0] - 672) <= 20 and 400 <= dev.taps[1][1] <= 460, dev.taps


def test_wallet_页不能当成_mine_页(monkeypatch):
    # 真机上出现过：App 停在 Wallet（充值）页，页面上有「Wallet」字样，旧的判断把它当成了 Mine 页
    monkeypatch.setattr(ui, "page_text", lambda: "Wallet Gold Coin Balance 0 Top-Up 4,000 / $0.79 User Recharge Agreement")
    assert not ui.wait_for_any(setup_env.MINE_PAGE_MARKERS, timeout=1)


def test_退出登录时误停在_wallet_页_先退出来再继续(install):
    from tests.conftest import FakeDev, el

    def on_tap(cur, x, y, dev):
        if cur == "mine" and abs(x - 672) <= 20 and 400 <= y <= 460:
            return "settings"
        if cur == "settings" and y == 500:     # Log out
            return "confirm"
        return cur

    def on_back(cur, dev):
        return "mine" if cur == "wallet" else cur

    pages = {
        "wallet": [el("Wallet"), el("Gold Coin Balance\n0"), el("Top-Up")],
        "mine": [el("Mine / Mine", bounds=(500, 1500, 720, 1600)), el("Following"), el("Backpack"),
                 el("Settings", bounds=(0, 400, 720, 460))],
        "settings": [el("Log out", bounds=(0, 480, 720, 520))],
        "confirm": [el("Are you sure you want to log out of this account?"), el("Confirm", bounds=(300, 800, 420, 860))],
    }
    dev = install(FakeDev(pages, "wallet", on_tap=on_tap, on_back=on_back))
    try:
        setup_env.logout()
    except SystemExit:
        pass
    assert dev.backs >= 1, "先要从 Wallet 页退出来"
    assert dev.cur != "wallet"


def test_mine_页滚动在下面_先滑回顶部再点齿轮(install):
    """真机上出现过：Mine 页保留着上次的滚动位置，顶部的 Settings 行不在控件树里，旧代码退回写死坐标点到了别处。"""
    from tests.conftest import FakeDev, el

    class ScrollDev(FakeDev):
        def swipe(self, direction, scale=0.6):
            if direction == "down" and self.cur == "mine_scrolled":
                self.cur = "mine_top"

    def on_tap(cur, x, y, dev):
        if cur == "mine_top" and abs(x - 672) <= 20 and 400 <= y <= 460:
            return "settings"
        return cur

    pages = {
        "mine_scrolled": [el("Mine / Mine", bounds=(500, 1500, 720, 1600)), el("Wallet"), el("Backpack"), el("Hafa Center")],
        "mine_top": [el("Mine / Mine", bounds=(500, 1500, 720, 1600)), el("Following"), el("Backpack"),
                     el("Settings", bounds=(0, 400, 720, 460))],
        "settings": [el("Log out", bounds=(0, 480, 720, 520))],
    }
    dev = install(ScrollDev(pages, "mine_scrolled", on_tap=on_tap))
    try:
        setup_env.logout()
    except SystemExit:
        pass
    assert dev.cur in ("settings", "confirm") or any(abs(x - 672) <= 20 for x, _ in dev.taps), dev.taps
    assert not any(t == (650, 158) for t in dev.taps), "不能盲点写死的坐标"
