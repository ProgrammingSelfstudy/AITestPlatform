"""找手机：只读 `adb devices -l`，不碰手机上正在跑的东西。"""
from __future__ import annotations

import subprocess


def parse_adb_devices(out: str) -> list[dict]:
    """解析 `adb devices -l` 的输出：每台返回 serial / state / model。"""
    found = []
    for line in out.splitlines()[1:]:
        parts = line.split()
        if len(parts) < 2 or parts[0].startswith("*"):
            continue
        info = dict(p.split(":", 1) for p in parts[2:] if ":" in p)
        found.append({"serial": parts[0], "state": parts[1], "model": info.get("model", "")})
    return found


def list_devices() -> list[dict]:
    try:
        out = subprocess.run(["adb", "devices", "-l"], capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise RuntimeError(f"无法运行 adb：{e}") from e
    if out.returncode != 0:
        raise RuntimeError(f"adb devices 失败：{out.stderr.strip() or out.stdout.strip()}")
    return parse_adb_devices(out.stdout)


def pick_device(devices: list[dict], wanted: str | None = None) -> dict:
    """选定设备：指定了序列号就必须在线；没指定则要求恰好一台在线，否则列出来让人选（不替人猜）。"""
    online = [d for d in devices if d["state"] == "device"]
    if wanted:
        hit = next((d for d in devices if d["serial"] == wanted), None)
        if hit is None or hit["state"] != "device":
            state = "没有找到" if hit is None else f"状态是 {hit['state']}（需要在手机上允许 USB 调试）"
            raise RuntimeError(f"设备 {wanted} {state}")
        return hit
    if not online:
        raise RuntimeError("没有找到在线的手机：请检查数据线和 USB 调试" + (f"（有设备但状态不对：{devices}）" if devices else ""))
    if len(online) > 1:
        raise RuntimeError("找到多台手机，请用 --serial 指定一台：" + "、".join(f"{d['serial']}({d['model']})" for d in online))
    return online[0]
