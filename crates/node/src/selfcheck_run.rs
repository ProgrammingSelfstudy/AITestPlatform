//! 候选脚本的自检：在本节点的真机上把脚本跑一遍，通过则回报「自检通过」，失败则回报「已拒绝」。
//!
//! - **只在来源节点自检**：自检要占用本节点的手机，服务端的两个接口也要求脚本来自调用的节点。
//! - **不花模型额度**：自检只跑 pytest，不调用任何模型。
//! - **脚本缺陷和环境问题分开**：脚本自己的失败（断言不成立、导入错误等）才拒绝候选；
//!   前置状态或关房失败、自检超时、手机连不上这类环境问题只报错，脚本保持候选，
//!   不能因为手机掉线就把好脚本判死。
//! - **失败原样给人看**（规则 7）：拒绝时把 pytest 的原始输出末尾记进脚本的状态说明。
//! - **按用例要求领账号**：用例要求某类账号时，从账号池领一个，凭证经 stdin 交给 pytest，跑完放回；
//!   领不到按环境问题处理。用例不要求账号就不领，假定手机上已经是登录好的目标账号（`--skip-login`）。

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use uuid::Uuid;

use crate::setup_runner::{kill_group, SetupSpec};

/// 输出里保留的末尾字符数：足够看清失败原因；服务端状态说明总共 2000 字，还要给之后获准或下线的原因留空间。
const DETAIL_CHARS: usize = 1500;

#[derive(Clone)]
pub struct CheckConfig {
    pub platform_http: Url,
    pub node_token: String,
    pub node_id: Uuid,
    pub python: String,
    pub automation_dir: PathBuf,
    pub audio_dir: PathBuf,
    pub state_dir: PathBuf,
    pub package: String,
    pub activity: String,
    pub serial: String,
    pub bottom_shift: i32,
    pub timeout: Duration,
    /// 放临时脚本目录的父目录
    pub work_dir: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Rejected,
}

#[derive(Deserialize)]
struct Source {
    version: i64,
    status: String,
    case_code: String,
    #[serde(flatten)]
    target: ScriptTarget,
    files: BTreeMap<String, String>,
}

/// 脚本跑在哪一端：决定 pytest 用哪种设备（HAFA_PLATFORM）、要不要打开网页链接。
/// 取自平台（脚本记录里的端和来源执行的链接），不由节点猜。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ScriptTarget {
    #[serde(default = "android_app")]
    pub target: String,
    #[serde(default)]
    pub web_url: Option<String>,
}

fn android_app() -> String {
    "android_app".into()
}

impl Default for ScriptTarget {
    fn default() -> Self {
        Self { target: android_app(), web_url: None }
    }
}

impl ScriptTarget {
    pub fn is_ios(&self) -> bool {
        self.target.starts_with("ios_")
    }

    pub fn is_web(&self) -> bool {
        self.target.ends_with("_web")
    }

    /// 交给 pytest 的环境变量（覆盖通用配置里的安卓 App 包名等）。
    pub(crate) fn env(&self) -> anyhow::Result<Vec<(String, String)>> {
        let mut env = Vec::new();
        match self.target.as_str() {
            "android_app" => {}
            "ios_web" => env.extend([
                ("HAFA_PLATFORM".to_string(), "ios_sim".to_string()),
                ("HAFA_APP_PACKAGE".into(), device::ios_sim::SAFARI.into()),
                ("HAFA_APP_ACTIVITY".into(), String::new()),
            ]),
            other => bail!("{other} 端的脚本还不能在节点上跑（目前支持安卓 App 和 iOS 网页）"),
        }
        if self.is_web() {
            let url = self.web_url.as_deref().filter(|u| !u.trim().is_empty()).context("网页脚本没有测试链接（来源执行里没有记录 web_url）")?;
            env.push(("HAFA_APP_URL".into(), url.to_string()));
        }
        Ok(env)
    }

    /// 设备要能跑这一端：iOS 脚本只能在本机已启动的 iOS 模拟器上跑，安卓脚本不能派到模拟器上。
    pub(crate) async fn check_device(&self, serial: &str) -> anyhow::Result<()> {
        let is_sim = device::ios_sim::list_booted().await.iter().any(|s| s.udid == serial);
        match (self.is_ios(), is_sim) {
            (true, false) => bail!("这是 iOS 脚本，设备（序列号见配置）不是本机已启动的 iOS 模拟器"),
            (false, true) => bail!("这是安卓脚本，不能在 iOS 模拟器上跑"),
            _ => Ok(()),
        }
    }
}

pub(crate) fn authed(cfg: &CheckConfig, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    crate::with_node_secret(request.bearer_auth(&cfg.node_token).header("X-Node-Id", cfg.node_id.to_string()))
}

/// 脚本文件名只能是归档过的两种形状。服务端已校验过，这里再校验一次：不信任来源，路径不能逃出临时目录。
fn safe_relative(name: &str) -> bool {
    let path = Path::new(name);
    path.extension().is_some_and(|e| e == "py") && path.components().all(|c| matches!(c, Component::Normal(_))) && path.components().count() <= 2
}

/// 把脚本写成 pytest 能直接收集的 `generated/` 包，返回包所在的目录。
pub(crate) fn write_package(parent: &Path, files: &BTreeMap<String, String>) -> anyhow::Result<PathBuf> {
    let root = parent.join(format!("selfcheck_{}", Uuid::new_v4()));
    write_package_at(&root, files)?;
    Ok(root)
}

/// 在 `root` 下写 `generated/` 包。
fn write_package_at(root: &Path, files: &BTreeMap<String, String>) -> anyhow::Result<()> {
    let package = root.join("generated");
    std::fs::create_dir_all(package.join("pages")).context("无法创建自检临时目录")?;
    std::fs::write(package.join("__init__.py"), "")?;
    std::fs::write(package.join("pages").join("__init__.py"), "")?;
    for (name, source) in files {
        if !safe_relative(name) {
            bail!("脚本里有不合规的文件名：{name}");
        }
        std::fs::write(package.join(name), source).with_context(|| format!("无法写入 {name}"))?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct SharedScript {
    version: i64,
    case_code: String,
    files: BTreeMap<String, String>,
}

/// 取脚本库里的公共流程脚本（登录、退出登录的已获准版本），写到 `dir/<login|logout>/generated`，
/// 返回要交给前置准备的 `HAFA_SHARED_DIR`。一个都没有返回 None（前置准备用手写流程兜底）。
/// `query` 是 `("script_id", id)` 或 `("run_id", id)`。
pub(crate) async fn prepare_shared(platform_http: &reqwest::Url, node_token: &str, node_id: Uuid, query: (&str, Uuid), dir: &Path) -> anyhow::Result<Option<PathBuf>> {
    let mut url = platform_http.clone();
    url.path_segments_mut().map_err(|_| anyhow::anyhow!("平台地址不能带路径"))?.pop_if_empty().extend(["api", "node", "shared-scripts"]);
    url.query_pairs_mut().append_pair(query.0, &query.1.to_string());
    let client = crate::platform_client(Duration::from_secs(30))?;
    let request = crate::with_node_secret(client.get(url).bearer_auth(node_token).header("X-Node-Id", node_id.to_string()));
    let response = request.send().await.context("取公共流程脚本时连不上平台服务端")?;
    if !response.status().is_success() {
        bail!("取公共流程脚本失败：平台返回 {}", response.status());
    }
    let shared: BTreeMap<String, SharedScript> = response.json().await.context("平台返回的公共流程脚本格式不对")?;
    let shared: Vec<_> = shared.into_iter().filter(|(kind, _)| matches!(kind.as_str(), "login" | "logout")).collect();
    if shared.is_empty() {
        return Ok(None);
    }
    for (kind, script) in shared {
        let root = dir.join(&kind);
        write_package_at(&root, &script.files)?;
        std::fs::write(root.join("LABEL"), format!("{} v{}", script.case_code, script.version))?;
    }
    Ok(Some(dir.to_path_buf()))
}

/// 环境问题的特征：这些失败发生在脚本本体之前或之后，和脚本对错无关。
pub(crate) fn environment_failure(output: &str) -> Option<&'static str> {
    ["准备前置状态失败", "关房失败"].into_iter().find(|marker| output.contains(marker))
}

/// 把设备序列号从要上报给平台、给模型看的文字里去掉：pytest 的报错和 adb 的输出常带 `-s <序列号>`，
/// 而序列号不一定能被形态过滤（如 `R5CR123`）识别出来，所以按本节点已知的序列号精确替换。
pub(crate) fn scrub(cfg: &CheckConfig, text: &str) -> String {
    if cfg.serial.trim().is_empty() { text.to_string() } else { text.replace(cfg.serial.as_str(), "（设备序列号）") }
}

pub(crate) fn tail(text: &str) -> String {
    let chars: Vec<char> = text.trim().chars().collect();
    chars[chars.len().saturating_sub(DETAIL_CHARS)..].iter().collect()
}

/// 给人看的结论说明：通过时是 pytest 的最后一行摘要，失败时是退出码加原始输出末尾（规则 7）。
pub(crate) fn describe(passed: bool, code: Option<i32>, output: &str, case_code: &str, version: i64) -> String {
    if passed {
        format!("{}（用例 {case_code}，版本 {version}）", tail(output).lines().last().unwrap_or("通过"))
    } else {
        format!("退出码 {}：\n{}", code.map_or_else(|| "未知".into(), |c| c.to_string()), tail(output))
    }
}

/// 跑 pytest，返回（退出码，合并后的输出）。超时杀整个进程组并报错。
/// 跑脚本：先检查设备能跑这一端，按用例要求从账号池领一个账号（不要求就不领），
/// 凭证只取一次、只经 stdin 交给 pytest 插件，跑完无论成败都放回。输出里的账号明文换成占位符。
/// `purpose` 是 self_check / regression / heal。
pub(crate) async fn run_pytest(cfg: &CheckConfig, root: &Path, target: &ScriptTarget, script_id: Uuid, purpose: &str) -> anyhow::Result<(Option<i32>, String)> {
    let what = purpose_label(purpose);
    target.check_device(&cfg.serial).await?;
    if target.is_ios() {
        // AI 执行前会拉起 Appium，自检、回归、自愈也要：节点刚启动就跑 iOS 脚本时 Appium 可能还没起
        device::ios_sim::ensure_appium().await.context("iOS 脚本要用的 Appium 没有就绪")?;
    }
    let mut env = target.env()?;
    // 前置准备要调的公共流程脚本（登录、退出登录）放在脚本目录里，跟着一起清掉
    if let Some(shared) = prepare_shared(&cfg.platform_http, &cfg.node_token, cfg.node_id, ("script_id", script_id), &root.join("shared")).await? {
        env.push(("HAFA_SHARED_DIR".into(), shared.to_string_lossy().into_owned()));
    }
    let Some(hold) = hold_account(cfg, script_id, purpose).await? else {
        return run_pytest_with(cfg, root, &env, None, what).await;
    };
    // 正常结束时下面显式放回；中途被取消时由守卫在后台放回，不用等服务端超时回收
    let mut guard = HoldGuard { cfg: cfg.clone(), hold: Some(hold.hold_id) };
    let result = async {
        let credentials = take_credentials(cfg, hold.hold_id).await?;
        // 账号的不透明标识：setup 据此判断手机上是不是已经登录了这个账号（安卓 App），不是账号本身
        env.push(("HAFA_ACCOUNT_ID".into(), hold.account_id.to_string()));
        // 起始状态：已登录的由前置准备用公共登录流程登录好；登录类用例从未登录开始，账号交给脚本自己输入
        env.push(("HAFA_START_STATE".into(), hold.start_state.clone()));
        let stdin = json!({"username": credentials.username, "password": credentials.password}).to_string();
        let (code, output) = run_pytest_with(cfg, root, &env, Some(&stdin), what).await?;
        Ok((code, redact_credentials(&output, &credentials.username, &credentials.password)))
    }
    .await;
    guard.hold = None;
    if let Err(e) = release_account(cfg, hold.hold_id).await {
        tracing::warn!("放回账号失败（服务端会在超时后自动放回）：{e}");
    }
    result
}

struct Hold {
    hold_id: Uuid,
    account_id: Uuid,
    /// logged_in / logged_out；老服务端不给就按已登录处理（和 pytest 插件的默认一致）
    start_state: String,
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

fn node_url(cfg: &CheckConfig, segments: &[&str]) -> anyhow::Result<Url> {
    let mut url = cfg.platform_http.clone();
    url.path_segments_mut().map_err(|_| anyhow::anyhow!("平台地址不能带路径"))?.pop_if_empty().extend(segments);
    Ok(url)
}

/// 领账号。用例不要求账号返回 None；借不到直接报错（按环境问题处理，不判脚本对错）。
async fn hold_account(cfg: &CheckConfig, script_id: Uuid, purpose: &str) -> anyhow::Result<Option<Hold>> {
    let client = crate::platform_client(Duration::from_secs(30))?;
    let url = node_url(cfg, &["api", "node", "scripts", &script_id.to_string(), "account-hold"])?;
    let response = authed(cfg, client.put(url)).json(&json!({"serial": cfg.serial, "purpose": purpose})).send().await.context("领账号时连不上平台服务端")?;
    match response.status() {
        StatusCode::NO_CONTENT => Ok(None),
        StatusCode::CREATED => {
            let v: serde_json::Value = response.json().await.context("平台返回的账号占用格式不对")?;
            let id = |k: &str| v[k].as_str().and_then(|s| s.parse::<Uuid>().ok()).with_context(|| format!("账号占用里没有 {k}"));
            let start_state = match v["start_state"].as_str() {
                None => "logged_in",
                Some(state @ ("logged_in" | "logged_out")) => state,
                Some(other) => bail!("平台给的起始状态「{other}」不认识"),
            };
            Ok(Some(Hold { hold_id: id("hold_id")?, account_id: id("account_id")?, start_state: start_state.into() }))
        }
        StatusCode::CONFLICT => bail!("这条用例要账号，但领不到：{}。属于环境问题，没有跑脚本", response.text().await.unwrap_or_default()),
        other => bail!("领账号失败：平台返回 {other}"),
    }
}

async fn take_credentials(cfg: &CheckConfig, hold: Uuid) -> anyhow::Result<Credentials> {
    let client = crate::platform_client(Duration::from_secs(30))?;
    let url = node_url(cfg, &["api", "node", "account-holds", &hold.to_string(), "credentials"])?;
    let response = authed(cfg, client.get(url)).send().await.context("取账号凭证时连不上平台服务端")?;
    match response.status() {
        StatusCode::OK => response.json().await.context("平台返回的账号凭证格式不对"),
        StatusCode::SERVICE_UNAVAILABLE => bail!("平台没有配置账号密钥，取不到账号凭证"),
        other => bail!("取账号凭证失败：平台返回 {other}"),
    }
}

/// 给人看的用途名，出现在超时等报错里
fn purpose_label(purpose: &str) -> &'static str {
    match purpose {
        "regression" => "回归",
        "heal" => "自愈重跑",
        _ => "自检",
    }
}

/// 跑脚本期间被取消时放回账号（在后台发请求；没有运行时就只能等服务端超时回收）。
struct HoldGuard {
    cfg: CheckConfig,
    hold: Option<Uuid>,
}

impl Drop for HoldGuard {
    fn drop(&mut self) {
        let Some(hold) = self.hold.take() else { return };
        let cfg = self.cfg.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(e) = release_account(&cfg, hold).await {
                    tracing::warn!("任务取消后放回账号失败（服务端会在超时后自动放回）：{e}");
                }
            });
        }
    }
}

/// 离开作用域（含被取消）时删掉临时脚本目录：自检、回归、自愈在写好脚本包后立即套上
pub(crate) struct RemoveOnDrop(pub(crate) PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn release_account(cfg: &CheckConfig, hold: Uuid) -> anyhow::Result<()> {
    let client = crate::platform_client(Duration::from_secs(30))?;
    let url = node_url(cfg, &["api", "node", "account-holds", &hold.to_string(), "release"])?;
    let status = authed(cfg, client.put(url)).send().await.context("放回账号时连不上平台服务端")?.status();
    if status != StatusCode::NO_CONTENT {
        bail!("平台返回 {status}");
    }
    Ok(())
}

/// 输出里的账号明文换成占位符（插件已经脱敏过一遍，这里兜底）。规则和节点、设备服务同一份（`protocol::redact`）：
/// 整串和不短于 6 个字符的前缀都换，不分大小写，全角变体也认。
fn redact_credentials(text: &str, username: &str, password: &str) -> String {
    let secrets = [(password.to_string(), "{{account.password}}".to_string()), (username.to_string(), "{{account.username}}".to_string())];
    protocol::redact::redact_text(text, &secrets)
}

/// 同 [`run_pytest`]，可以多给几个环境变量，以及一段经 stdin 交给 pytest 插件的内容（账号凭证 JSON）。
/// 凭证只走 stdin：不进命令行、不进环境变量（会出现在进程列表里）。
/// `what` 是给人看的用途（自检 / 回归 / 自愈重跑 / 试跑），出现在超时报错里。
pub(crate) async fn run_pytest_with(cfg: &CheckConfig, root: &Path, extra_env: &[(String, String)], stdin: Option<&str>, what: &str) -> anyhow::Result<(Option<i32>, String)> {
    let mut spec = SetupSpec::new(&cfg.python, &cfg.automation_dir, &cfg.serial, &cfg.package, &cfg.activity);
    spec.bottom_shift = cfg.bottom_shift;
    spec.audio_dir = cfg.audio_dir.clone();
    spec.state_dir = cfg.state_dir.clone();
    let mut env = spec.env();
    env.extend([
        ("PYTHONPATH".into(), cfg.automation_dir.to_string_lossy().into_owned()),
        // 只加载我们指定的插件，不让环境里别的 pytest 插件混进来
        ("PYTEST_DISABLE_PLUGIN_AUTOLOAD".into(), "1".into()),
        ("HAFA_ARTIFACT_DIR".into(), root.join("artifacts").to_string_lossy().into_owned()),
    ]);
    env.extend(extra_env.iter().cloned());
    let mut command = Command::new(&cfg.python);
    command
        .args(["-m", "pytest", "-p", "hafa_automation.pytest_plugin", "-p", "no:cacheprovider", "-q", "--strict-markers", "generated"])
        .current_dir(root)
        .env_clear()
        .envs(env)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let mut child = command.spawn().with_context(|| format!("无法启动 {}", cfg.python))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        use tokio::io::AsyncWriteExt;
        // 写完立即关掉：插件读到 EOF 才往下走
        pipe.write_all(text.as_bytes()).await.context("无法把凭证交给 pytest")?;
        drop(pipe);
    }
    let mut out = child.stdout.take().expect("已配置 piped");
    let mut err = child.stderr.take().expect("已配置 piped");
    let collect = async {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let _ = tokio::join!(out.read_to_end(&mut a), err.read_to_end(&mut b));
        let status = child.wait().await;
        (a, b, status)
    };
    match tokio::time::timeout(cfg.timeout, collect).await {
        Ok((a, b, status)) => {
            let text = format!("{}{}", String::from_utf8_lossy(&a), String::from_utf8_lossy(&b));
            Ok((status.ok().and_then(|s| s.code()), text))
        }
        Err(_) => {
            // collect 被丢弃后 child 仍可用：杀掉整个进程组（含 adb、uiautomator 等子孙）
            kill_group(&child);
            let _ = child.wait().await;
            let keep = if what == "自检" { "，脚本保持候选" } else { "" };
            bail!("{what}超过 {} 秒没有结束，已终止。按环境问题处理{keep}", cfg.timeout.as_secs())
        }
    }
}

/// 对 `script_id` 做一次真机自检并回报平台。返回结果和给人看的说明。
pub async fn self_check(cfg: &CheckConfig, script_id: Uuid) -> anyhow::Result<(Outcome, String)> {
    let client = crate::platform_client(std::time::Duration::from_secs(30))?;
    let url = |path: &str| cfg.platform_http.join(path).with_context(|| format!("无法拼出平台地址 {path}"));

    let response = authed(cfg, client.get(url(&format!("api/scripts/{script_id}/files"))?)).send().await.context("连不上平台服务端")?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::FORBIDDEN => bail!("这个脚本不是本节点生成的，不能在这里自检"),
        StatusCode::NOT_FOUND => bail!("平台上没有这个脚本"),
        StatusCode::UNAUTHORIZED => bail!("节点令牌不对"),
        other => bail!("取脚本失败：平台返回 {other}"),
    }
    let source: Source = response.json().await.context("平台返回的脚本格式不对")?;
    // 先查状态再占手机：已经有结论的脚本不重复自检。
    if source.status != "candidate" {
        bail!("脚本版本 {} 的状态是 {}，只有候选才能自检", source.version, source.status);
    }

    std::fs::create_dir_all(&cfg.work_dir).context("无法创建自检工作目录")?;
    let root = write_package(&cfg.work_dir, &source.files)?;
    let cleanup = RemoveOnDrop(root.clone());
    let result = run_pytest(cfg, &root, &source.target, script_id, "self_check").await;
    drop(cleanup);
    let (code, output) = result?;

    if let Some(marker) = environment_failure(&output) {
        bail!("{marker}，属于环境问题，脚本保持候选。原始输出：\n{}", scrub(cfg, &tail(&output)));
    }
    let passed = code == Some(0);
    let detail = scrub(cfg, &describe(passed, code, &output, &source.case_code, source.version));

    let body = json!({"passed": passed, "detail": detail});
    let response = authed(cfg, client.put(url(&format!("api/scripts/{script_id}/self-check"))?)).json(&body).send().await.context("回报自检结果时连不上平台服务端")?;
    match response.status() {
        StatusCode::OK => Ok((if passed { Outcome::Passed } else { Outcome::Rejected }, detail)),
        StatusCode::CONFLICT => bail!("脚本状态已经变了，自检结果没有记录：{}", response.text().await.unwrap_or_default()),
        other => bail!("回报自检结果失败：平台返回 {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::ScriptTarget;

    fn target(code: &str, url: Option<&str>) -> ScriptTarget {
        ScriptTarget { target: code.into(), web_url: url.map(str::to_string) }
    }

    #[test]
    fn 安卓_app_不加环境变量_ios_网页用模拟器和链接() {
        assert!(ScriptTarget::default().env().unwrap().is_empty());
        let env = target("ios_web", Some("https://web.example/")).env().unwrap();
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("HAFA_PLATFORM"), Some("ios_sim"));
        assert_eq!(get("HAFA_APP_PACKAGE"), Some("com.apple.mobilesafari"));
        assert_eq!(get("HAFA_APP_URL"), Some("https://web.example/"));
    }

    #[test]
    fn 网页脚本没有链接_或者还不支持的端_明确报错() {
        assert!(target("ios_web", None).env().unwrap_err().to_string().contains("没有测试链接"));
        assert!(target("ios_app", None).env().unwrap_err().to_string().contains("还不能在节点上跑"));
    }

    #[test]
    fn 输出里的账号明文换成占位符_长的先换() {
        let out = super::redact_credentials("login qa@x.com pw qa@x.com-pass", "qa@x.com", "qa@x.com-pass");
        assert_eq!(out, "login {{account.username}} pw {{account.password}}");
        // 刚输完读到的半截账号也换掉
        let out = super::redact_credentials("当前页面文字：['someone@q', 'Password']", "someone@qq.com", "pw-123456");
        assert_eq!(out, "当前页面文字：['{{account.username}}', 'Password']");
        // 和节点同一套规则：大小写不同、全角变体也换
        let out = super::redact_credentials("SOMEONE@QQ.COM / someone＠qq。com", "someone@qq.com", "pw-123456");
        assert_eq!(out, "{{account.username}} / {{account.username}}");
    }

    #[test]
    fn 平台没给端就是安卓_app() {
        let t: ScriptTarget = serde_json::from_str("{}").unwrap();
        assert_eq!(t, ScriptTarget::default());
    }
}
