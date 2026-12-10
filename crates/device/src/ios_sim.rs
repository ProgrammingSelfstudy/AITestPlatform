//! iOS 模拟器（第一期只做 Safari 里的网页）。
//!
//! - 点按、滑动、输入、读元素树、截图走 Appium（XCUITest 驱动，W3C WebDriver 接口），默认 `http://127.0.0.1:4723`，
//!   可用 `HAFA_APPIUM_URL` 改；会话在第一次用到时建立（Safari），`newCommandTimeout` 到了 Appium 自己回收。
//! - 打开链接、启动 / 关闭 Safari、列出模拟器走 `xcrun simctl`，不依赖 Appium 会话。
//! - 坐标：Appium 用「点」，截图是像素。对外（元素位置、点按坐标）一律用**截图像素**，和安卓保持一致，
//!   进出 Appium 时按缩放倍数换算（截图宽 / 窗口宽，iPhone 16 Pro 是 3）。
//! - Hafa 网页是 Flutter 写的：刚打开时只有一个铺满页面的「Enable accessibility」按钮，点了元素才出来。
//!   [`IosSim::dump`] 看到它就自动点一次再重读。

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::api::DeviceApi;
use crate::{max_attempts, norm, Bounds, DeviceEntry, DeviceError, Element, Result};

/// iOS 模拟器里的 Safari。
pub const SAFARI: &str = "com.apple.mobilesafari";
/// Flutter 网页打开无障碍元素的按钮
pub const FLUTTER_ENABLE_A11Y: &str = "Enable accessibility";
/// Hafa 登录页的环境开关：写「切到 debug」说明当前是正式环境，写「切到 release」说明已经是测试环境
pub const SWITCH_TO_DEBUG: &str = "Switch to debug environment";
pub const SWITCH_TO_RELEASE: &str = "Switch to release environment";

/// 页面当前在哪个后端环境（从登录页的环境开关看出来）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HafaEnv {
    Test,
    Production,
    /// 页面上没有环境开关（不在登录页，或者不是 Hafa）
    Unknown,
}

pub fn hafa_env(els: &[Element]) -> HafaEnv {
    if els.iter().any(|e| e.desc == SWITCH_TO_RELEASE) {
        HafaEnv::Test
    } else if els.iter().any(|e| e.desc == SWITCH_TO_DEBUG) {
        HafaEnv::Production
    } else {
        HafaEnv::Unknown
    }
}

/// 在网页里点 Flutter 的无障碍占位元素：点击要落在它的正中心，Flutter 才认（按坐标点不行）。
const ENABLE_FLUTTER_A11Y_JS: &str = "var p=document.querySelector('flt-semantics-placeholder'); if(!p) return false; var r=p.getBoundingClientRect(); p.dispatchEvent(new MouseEvent('click',{clientX:r.left+r.width/2,clientY:r.top+r.height/2,bubbles:true,cancelable:true})); return true;";
const DEFAULT_APPIUM: &str = "http://127.0.0.1:4723";

pub struct IosSim {
    udid: String,
    appium: String,
    http: reqwest::Client,
    /// (会话 id, 缩放倍数)
    session: Mutex<Option<(String, f64)>>,
}

fn cmd_err(cmd: &str, code: Option<i32>, stderr: impl Into<String>) -> DeviceError {
    DeviceError::Command { cmd: cmd.into(), code, stderr: stderr.into() }
}

/// 跑一条 `xcrun simctl …`，失败时原样带出 stderr。
async fn simctl(args: &[&str]) -> Result<String> {
    let out = Command::new("xcrun").arg("simctl").args(args).output().await?;
    if !out.status.success() {
        return Err(cmd_err(&format!("xcrun simctl {}", args.join(" ")), out.status.code(), String::from_utf8_lossy(&out.stderr).trim().to_string()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Deserialize)]
struct SimList {
    devices: std::collections::BTreeMap<String, Vec<SimDevice>>,
}

#[derive(Deserialize)]
struct SimDevice {
    udid: String,
    name: String,
    state: String,
    #[serde(rename = "isAvailable", default)]
    is_available: bool,
}

/// 一台已启动的模拟器：udid、机型名、系统版本（如 `18.0`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootedSim {
    pub udid: String,
    pub name: String,
    pub os_version: Option<String>,
}

/// 解析 `xcrun simctl list devices booted -j`：只要已启动、可用的 iPhone / iPad。
pub fn parse_booted(json_text: &str) -> Vec<BootedSim> {
    let Ok(list) = serde_json::from_str::<SimList>(json_text) else { return vec![] };
    let mut out = vec![];
    for (runtime, devices) in list.devices {
        // com.apple.CoreSimulator.SimRuntime.iOS-18-0 -> 18.0
        let os = runtime.rsplit_once(".iOS-").map(|(_, v)| v.replace('-', "."));
        if os.is_none() {
            continue; // watchOS / tvOS / visionOS 不登记
        }
        for d in devices.into_iter().filter(|d| d.state == "Booted" && d.is_available) {
            out.push(BootedSim { udid: d.udid, name: d.name, os_version: os.clone() });
        }
    }
    out
}

/// 本机已启动的 iOS 模拟器。没装 Xcode 时返回空，不报错（节点照样能跑安卓）。
pub async fn list_booted() -> Vec<BootedSim> {
    match simctl(&["list", "devices", "booted", "-j"]).await {
        Ok(text) => parse_booted(&text),
        Err(_) => vec![],
    }
}

/// 设备列表里的写法，和 adb 的 [`DeviceEntry`] 一致。
pub fn as_entry(s: &BootedSim) -> DeviceEntry {
    DeviceEntry { serial: s.udid.clone(), state: "device".into(), model: Some(s.name.clone()) }
}

/// 把 XCUITest 的页面源码（`/source`，单位是点）解析成元素列表（单位换成截图像素）。
/// 看不见的、不在屏幕上的（Flutter 会把节点放到 y=-99937）、没有任何文字又不可点的容器都不要。
pub fn parse_source(xml: &str, scale: f64) -> Result<Vec<Element>> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| DeviceError::Xml(e.to_string()))?;
    let num = |n: &roxmltree::Node, k: &str| n.attribute(k).and_then(|v| v.parse::<f64>().ok());
    let px = |v: f64| (v * scale).round() as i32;
    Ok(doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name().starts_with("XCUIElementType"))
        .filter(|n| n.attribute("visible") != Some("false"))
        .filter_map(|n| {
            let (x, y, w, h) = (num(&n, "x")?, num(&n, "y")?, num(&n, "width")?, num(&n, "height")?);
            if w <= 1.0 || h <= 1.0 || y + h <= 0.0 || x + w <= 0.0 {
                return None;
            }
            let class = n.tag_name().name().trim_start_matches("XCUIElementType").to_string();
            let label = norm(n.attribute("label").unwrap_or(""));
            let name = norm(n.attribute("name").unwrap_or(""));
            let value = norm(n.attribute("value").unwrap_or(""));
            let traits = n.attribute("traits").unwrap_or("");
            let clickable = matches!(class.as_str(), "Button" | "Link" | "Cell" | "TextField" | "SecureTextField" | "SearchField" | "Switch" | "Image")
                && (traits.contains("Button") || traits.contains("Link") || class.contains("Field") || class == "Cell" || class == "Switch");
            // 可读标签：label 优先，没有再用 name；value 和标签不同时（如输入框里的内容）放进 text
            let desc = if !label.is_empty() { label } else { name.clone() };
            let text = if value != desc { value } else { String::new() };
            if desc.is_empty() && text.is_empty() && !clickable {
                return None;
            }
            Some(Element {
                desc,
                text,
                class,
                resource_id: name,
                bounds: Bounds { left: px(x), top: px(y), right: px(x + w), bottom: px(y + h) },
                clickable,
                enabled: n.attribute("enabled") != Some("false") && !traits.contains("NotEnabled"),
                scrollable: traits.contains("Adjustable") || n.tag_name().name() == "XCUIElementTypeScrollView",
            })
        })
        .collect())
}

/// Flutter 网页还没打开无障碍元素：页面上能读的只有那一个按钮。
pub fn needs_flutter_a11y(els: &[Element]) -> Option<&Element> {
    els.iter().find(|e| e.desc == FLUTTER_ENABLE_A11Y && e.clickable)
}

/// Appium 在不在：`GET /status` 回 `ready: true`。
async fn appium_ready(http: &reqwest::Client, base: &str) -> bool {
    match http.get(format!("{base}/status")).timeout(Duration::from_secs(3)).send().await {
        Ok(r) => r.json::<Value>().await.is_ok_and(|v| v["value"]["ready"].as_bool() == Some(true)),
        Err(_) => false,
    }
}

/// 确保本机的 Appium 在跑：在跑就复用；没跑就在 127.0.0.1 上拉起一个（只监听本机），最多等 30 秒。
/// 只处理默认的本机地址；`HAFA_APPIUM_URL` 指到别处时只检查不拉起。
pub async fn ensure_appium() -> Result<()> {
    // 两台模拟器同时开跑时只拉起一个 Appium：后到的等前一个检查完再看
    static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _starting = STARTING.lock().await;
    let base = std::env::var("HAFA_APPIUM_URL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_APPIUM.into());
    let base = base.trim_end_matches('/').to_string();
    let http = reqwest::Client::new();
    if appium_ready(&http, &base).await {
        return Ok(());
    }
    if base != DEFAULT_APPIUM {
        return Err(cmd_err("Appium /status", None, format!("{base} 上的 Appium 没有响应")));
    }
    let log = std::env::temp_dir().join("hafa-appium.log");
    let log_file = std::fs::OpenOptions::new().create(true).append(true).open(&log)?;
    Command::new("appium")
        .args(["--address", "127.0.0.1", "--port", "4723"])
        .stdin(std::process::Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file)
        .spawn()
        .map_err(|e| cmd_err("appium", None, format!("拉起 Appium 失败（没装？先 npm i -g appium 并 appium driver install xcuitest）：{e}")))?;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if appium_ready(&http, &base).await {
            return Ok(());
        }
    }
    Err(cmd_err("appium", None, format!("Appium 30 秒内没有就绪，日志在 {}", log.display())))
}

/// 每台模拟器固定一个 WebDriverAgent 端口（8100～8199），两台同时跑不会撞。
pub fn wda_port(udid: &str) -> u16 {
    let sum = udid.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(u32::from(b)));
    8100 + (sum % 100) as u16
}

/// 模拟器只留英文键盘：中文系统默认拼音输入法会把「.」换成「。」，邮箱、网址就输错了。
/// 只改键盘列表，系统语言不动。已经是英文键盘就不写。
pub async fn ensure_english_keyboard(udid: &str) -> Result<()> {
    const EN: &str = "en_US@sw=QWERTY;hw=Automatic";
    let current = simctl(&["spawn", udid, "defaults", "read", "-g", "AppleKeyboards"]).await.unwrap_or_default();
    let first = current.split('"').nth(1).unwrap_or_default();
    if first == EN && !current.contains("Pinyin") {
        return Ok(());
    }
    simctl(&["spawn", udid, "defaults", "write", "-g", "AppleKeyboards", "-array", EN, "emoji@sw=Emoji"]).await?;
    Ok(())
}

/// 不建 Appium 会话、只用 simctl 截一张图，读出屏幕像素尺寸（给执行员的提示用）。
pub async fn screen_pixels(udid: &str) -> Result<(i32, i32)> {
    let path = std::env::temp_dir().join(format!("hafa-sim-{udid}-{}.png", std::process::id()));
    let path_s = path.to_string_lossy().into_owned();
    let result = simctl(&["io", udid, "screenshot", &path_s]).await;
    let bytes = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    result?;
    let (w, h) = png_size(&bytes?).ok_or_else(|| cmd_err("xcrun simctl io screenshot", None, "截图不是 PNG"))?;
    Ok((w as i32, h as i32))
}

/// PNG 文件头里的宽高。
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    Some((u32::from_be_bytes(png[16..20].try_into().ok()?), u32::from_be_bytes(png[20..24].try_into().ok()?)))
}

impl IosSim {
    pub fn new(udid: impl Into<String>) -> Self {
        let appium = std::env::var("HAFA_APPIUM_URL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_APPIUM.into());
        Self {
            udid: udid.into(),
            appium: appium.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder().timeout(Duration::from_secs(120)).build().expect("reqwest client"),
            session: Mutex::new(None),
        }
    }

    pub fn udid(&self) -> &str {
        &self.udid
    }

    /// 发一个 WebDriver 请求，返回 `value`。失败时带出 Appium 的原始报错。
    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.call_timeout(method, path, body, None).await
    }

    /// 同 [`Self::call`]，`timeout` 覆盖客户端默认的 120 秒（新建会话第一次要编译 WebDriverAgent，要几分钟）。
    async fn call_timeout(&self, method: reqwest::Method, path: &str, body: Option<Value>, timeout: Option<Duration>) -> Result<Value> {
        let url = format!("{}{}", self.appium, path);
        let mut req = self.http.request(method.clone(), &url);
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        if let Some(b) = &body {
            req = req.json(b);
        }
        let what = format!("Appium {method} {path}");
        let resp = req.send().await.map_err(|e| cmd_err(&what, None, format!("连不上 Appium（{}）：{e}。请先在这台 Mac 上运行 appium", self.appium)))?;
        let status = resp.status();
        let v: Value = resp.json().await.map_err(|e| cmd_err(&what, Some(status.as_u16() as i32), format!("回包不是 JSON：{e}")))?;
        if !status.is_success() {
            let msg = v["value"]["message"].as_str().or(v["value"]["error"].as_str()).unwrap_or("").to_string();
            return Err(cmd_err(&what, Some(status.as_u16() as i32), msg));
        }
        Ok(v["value"].clone())
    }

    /// 当前会话；没有就新建一个 Safari 会话，切到原生上下文，算好缩放倍数。
    async fn session(&self) -> Result<(String, f64)> {
        let mut guard = self.session.lock().await;
        if let Some(s) = guard.as_ref() {
            return Ok(s.clone());
        }
        let caps = json!({"capabilities": {"alwaysMatch": {
            "platformName": "iOS",
            "appium:automationName": "XCUITest",
            "appium:udid": self.udid,
            // 不用 browserName=Safari：那种会话每次新建都会重启 Safari（开无痕标签页），前置准备切好的测试环境和登录状态全丢。
            // 按 App 附着到已经开着的 Safari，不重启、不清数据；includeSafariInWebviews 让网页上下文还能用
            "appium:bundleId": SAFARI,
            "appium:forceAppLaunch": false,
            "appium:shouldTerminateApp": false,
            "appium:noReset": true,
            "appium:includeSafariInWebviews": true,
            // 一次执行内的空闲上限；执行结束不用专门关，到时 Appium 自己回收
            "appium:newCommandTimeout": 300,
            // 第一次要编译 WebDriverAgent，要几分钟
            "appium:wdaLaunchTimeout": 480000,
            // 两台模拟器同时跑时各用各的 WebDriverAgent 端口
            "appium:wdaLocalPort": wda_port(&self.udid),
        }}});
        // 同一台模拟器上残留的旧会话（上一步的前置准备、崩掉的进程）会和新会话抢同一个 WebDriverAgent 端口
        self.drop_stale_sessions().await;
        // 和 wdaLaunchTimeout（8 分钟）对齐，再留些余量
        let v = self.call_timeout(reqwest::Method::POST, "/session", Some(caps), Some(Duration::from_secs(600))).await?;
        let id = v["sessionId"].as_str().ok_or_else(|| cmd_err("Appium POST /session", None, "回包里没有 sessionId"))?.to_string();
        let init = async {
            self.call(reqwest::Method::POST, &format!("/session/{id}/context"), Some(json!({"name": "NATIVE_APP"}))).await?;
            let rect = self.call(reqwest::Method::GET, &format!("/session/{id}/window/rect"), None).await?;
            let width_pt = rect["width"].as_f64().filter(|w| *w > 0.0).unwrap_or(1.0);
            let shot = self.raw_screenshot(&id).await?;
            let (w_px, _) = png_size(&shot).ok_or_else(|| cmd_err("Appium screenshot", None, "截图不是 PNG"))?;
            Ok::<f64, DeviceError>((f64::from(w_px) / width_pt).max(1.0))
        };
        let scale = match init.await {
            Ok(scale) => scale,
            Err(e) => {
                // 会话建好了但没初始化完：删掉，不留着占 WebDriverAgent
                let _ = self.call(reqwest::Method::DELETE, &format!("/session/{id}"), None).await;
                return Err(e);
            }
        };
        *guard = Some((id.clone(), scale));
        Ok((id, scale))
    }

    /// 删掉 Appium 上属于这台模拟器的所有会话（拿不到列表就算了，不影响新建）。
    async fn drop_stale_sessions(&self) {
        let Ok(list) = self.call_timeout(reqwest::Method::GET, "/appium/sessions", None, Some(Duration::from_secs(10))).await else { return };
        for s in list.as_array().into_iter().flatten() {
            let caps = &s["capabilities"];
            let udid = caps["udid"].as_str().or(caps["appium:udid"].as_str());
            if let (Some(id), Some(udid)) = (s["id"].as_str(), udid) {
                if udid == self.udid {
                    let _ = self.call_timeout(reqwest::Method::DELETE, &format!("/session/{id}"), None, Some(Duration::from_secs(60))).await;
                }
            }
        }
    }

    async fn raw_screenshot(&self, id: &str) -> Result<Vec<u8>> {
        let v = self.call(reqwest::Method::GET, &format!("/session/{id}/screenshot"), None).await?;
        let b64 = v.as_str().ok_or_else(|| cmd_err("Appium screenshot", None, "回包里没有图片"))?;
        base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| cmd_err("Appium screenshot", None, e.to_string()))
    }

    async fn source_elements(&self) -> Result<Vec<Element>> {
        let (id, scale) = self.session().await?;
        let v = self.call(reqwest::Method::GET, &format!("/session/{id}/source"), None).await?;
        parse_source(v.as_str().unwrap_or(""), scale)
    }

    /// 一串手指动作（单位：截图像素）：按下、经过各点、抬起。
    async fn touch(&self, points: &[(i32, i32)], move_ms: u32, hold_ms: u32) -> Result<()> {
        let (id, scale) = self.session().await?;
        let pt = |v: i32| (f64::from(v) / scale).round() as i64;
        let mut acts = vec![json!({"type": "pointerMove", "duration": 0, "x": pt(points[0].0), "y": pt(points[0].1)}), json!({"type": "pointerDown", "button": 0})];
        acts.push(json!({"type": "pause", "duration": hold_ms}));
        for p in &points[1..] {
            acts.push(json!({"type": "pointerMove", "duration": move_ms, "x": pt(p.0), "y": pt(p.1)}));
        }
        acts.push(json!({"type": "pointerUp", "button": 0}));
        let body = json!({"actions": [{"type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": acts}]});
        self.call(reqwest::Method::POST, &format!("/session/{id}/actions"), Some(body)).await?;
        Ok(())
    }

    /// 在网页里执行一段脚本（切到 Safari 的网页上下文，执行完切回原生上下文）。
    async fn exec_web(&self, script: &str) -> Result<Value> {
        let (id, _) = self.session().await?;
        let contexts = self.call(reqwest::Method::GET, &format!("/session/{id}/contexts"), None).await?;
        let web = contexts.as_array().and_then(|a| a.iter().rev().filter_map(|c| c.as_str()).find(|c| c.starts_with("WEBVIEW")).map(str::to_string))
            .ok_or_else(|| cmd_err("Appium contexts", None, "Safari 里没有可用的网页"))?;
        self.call(reqwest::Method::POST, &format!("/session/{id}/context"), Some(json!({"name": web}))).await?;
        let result = self.call(reqwest::Method::POST, &format!("/session/{id}/execute/sync"), Some(json!({"script": script, "args": []}))).await;
        self.call(reqwest::Method::POST, &format!("/session/{id}/context"), Some(json!({"name": "NATIVE_APP"}))).await?;
        result
    }

    /// 清掉网页的登录状态：删 cookie、清 localStorage / sessionStorage，然后重新加载页面。
    /// 这样每条用例都从「未登录、正式环境」开始，再由 `ensure_hafa_test_env` 切到测试环境。
    pub async fn reset_web_state(&self) -> Result<()> {
        let (id, _) = self.session().await?;
        let contexts = self.call(reqwest::Method::GET, &format!("/session/{id}/contexts"), None).await?;
        let web = contexts.as_array().and_then(|a| a.iter().rev().filter_map(|c| c.as_str()).find(|c| c.starts_with("WEBVIEW")).map(str::to_string))
            .ok_or_else(|| cmd_err("Appium contexts", None, "Safari 里没有可用的网页"))?;
        self.call(reqwest::Method::POST, &format!("/session/{id}/context"), Some(json!({"name": web}))).await?;
        let cookies = self.call(reqwest::Method::DELETE, &format!("/session/{id}/cookie"), None).await;
        let storage = self.call(reqwest::Method::POST, &format!("/session/{id}/execute/sync"),
            Some(json!({"script": "localStorage.clear(); sessionStorage.clear(); setTimeout(function(){location.reload();}, 50); return true;", "args": []}))).await;
        self.call(reqwest::Method::POST, &format!("/session/{id}/context"), Some(json!({"name": "NATIVE_APP"}))).await?;
        cookies?;
        storage?;
        tokio::time::sleep(Duration::from_secs(6)).await;
        Ok(())
    }

    /// 打开 Flutter 网页的无障碍元素（页面元素才会出现在元素树里）。
    pub async fn enable_flutter_a11y(&self) -> Result<()> {
        self.exec_web(ENABLE_FLUTTER_A11Y_JS).await.map(|_| ())
    }

    /// 点一个元素（按文字标签找，用 XCUITest 的元素点击）。Hafa 的环境开关只认这种点击，按坐标点没反应。
    async fn click_label(&self, label: &str) -> Result<()> {
        let (id, _) = self.session().await?;
        let found = self.call(reqwest::Method::POST, &format!("/session/{id}/element"), Some(json!({"using": "accessibility id", "value": label}))).await?;
        let el = found.as_object().and_then(|o| o.values().next()).and_then(|v| v.as_str()).ok_or_else(|| cmd_err("Appium element", None, format!("找不到「{label}」")))?.to_string();
        self.call(reqwest::Method::POST, &format!("/session/{id}/element/{el}/click"), Some(json!({}))).await?;
        Ok(())
    }

    /// 确保 Hafa 网页在**测试环境**：打开后默认是正式环境，登录页上写着「Switch to debug environment」，点它切到测试环境
    /// （页面会重新加载，结果存在 Safari 里）。切完再读一次确认；确认不了就返回错误，调用方不能继续执行用例。
    pub async fn ensure_hafa_test_env(&self) -> Result<()> {
        for _ in 0..max_attempts() {
            let els = self.dump().await?;
            match hafa_env(&els) {
                HafaEnv::Test => return Ok(()),
                HafaEnv::Production => {
                    self.click_label(SWITCH_TO_DEBUG).await?;
                    // 切换后页面重新加载，要等它加载完
                    tokio::time::sleep(Duration::from_secs(8)).await;
                }
                HafaEnv::Unknown => tokio::time::sleep(Duration::from_secs(3)).await,
            }
        }
        Err(cmd_err("切换到测试环境", None, format!("没能确认页面在测试环境（登录页上要能看到「{SWITCH_TO_RELEASE}」）")))
    }

    /// 结束这次的 Appium 会话（前置准备用完就关，执行员的设备服务会自己再建）。
    pub async fn close_session(&self) {
        if let Some((id, _)) = self.session.lock().await.take() {
            let _ = self.call(reqwest::Method::DELETE, &format!("/session/{id}"), None).await;
        }
    }

    /// 在模拟器里用 Safari 打开链接（不需要 Appium 会话）。
    pub async fn open_url(&self, url: &str) -> Result<()> {
        simctl(&["openurl", &self.udid, url]).await.map(|_| ())
    }
}

#[async_trait]
impl DeviceApi for IosSim {
    async fn dump(&self) -> Result<Vec<Element>> {
        let mut last = vec![];
        for attempt in 0..max_attempts() {
            let els = self.source_elements().await?;
            if needs_flutter_a11y(&els).is_some() {
                self.enable_flutter_a11y().await?;
                tokio::time::sleep(Duration::from_millis(1500)).await;
                continue;
            }
            if !els.is_empty() {
                return Ok(els);
            }
            last = els;
            if attempt + 1 < max_attempts() {
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
        }
        if last.is_empty() {
            return Err(DeviceError::EmptyDump { attempts: max_attempts(), diag: "Appium /source 没有可读的元素".into() });
        }
        Ok(last)
    }

    async fn screenshot(&self) -> Result<Vec<u8>> {
        let (id, _) = self.session().await?;
        self.raw_screenshot(&id).await
    }

    async fn tap(&self, x: i32, y: i32) -> Result<()> {
        self.touch(&[(x, y)], 0, 80).await
    }

    async fn swipe(&self, x1: i32, y1: i32, x2: i32, y2: i32, ms: u32) -> Result<()> {
        self.touch(&[(x1, y1), (x2, y2)], ms.max(100), 50).await
    }

    /// iOS 没有返回键：从屏幕左边缘往右滑（Safari 的返回手势）。
    async fn back(&self) -> Result<()> {
        let (w, h) = self.screen_size().await?;
        self.touch(&[(2, h / 2), (w * 3 / 4, h / 2)], 300, 0).await
    }

    async fn launch_app(&self, package: &str, _activity: &str) -> Result<()> {
        simctl(&["launch", &self.udid, package]).await.map(|_| ())
    }

    async fn stop_app(&self, package: &str) -> Result<()> {
        match simctl(&["terminate", &self.udid, package]).await {
            Ok(_) => Ok(()),
            // 本来就没在跑不算失败
            Err(DeviceError::Command { stderr, .. }) if stderr.contains("found nothing to terminate") || stderr.contains("not running") => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn screen_size(&self) -> Result<(i32, i32)> {
        let shot = self.screenshot().await?;
        let (w, h) = png_size(&shot).ok_or_else(|| cmd_err("Appium screenshot", None, "截图不是 PNG"))?;
        Ok((w as i32, h as i32))
    }

    /// 往当前聚焦的输入框输入文字（中文可以）。`clear` 时先清空。
    async fn input_text(&self, text: &str, clear: bool) -> Result<()> {
        let (id, _) = self.session().await?;
        let active = self.call(reqwest::Method::GET, &format!("/session/{id}/element/active"), None).await?;
        let el = active.as_object().and_then(|o| o.values().next()).and_then(|v| v.as_str()).ok_or_else(|| cmd_err("Appium element/active", None, "没有聚焦的输入框：先点一下输入框"))?.to_string();
        if clear {
            self.call(reqwest::Method::POST, &format!("/session/{id}/element/{el}/clear"), Some(json!({}))).await?;
        }
        self.call(reqwest::Method::POST, &format!("/session/{id}/element/{el}/value"), Some(json!({"text": text}))).await?;
        // Flutter 网页回写输入框的值比较慢：刚输完就读页面会读到半截（还可能把半截账号带进轨迹）。
        // 等到框里的值长度对上再返回（密码框的值是同样个数的圆点），最多 5 秒；超时不算失败，交给后面的观察判断
        let want = text.chars().count();
        for _ in 0..17 {
            let value = match self.call(reqwest::Method::GET, &format!("/session/{id}/element/{el}/attribute/value"), None).await {
                Ok(v) => v.as_str().unwrap_or("").chars().count(),
                Err(_) => break,
            };
            if (clear && value == want) || (!clear && value >= want) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Ok(())
    }

    async fn open_url(&self, _package: &str, url: &str) -> Result<()> {
        IosSim::open_url(self, url).await
    }

    /// 模拟器不会锁屏。
    async fn ensure_awake(&self) -> Result<bool> {
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"<?xml version="1.0" encoding="UTF-8"?><AppiumAUT>
<XCUIElementTypeApplication type="XCUIElementTypeApplication" name="Safari浏览器" label="Safari浏览器" enabled="true" visible="true" x="0" y="0" width="402" height="874" traits="">
 <XCUIElementTypeOther type="XCUIElementTypeOther" enabled="true" visible="true" x="0" y="0" width="402" height="874" traits="">
  <XCUIElementTypeOther type="XCUIElementTypeOther" enabled="true" visible="true" x="0" y="-99937" width="1" height="1" traits=""/>
  <XCUIElementTypeStaticText type="XCUIElementTypeStaticText" value="Welcome to Hafa" name="Welcome to Hafa" label="Welcome to Hafa" enabled="true" visible="true" x="118" y="372" width="165" height="24" traits="StaticText"/>
  <XCUIElementTypeButton type="XCUIElementTypeButton" name="Email Login" label="Email Login" enabled="true" visible="true" x="24" y="620" width="354" height="50" traits="Button"/>
  <XCUIElementTypeButton type="XCUIElementTypeButton" name="ForwardButton" label="前进" enabled="true" visible="true" x="85" y="796" width="61" height="44" traits="NotEnabled, Button"/>
  <XCUIElementTypeTextField type="XCUIElementTypeTextField" name="TabBarItemTitle" label="地址" value="测试中文abc" enabled="true" visible="true" x="104" y="760" width="194" height="21" traits=""/>
  <XCUIElementTypeButton type="XCUIElementTypeButton" name="Hidden" label="Hidden" enabled="true" visible="false" x="0" y="0" width="50" height="50" traits="Button"/>
 </XCUIElementTypeOther>
</XCUIElementTypeApplication></AppiumAUT>"#;

    #[test]
    fn 元素树按截图像素给位置_跳过看不见和屏幕外的() {
        let els = parse_source(SOURCE, 3.0).unwrap();
        let labels: Vec<&str> = els.iter().map(|e| e.label()).collect();
        assert_eq!(labels, ["Safari浏览器", "Welcome to Hafa", "Email Login", "前进", "地址"]);
        let login = &els[2];
        assert_eq!(login.bounds, Bounds { left: 72, top: 1860, right: 1134, bottom: 2010 });
        assert!(login.clickable && login.enabled);
        assert_eq!(login.class, "Button");
        assert!(!els[3].enabled, "NotEnabled 的按钮不可用");
        assert_eq!((els[4].desc.as_str(), els[4].text.as_str()), ("地址", "测试中文abc"), "输入框里的内容放在 text");
        assert!(els[4].clickable);
        assert!(!els[1].clickable, "静态文字不可点");
    }

    #[test]
    fn flutter_网页先要打开无障碍元素() {
        let xml = r#"<AppiumAUT><XCUIElementTypeButton name="Enable accessibility" label="Enable accessibility" visible="true" x="0" y="62" width="402" height="678" traits="Button"/></AppiumAUT>"#;
        let els = parse_source(xml, 3.0).unwrap();
        assert_eq!(needs_flutter_a11y(&els).unwrap().bounds.center(), (603, 1203));
        assert!(needs_flutter_a11y(&parse_source(SOURCE, 3.0).unwrap()).is_none());
    }

    #[test]
    fn 只登记已启动的_ios_模拟器() {
        let j = r#"{"devices":{
          "com.apple.CoreSimulator.SimRuntime.iOS-18-0":[
            {"udid":"A","name":"iPhone 16 Pro","state":"Booted","isAvailable":true},
            {"udid":"B","name":"iPhone SE","state":"Shutdown","isAvailable":true}],
          "com.apple.CoreSimulator.SimRuntime.watchOS-11-0":[{"udid":"W","name":"Watch","state":"Booted","isAvailable":true}]}}"#;
        assert_eq!(parse_booted(j), [BootedSim { udid: "A".into(), name: "iPhone 16 Pro".into(), os_version: Some("18.0".into()) }]);
        assert!(parse_booted("不是 json").is_empty());
    }

    /// 真模拟器冒烟：`HAFA_IOS_UDID=<已启动的模拟器> cargo test -p device -- --ignored ios_sim_冒烟`，要先开着 Appium。
    /// 清掉登录状态后页面是正式环境；切换后确认在测试环境。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn ios_sim_切到测试环境() {
        let udid = std::env::var("HAFA_IOS_UDID").expect("请设置 HAFA_IOS_UDID");
        let sim = IosSim::new(udid);
        sim.stop_app(SAFARI).await.unwrap();
        sim.open_url("https://hafatestweb.xiudan.net/").await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
        sim.reset_web_state().await.unwrap();
        assert_eq!(hafa_env(&sim.dump().await.unwrap()), HafaEnv::Production, "清掉状态后应该回到正式环境");
        sim.ensure_hafa_test_env().await.unwrap();
        assert_eq!(hafa_env(&sim.dump().await.unwrap()), HafaEnv::Test);
        sim.close_session().await;
    }

    /// 打开 Hafa 测试网页，自动打开 Flutter 无障碍元素，读到登录按钮，按坐标点一下「Later」。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn ios_sim_冒烟() {
        let udid = std::env::var("HAFA_IOS_UDID").expect("请设置 HAFA_IOS_UDID");
        let sim = IosSim::new(udid);
        sim.stop_app(SAFARI).await.unwrap();
        sim.open_url("https://hafatestweb.xiudan.net/").await.unwrap();
        tokio::time::sleep(Duration::from_secs(6)).await;
        let els = sim.dump().await.unwrap();
        assert!(crate::find(&els, "Email Login", true).is_some(), "{:?}", els.iter().map(|e| e.label()).collect::<Vec<_>>());
        let (w, h) = sim.screen_size().await.unwrap();
        assert!(w > 1000 && h > 2000, "{w}x{h}");
        if let Some(later) = crate::find(&els, "Later", true) {
            let (x, y) = later.bounds.center();
            sim.tap(x, y).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(crate::find(&sim.dump().await.unwrap(), "Later", true).is_none(), "点了 Later 横幅要消失");
        }
    }

    #[test]
    fn 每台模拟器的_wda_端口固定且在范围内() {
        let a = wda_port("58970FBD-A644-419F-8933-A70E01C81397");
        assert_eq!(a, wda_port("58970FBD-A644-419F-8933-A70E01C81397"));
        assert!((8100..8200).contains(&a));
        // Python 设备层（device/ios_sim.py）算出来的也是这个：同一台模拟器两边用同一个端口
        assert_eq!(a, 8178);
    }

    #[test]
    fn 从环境开关看出是不是测试环境() {
        let el = |d: &str| Element { desc: d.into(), text: String::new(), class: "Button".into(), resource_id: String::new(), bounds: Bounds { left: 0, top: 0, right: 10, bottom: 10 }, clickable: true, enabled: true, scrollable: false };
        assert_eq!(hafa_env(&[el("Google"), el(SWITCH_TO_RELEASE)]), HafaEnv::Test);
        assert_eq!(hafa_env(&[el(SWITCH_TO_DEBUG)]), HafaEnv::Production);
        assert_eq!(hafa_env(&[el("Google")]), HafaEnv::Unknown);
    }

    #[test]
    fn png_宽高() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&1206u32.to_be_bytes());
        png.extend_from_slice(&2622u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1206, 2622)));
        assert_eq!(png_size(b"nope"), None);
    }
}
