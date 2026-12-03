import pytest


@pytest.mark.case("TC-REC-01")
def test_tc_rec_01(ui):
    # 退出登录账号（录制生成，登录和开房由 setup 保证，脚本里不放凭证）
    # 步骤 1：点击「Party / Party」
    ui.tap("Party / Party")
    # 步骤 2：点击「Mine / Mine」
    ui.tap("Mine / Mine")
    # 步骤 3：点击「Settings」
    ui.tap("Settings", offset=(0.9333, 0.5))
    # 步骤 4：点击「Log out」
    ui.tap("Log out")
    # 步骤 5：点击「Confirm」
    ui.tap("Confirm")
