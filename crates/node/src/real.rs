//! 真实执行器：setup → GPT 执行员（经设备 MCP 操作真机，实时上报轨迹）→ teardown → Claude 独立判定。
//!
//! - 配置只读证据服务后，Claude 依据本次轨迹复核预期。未启用判定时最终结果待确认；
//! - 有账号租约时，在 setup 前一次性领取凭证。无租约时跳过登录；
//! - 只支持 `codex_exec` 作为执行员来源，其它来源如实报受阻。

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent::claude_cli::ClaudeOpts;
use agent::codex_exec::command::DeviceMcp;
use agent::codex_exec::{run_executor, CodexOpts};
use agent::judge::{run_judge, run_judge_agy};
use agent::prompts::{WALKTHROUGH_NOTE, build_task_prompt, device_hints, generic_device_hints, AppKnowledge, DEVICE_TOOLS, SYSTEM_PROMPT};
use device::api::DeviceApi;
use protocol::{BlockedReason, FinalResult, JudgeOpinion, JudgeStatus, LeaseCredentials, ModelSource, RoleModel, RunAssign, RunKind, Verdict};
use serde_json::json;
use uuid::Uuid;

use crate::recorder::{Adb, Recorder, SystemAdb, lock_device};
use crate::runner::{Reporter, RunExecutor};
use crate::setup_runner::{run_setup, AccountArg, SetupResult, SetupSpec};
use crate::uploader::{Execution, track_execution, upload_recordings};

/// 前置/收尾准备方式：
/// - `HafaScript`：调 Python 自动化脚本（`automation/hafa_automation`），用于有定制前置流程的 Hafa 用例；
/// - `Generic`：纯 Rust 通用 App 准备（唤醒解锁 → 启动被测应用；收尾停应用），不依赖 Python 和测试音频。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupMode {
    #[default]
    HafaScript,
    Generic,
}

#[derive(Clone)]
pub struct RealConfig {
    pub platform_http: reqwest::Url,
    pub node_token: String,
    pub setup_mode: SetupMode,
    /// 是否把 Hafa 语聊房专属坐标提示注入任务提示词；非 Hafa 应用或显式关闭时只传通用屏幕信息
    pub hafa_hints: bool,
    pub python: String,
    pub automation_dir: PathBuf,
    pub audio_dir: PathBuf,
    pub state_dir: PathBuf,
    /// 每个 run 的产出目录（轨迹、截图、日志）
    pub runs_dir: PathBuf,
    pub mcp_bin: PathBuf,
    /// 证据 MCP 可执行文件。空路径表示未启用独立判定。
    pub evidence_bin: PathBuf,
    /// 本机 ChatGPT 登录的 Codex 执行员已停用（GPT 只用 OpenAI API）；只有用假脚本的测试会打开
    pub codex_enabled: bool,
    pub package: String,
    pub activity: String,
    /// 设备序列号 → 底部坐标偏移（带导航栏的机型）
    pub bottom_shift: HashMap<String, i32>,
    pub screen: (i32, i32),
    /// 被测应用的已知信息（界面语言、文案对照等），原文交给执行员
    pub app_info: String,
}

pub struct RealExecutor(pub RealConfig);

impl RealExecutor {
    async fn teardown(&self, serial: &str) -> SetupResult {
        if self.0.setup_mode == SetupMode::Generic {
            return self.teardown_generic(&device::Android::new(serial)).await;
        }
        let mut t = self.spec(serial);
        t.teardown = true;
        run_setup(&t, |_| {}).await
    }

    /// 执行后恢复环境：App 执行按原来的方式收尾；浏览器网页执行只关掉浏览器。
    async fn finish_device(&self, serial: &str, browser: Option<&str>, ios: bool) -> SetupResult {
        let Some(browser) = browser else { return self.teardown(serial).await };
        let stopped = if ios { device::ios_sim::IosSim::new(serial).stop_app(browser).await } else { device::Android::new(serial).stop_app(browser).await };
        match stopped {
            Ok(()) => SetupResult::Ok,
            Err(e) => {
                tracing::warn!("关闭手机浏览器失败：{e}");
                SetupResult::StepFailed { msg: format!("关闭手机浏览器失败：{e}"), page: vec![] }
            }
        }
    }

    /// 浏览器网页执行的前置：重新打开浏览器并进到测试链接。需要账号的用例服务端建任务时就跳过了。
    async fn setup_web<F>(
        &self, a: &RunAssign, rep: &Reporter, dev: &dyn DeviceApi, browser: &str, url: &str, ios: Option<&device::ios_sim::IosSim>,
        send: impl FnOnce(reqwest::RequestBuilder) -> F + Send,
    ) -> Option<(i32, Vec<(String, String)>)>
    where
        F: Future<Output = reqwest::Result<reqwest::Response>> + Send,
    {
        // 账号从平台的账号池里取；安卓浏览器的登录态还没法清理，暂时只有 iOS 模拟器支持
        let mut secrets = Vec::new();
        let mut account = None;
        if let Some(lease_id) = a.lease_id {
            if ios.is_none() {
                rep.blocked(BlockedReason::Setup, "安卓手机浏览器里的网页用例暂不支持需要账号的".into());
                return None;
            }
            match self.fetch_account(lease_id, rep.node_id(), send).await {
                Ok(acc) => {
                    secrets.push((acc.username.clone(), "{{account.username}}".into()));
                    secrets.push((acc.password.clone(), "{{account.password}}".into()));
                    account = Some(acc);
                }
                Err(detail) => {
                    rep.blocked(BlockedReason::Setup, detail);
                    return None;
                }
            }
        }
        // iOS 网页的前置整个交给自动化层的网页准备（和回归脚本同一份）：已登录就走公共退出登录流程、切测试环境；
        // 要求账号又不是登录类用例的，再用公共登录流程登录好，执行员从已登录的首页开始，轨迹里没有登录步骤
        let login_with = account.filter(|_| !a.self_login);
        if ios.is_some() && self.0.python.is_empty() && login_with.is_some() {
            rep.blocked(BlockedReason::Setup, "需要登录的网页用例要配置 HAFA_PYTHON：网页登录流程在自动化脚本里".into());
            return None;
        }
        if ios.is_some() && !self.0.python.is_empty() {
            let mut s = SetupSpec::new(&self.0.python, &self.0.automation_dir, &a.device_serial, device::ios_sim::SAFARI, "");
            s.state_dir = self.0.state_dir.clone();
            s.case = Some(a.case.code.clone());
            s.base_env.extend([("HAFA_PLATFORM".into(), "ios_sim".into()), ("HAFA_APP_URL".into(), url.to_string())]);
            // setup_runner 只脱敏至少三个字符的值：更短的凭证只上报固定文字
            let show_details = login_with.as_ref().is_none_or(|acc| acc.username.chars().count() >= 3 && acc.password.chars().count() >= 3);
            rep.log("info", if login_with.is_some() { "[setup] 网页前置：退出已有登录、切测试环境，再用公共登录流程登录本次账号" } else { "[setup] 网页前置：退出已有登录、切测试环境" }.into());
            s.account = login_with;
            let shared_dir = self.0.runs_dir.join(".shared").join(a.run_id.to_string());
            match crate::selfcheck_run::prepare_shared(&self.0.platform_http, &self.0.node_token, rep.node_id(), ("run_id", a.run_id), &shared_dir).await {
                Ok(Some(dir)) => s.base_env.push(("HAFA_SHARED_DIR".into(), dir.to_string_lossy().into_owned())),
                Ok(None) => {}
                Err(e) => {
                    rep.blocked(BlockedReason::Setup, format!("{e:#}"));
                    return None;
                }
            }
            let r = run_setup(&s, |e| if show_details { rep.log("info", format!("[setup] {}", e.msg)) }).await;
            let _ = std::fs::remove_dir_all(&shared_dir);
            if r != SetupResult::Ok {
                let _ = dev.stop_app(browser).await;
                let detail = if show_details { format!("网页前置准备或登录没有成功：{r:?}") } else { "网页前置准备或登录没有成功".into() };
                rep.blocked(BlockedReason::Setup, detail);
                return None;
            }
            return Some((0, secrets));
        }
        if let Err(e) = dev.stop_app(browser).await {
            rep.blocked(BlockedReason::Setup, format!("执行前关闭手机浏览器失败：{e}"));
            return None;
        }
        if let Err(e) = dev.open_url(browser, url).await {
            rep.blocked(BlockedReason::Setup, format!("用手机浏览器打开测试链接失败：{}", e.to_string().replace(url, without_query(url))));
            return None;
        }
        rep.log("info", format!("[setup] 已用 {browser} 打开测试链接"));
        if let Some(sim) = ios {
            if let Err(e) = device::ios_sim::ensure_english_keyboard(&a.device_serial).await {
                rep.blocked(BlockedReason::Setup, format!("把模拟器键盘切成英文失败（中文输入法会把「.」输成「。」）：{e}"));
                return None;
            }
            // 每条用例都从「未登录」开始，并且只在测试环境里测（页面默认是正式环境）
            let prepared = async {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                sim.reset_web_state().await?;
                sim.ensure_hafa_test_env().await
            }
            .await;
            // 前置准备的 Appium 会话用完就关，执行员的设备服务会自己再建
            sim.close_session().await;
            if let Err(e) = prepared {
                rep.blocked(BlockedReason::Setup, format!("没能切到测试环境，不执行（不能在正式环境里测）：{e}"));
                return None;
            }
            rep.log("info", "[setup] 已清掉登录状态，并切到测试环境（页面显示 Switch to release environment）".into());
            return Some((0, secrets));
        }
        Some((self.0.bottom_shift.get(&a.device_serial).copied().unwrap_or(0), secrets))
    }

    pub(crate) async fn teardown_generic(&self, dev: &dyn DeviceApi) -> SetupResult {
        if self.0.package.is_empty() {
            return SetupResult::Ok;
        }
        match dev.stop_app(&self.0.package).await {
            Ok(()) => SetupResult::Ok,
            Err(e) => SetupResult::StepFailed { msg: format!("停止被测应用失败：{e}"), page: vec![] },
        }
    }

    /// 通用 App 前置准备（纯 Rust）：唤醒解锁 →（按需强停）→ 启动被测应用。
    /// 若用例绑定了账号租约，同样一次性拉取凭证并作为脱敏/注入清单传给设备 MCP（由 `input_text` 注入）。
    pub(crate) async fn setup_generic<F>(
        &self, a: &RunAssign, rep: &Reporter, dev: &dyn DeviceApi, send: impl FnOnce(reqwest::RequestBuilder) -> F + Send,
    ) -> Option<(i32, Vec<(String, String)>)>
    where
        F: Future<Output = reqwest::Result<reqwest::Response>> + Send,
    {
        let mut secrets = Vec::new();
        if let Some(lease_id) = a.lease_id {
            match self.fetch_account(lease_id, rep.node_id(), send).await {
                Ok(acc) => {
                    secrets.push((acc.username, "{{account.username}}".into()));
                    secrets.push((acc.password, "{{account.password}}".into()));
                }
                Err(detail) => {
                    rep.blocked(BlockedReason::Setup, detail);
                    return None;
                }
            }
        }
        rep.log("info", format!("通用前置准备开始：{}", a.case.code));
        match dev.ensure_awake().await {
            Ok(true) => rep.log("info", "[setup] 屏幕已唤醒并解锁".into()),
            Ok(false) => {
                rep.blocked(BlockedReason::Setup, "屏幕仍然锁定（可能设了 PIN / 图案），需要人工解锁".into());
                return None;
            }
            Err(e) => {
                rep.blocked(BlockedReason::Setup, format!("唤醒解锁设备失败：{e}"));
                return None;
            }
        }
        if a.needs_cleanup && !self.0.package.is_empty() {
            if let Err(e) = dev.stop_app(&self.0.package).await {
                rep.blocked(BlockedReason::Setup, format!("执行前停止被测应用失败：{e}"));
                return None;
            }
        }
        if !self.0.package.is_empty() && !self.0.activity.is_empty() {
            if let Err(e) = dev.launch_app(&self.0.package, &self.0.activity).await {
                rep.blocked(BlockedReason::Setup, format!("启动被测应用失败：{e}"));
                return None;
            }
            rep.log("info", format!("[setup] 已启动被测应用 {}/{}", self.0.package, self.0.activity));
        }
        let bottom_shift = self.0.bottom_shift.get(&a.device_serial).copied().unwrap_or(0);
        Some((bottom_shift, secrets))
    }

    fn spec(&self, serial: &str) -> SetupSpec {
        let c = &self.0;
        let mut s = SetupSpec::new(&c.python, &c.automation_dir, serial, &c.package, &c.activity);
        s.bottom_shift = c.bottom_shift.get(serial).copied().unwrap_or(0);
        s.audio_dir = c.audio_dir.clone();
        s.state_dir = c.state_dir.clone();
        s
    }

    async fn fetch_account<F>(
        &self, lease_id: Uuid, node_id: Uuid, send: impl FnOnce(reqwest::RequestBuilder) -> F + Send,
    ) -> Result<AccountArg, String>
    where
        F: Future<Output = reqwest::Result<reqwest::Response>> + Send,
    {
        let config = &self.0;
        let url = config.platform_http.join(&format!("/api/leases/{lease_id}/credentials"))
            .map_err(|_| "平台凭证接口地址无效")?;
        let client = crate::platform_client(Duration::from_secs(10))
            .map_err(|_| "无法初始化账号凭证请求")?;
        let request = crate::with_node_secret(client.get(url).bearer_auth(&config.node_token).header("X-Node-Id", node_id.to_string()));
        let response = send(request).await.map_err(|_| "请求账号凭证失败")?;
        if !response.status().is_success() {
            return Err(format!("领取账号凭证失败（HTTP {}）", response.status().as_u16()));
        }
        // JSON 解析错误也可能带响应内容，只上报固定文案。
        let LeaseCredentials { account_id, username, password } = response.json().await.map_err(|_| "账号凭证响应格式错误")?;
        Ok(AccountArg { id: account_id.to_string(), username, password })
    }
    async fn setup<F>(
        &self, a: &RunAssign, rep: &Reporter, send: impl FnOnce(reqwest::RequestBuilder) -> F + Send,
    ) -> Option<(i32, Vec<(String, String)>)>
    where
        F: Future<Output = reqwest::Result<reqwest::Response>> + Send,
    {
        if self.0.setup_mode == SetupMode::Generic {
            return self.setup_generic(a, rep, &device::Android::new(&a.device_serial), send).await;
        }
        let serial = &a.device_serial;
        let mut s = self.spec(serial);
        s.case = Some(a.case.code.clone());
        s.open_room = crate::setup_runner::needs_own_room(&a.case.preconditions);
        // 每条用例都重新登录：登录态缓存（只记账号 id）不知道手机上实际停在哪个账号、哪个身份，跳过登录常导致前置不成立
        s.force_login = true;
        // 走查要自己摸登录流程时：账号不交给 setup，只留作脱敏和注入清单
        let mut held = None;
        // 登录类用例（起始状态是未登录）：setup 先退出手机上已有的登录、停在登录页，不登录也不开房；
        // 不管有没有领账号都这样，否则旧账号还登着，用例一开始就不成立
        if a.self_login {
            s.logout = true;
            s.open_room = false;
            s.force_login = false;
        }
        if let Some(lease_id) = a.lease_id {
            match self.fetch_account(lease_id, rep.node_id(), send).await {
                Ok(account) if a.self_login => held = Some(account),
                Ok(account) => s.account = Some(account),
                Err(detail) => {
                    rep.blocked(BlockedReason::Setup, detail);
                    return None;
                }
            }
        }
        if a.needs_cleanup && self.teardown(serial).await != SetupResult::Ok {
            rep.blocked(BlockedReason::Setup, "执行前恢复环境失败".into());
            return None;
        }
        rep.log("info", format!("setup 开始：{}", a.case.code));
        // setup_runner 会脱敏至少三个字符的值。更短的凭证只上报固定消息。
        let show_details = s.account.as_ref().or(held.as_ref()).is_none_or(|a| a.username.chars().count() >= 3 && a.password.chars().count() >= 3);
        let r = run_setup(&s, |e| {
            if show_details {
                rep.log("info", format!("[setup] {}", e.msg));
            }
        }).await;
        // 留下需要脱敏的值，交给设备 MCP 写轨迹和回显时替换成占位符
        let secrets: Vec<(String, String)> = s.account.take().or(held).map_or_else(Vec::new, |acc| {
            vec![(acc.username, "{{account.username}}".into()), (acc.password, "{{account.password}}".into())]
        });
        if r != SetupResult::Ok {
            self.teardown(serial).await;
            let detail = if show_details { format!("setup 没有成功：{r:?}") } else { "setup 没有成功".into() };
            rep.blocked(BlockedReason::Setup, detail);
            return None;
        }
        Some((s.bottom_shift, secrets))
    }
}

impl RunExecutor for RealExecutor {
    async fn execute(&self, a: RunAssign, rep: Reporter) {
        self.execute_with(a, rep, SystemAdb, |opts, prompt, dir| async move {
            run_executor(&opts, SYSTEM_PROMPT, &prompt, &dir).await
        }, reqwest::RequestBuilder::send, ClaudeOpts::default()).await;
    }
}

/// 网址里的查询串、锚点可能带令牌，写进提示词和报错前去掉
fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

/// 跑网页链接用的手机浏览器
fn browser_package() -> String {
    std::env::var("HAFA_BROWSER_PACKAGE").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "com.android.chrome".into())
}

/// 把脱敏清单写到 `runs_dir/.secrets/<run_id>.json`（0600，不在 run 目录里，证据接口读不到）。
/// 没有要脱敏的值时返回 `None`。
fn write_secrets_file(runs_dir: &Path, run_id: uuid::Uuid, secrets: &[(String, String)]) -> std::io::Result<Option<PathBuf>> {
    if secrets.is_empty() {
        return Ok(None);
    }
    let dir = runs_dir.join(".secrets");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{run_id}.json"));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
        f.write_all(&serde_json::to_vec(secrets).expect("可序列化"))?;
    }
    #[cfg(not(unix))]
    std::fs::write(&path, serde_json::to_vec(secrets).expect("可序列化"))?;
    Ok(Some(path))
}

impl RealExecutor {
    async fn execute_with<F, R>(
        &self, a: RunAssign, mut rep: Reporter, adb: impl Adb,
        execute: impl FnOnce(CodexOpts, String, PathBuf) -> F + Send,
        send: impl Fn(reqwest::RequestBuilder) -> R + Send + Sync + 'static,
        judge_opts: ClaudeOpts,
    )
    where
        F: Future<Output = agent::codex_exec::events::Summary> + Send,
        R: Future<Output = reqwest::Result<reqwest::Response>> + Send + 'static,
    {
        let c = &self.0;
        if !matches!(a.executor.source, ModelSource::CodexExec | ModelSource::Agy | ModelSource::OpenAiApi) {
            return rep.blocked(BlockedReason::Other, format!("执行员来源 {:?} 还没有实现（目前支持 codex_exec、agy 和 openai_api）", a.executor.source));
        }
        if a.executor.source == ModelSource::OpenAiApi && a.openai_grant.is_none() {
            return rep.blocked(BlockedReason::Other, "没有拿到 OpenAI 调用授权：任务要有发起人，模型要在「参数配置 / openai」里有价格".into());
        }
        if a.executor.source == ModelSource::CodexExec && !c.codex_enabled {
            return rep.blocked(BlockedReason::Other, agent::casegen::CODEX_DISABLED.into());
        }
        rep.started();
        let serial = a.device_serial.clone();
        let run_dir = c.runs_dir.join(a.run_id.to_string());
        if let Err(e) = std::fs::create_dir_all(&run_dir) {
            return rep.blocked(BlockedReason::Other, format!("创建执行目录失败：{e}"));
        }

        // 1. 前置状态
        let device = lock_device(&serial).await;
        let send = Arc::new(send);
        // 手机浏览器里的网页执行：不装包、不做 App 的登录准备
        let web = a.web_url.clone().filter(|_| a.target.is_web());
        // iOS 端在 iOS 模拟器里跑（经 Appium），目前只支持打开链接的网页
        let ios = a.target.is_ios();
        if ios && web.is_none() {
            return rep.blocked(BlockedReason::Setup, "iOS 目前只支持在模拟器 Safari 里打开链接的网页用例".into());
        }
        if ios {
            if let Err(e) = device::ios_sim::ensure_appium().await {
                return rep.blocked(BlockedReason::Setup, format!("iOS 模拟器要用 Appium：{e}"));
            }
        }
        if let Some(package) = a.package.as_ref().filter(|_| web.is_none()) {
            rep.log("info", "[setup] 准备本任务的测试包（先卸载再安装）".into());
            match crate::package::ensure_installed(&crate::package::Tools::from_env(), &c.state_dir, &c.runs_dir, &serial, package, &c.package).await {
                Ok(note) => rep.log("info", format!("[setup] {note}")),
                Err(why) => return rep.blocked(BlockedReason::Setup, why),
            }
        }
        let browser = if ios { device::ios_sim::SAFARI.to_string() } else { browser_package() };
        let prepared = match &web {
            Some(url) if ios => {
                let sim = device::ios_sim::IosSim::new(&serial);
                self.setup_web(&a, &rep, &sim, &browser, url, Some(&sim), &*send).await
            }
            Some(url) => self.setup_web(&a, &rep, &device::Android::new(&serial), &browser, url, None, &*send).await,
            None => self.setup(&a, &rep, &*send).await,
        };
        let Some((bottom_shift, secrets)) = prepared else { return };
        rep.set_secrets(&secrets);

        // 通用模式的前置准备不处理登录：领到账号的用例，让执行员先退出手机上已有的登录，再用邮箱登录本次的账号
        let walkthrough = a.kind == RunKind::Walkthrough;
        let login_first = c.setup_mode == SetupMode::Generic && !secrets.is_empty() && !a.self_login;
        // 通用模式的前置准备只启动应用、不处理登录：登录类用例让执行员先退出已有登录，再做用例自己的步骤
        let logout_first = c.setup_mode == SetupMode::Generic && web.is_none() && a.self_login;
        let case = if login_first {
            agent::prompts::with_email_login(&a.case)
        } else if logout_first {
            agent::prompts::with_logout_first(&a.case)
        } else {
            a.case.clone()
        };
        let mut limits = a.limits.clone();
        if login_first {
            limits.max_steps += agent::prompts::LOGIN_EXTRA_STEPS;
            limits.timeout_s += agent::prompts::LOGIN_EXTRA_SECS;
            rep.log("info", "通用模式：执行前先退出已有登录，再用邮箱登录本次账号".into());
        }

        // 2. 执行员
        // 明文不放进 MCP 的环境变量（会经命令行参数出现在进程列表里），写 0600 文件，MCP 读完即删
        let secrets_file = match write_secrets_file(&c.runs_dir, a.run_id, &secrets) {
            Ok(f) => f,
            Err(e) => {
                self.finish_device(&serial, web.as_ref().map(|_| browser.as_str()), ios).await;
                return rep.blocked(BlockedReason::Other, format!("写脱敏清单失败：{e}"));
            }
        };
        let mut mcp_env = vec![];
        if let Some(f) = &secrets_file {
            mcp_env.push((agent::codex_exec::command::SECRETS_ENV.to_string(), f.to_string_lossy().into_owned()));
        }
        let mcp = DeviceMcp {
            command: c.mcp_bin.clone(),
            env: mcp_env.into_iter().chain(vec![
                ("HAFA_SERIAL".into(), serial.clone()),
                ("HAFA_RUN_DIR".into(), run_dir.to_string_lossy().into_owned()),
                ("HAFA_CASE_ID".into(), a.case.code.clone()),
                ("HAFA_MAX_STEPS".into(), limits.max_steps.to_string()),
                ("HAFA_MODEL".into(), a.executor.model.clone().unwrap_or_default()),
                ("HAFA_APP_PACKAGE".into(), if web.is_some() { browser.clone() } else { c.package.clone() }),
                ("HAFA_APP_ACTIVITY".into(), if web.is_some() { String::new() } else { c.activity.clone() }),
                ("HAFA_BOTTOM_SHIFT".into(), bottom_shift.to_string()),
            ]).chain(ios.then(|| ("HAFA_PLATFORM".to_string(), "ios_sim".to_string()))).chain(web.iter().map(|url| ("HAFA_APP_URL".into(), url.clone()))).chain(crate::params::mcp_env()).collect(),
        };
        // Gemini（agy）执行员用的设备服务参数和 Codex 完全一样，只是换一个执行循环
        let agy_exec = (a.executor.source == ModelSource::Agy).then(|| {
            let mut opts = agent::agy_exec::AgyExecOpts::new(
                a.executor.model.clone(),
                mcp.command.clone(),
                mcp.env.iter().cloned().collect(),
                Duration::from_secs(u64::from(limits.timeout_s)),
            );
            opts.secrets_json = (!secrets.is_empty()).then(|| serde_json::to_string(&secrets).expect("可序列化"));
            opts
        });
        let openai_exec = a.openai_grant.filter(|_| a.executor.source == ModelSource::OpenAiApi).map(|grant| agent::openai_exec::OpenAiExecOpts {
            gateway: crate::openai_gateway(&c.platform_http, &c.node_token, rep.node_id(), grant),
            model: a.executor.model.clone(),
            effort: a.executor.effort.clone(),
            mcp_command: mcp.command.clone().into(),
            mcp_env: mcp.env.iter().cloned().collect(),
            max_turns: limits.max_steps.saturating_mul(2).saturating_add(20),
            timeout: Duration::from_secs(u64::from(limits.timeout_s)),
        });
        let mut o = CodexOpts::new(mcp, DEVICE_TOOLS.iter().map(|t| t.to_string()).collect());
        o.model = a.executor.model.clone();
        // 续跑 / 重启会重新拉起设备服务，脱敏清单（读完即删）要能补回来
        o.secrets_json = (!secrets.is_empty()).then(|| serde_json::to_string(&secrets).expect("可序列化"));
        o.reasoning_effort = a.executor.effort.clone();
        o.timeout = Duration::from_secs(u64::from(limits.timeout_s));
        let know = AppKnowledge { info: if web.is_some() { String::new() } else { c.app_info.clone() }, verified: vec![] };
        let hints = if ios {
            // 模拟器的屏幕尺寸和安卓测试机不同：不建 Appium 会话，用 simctl 截一张图读出来
            let (w, h) = device::ios_sim::screen_pixels(&serial).await.unwrap_or((1206, 2622));
            generic_device_hints(w, h, 0)
        } else if c.hafa_hints && web.is_none() {
            device_hints(c.screen.0, c.screen.1, bottom_shift)
        } else {
            generic_device_hints(c.screen.0, c.screen.1, bottom_shift)
        };
        let mut prompt = build_task_prompt(&case, &know, &hints);
        if walkthrough {
            prompt.push_str(WALKTHROUGH_NOTE);
        }
        if let (Some(url), true) = (&web, ios) {
            prompt.push_str(&format!("\n\n本次在 iOS 模拟器的 Safari 里测网页，页面已经打开：{}\n只在这个网页里操作；launch_app / restart_app 会重新打开它。iOS 没有返回键，back 是从屏幕左边缘往右滑。", without_query(url)));
        } else if let Some(url) = &web {
            prompt.push_str(&format!("\n\n本次在安卓手机浏览器里测网页，页面已经打开：{}\n只在这个网页里操作；launch_app / restart_app 会重新打开它。", without_query(url)));
        } else if a.target.is_web() {
            prompt.push_str("\n\n本次测的是被测 App 内嵌的网页：按步骤从 App 里进入，不要打开手机浏览器。");
        }
        let warnings = rep.clone();
        let upload = {
            let (dir, rep, base, token, send) = (run_dir.clone(), rep.clone(), c.platform_http.clone(), c.node_token.clone(), send.clone());
            async move { upload_recordings(&dir, &rep, &base, &token, &*send).await }
        };
        let mut recorder = if ios {
            Recorder::start_ios(&serial, &run_dir, device.clone(), move |msg| warnings.recording_warn(msg), upload).await
        } else {
            Recorder::start(&serial, &run_dir, adb, device.clone(), move |msg| warnings.recording_warn(msg), upload).await
        };
        rep.log("info", "执行员开始".into());
        let execution_dir = run_dir.clone();
        let execution = track_execution(
            &run_dir, &rep, &c.platform_http, &c.node_token,
            async {
                let summary = match (&agy_exec, &openai_exec) {
                    (Some(agy), _) => agent::agy_exec::run_executor(agy, &prompt, &execution_dir).await,
                    (None, Some(openai)) => agent::openai_exec::run_executor(openai, &prompt, &execution_dir).await,
                    (None, None) => execute(o, prompt, execution_dir).await,
                };
                recorder.stop().await;
                summary
            },
            &*send,
        ).await;
        let sum = &execution.summary;
        rep.log("info", format!("执行员结束：模型 {:?} 强度 {:?} 用时 {:.0}s 工具调用 {} 次", sum.model, sum.effort, sum.wall_s, sum.tool_calls));
        if let Some(f) = &secrets_file {
            let _ = std::fs::remove_file(f); // MCP 没来得及读也不留明文
        }
        let teardown = self.finish_device(&serial, web.as_ref().map(|_| browser.as_str()), ios).await;
        drop(device);
        recorder.wait_for_upload().await;
        if teardown != SetupResult::Ok {
            rep.mark_cleanup_failed();
            // 收尾失败的页面和 stderr 可能带账号信息。只发固定文案，独立判定仍使用执行证据。
            rep.log("warn", "执行后恢复环境失败，账号需要清理。".into());
        }
        self.report_execution(&a, rep, &run_dir, execution, judge_opts).await;
    }

    async fn report_execution(&self, a: &RunAssign, rep: Reporter, run_dir: &Path, execution: Execution, judge_opts: ClaudeOpts) {
        let Execution { summary: sum, trace, uploaded } = execution;
        let cost = Some(json!({"model": sum.model, "effort": sum.effort, "wall_s": sum.wall_s, "tool_calls": sum.tool_calls, "tokens": sum.tokens.as_ref().map(|t| format!("{t:?}"))}));
        if sum.quota_exhausted {
            return rep.quota_exhausted(a.executor.source);
        }
        // 规则 7：命令失败要把原始错误给用户看。Summary 里已经记着 CLI 的错误输出尾部和退出码，不能丢；
        // 没有错误输出就如实说没有，不编造原因。
        let code = sum.exit_code.map_or_else(|| "未知".to_string(), |c| c.to_string());
        let detail = match &sum.error {
            Some(error) => format!("原始错误（退出码 {code}）：{error}"),
            None => format!("没有错误输出，退出码 {code}"),
        };
        let Some(trace) = trace else {
            return rep.blocked(BlockedReason::Other, format!("执行员没有留下轨迹。（{detail}）"));
        };
        let result = trace.result.as_deref().unwrap_or_default();
        let reason = trace.reason.unwrap_or_default();
        let verdict = match result {
            "passed" => Verdict::Passed,
            "failed" => Verdict::Failed,
            "uncertain" => Verdict::Uncertain,
            // 执行员自己标「受阻」：如果它其实走完了步骤、留下了证据，只是对证据没把握（如图标被编号遮住），
            // 这不是链路 / 环境故障，应交给独立 Judge 看原图判定；只有没留下任何步骤、或被看门狗判卡住 / 超时才算受阻
            "blocked" if !trace.steps.is_empty() && !sum.stalled && !sum.timed_out => Verdict::Uncertain,
            "blocked" => return rep.blocked(BlockedReason::Stuck, format!("执行员判定受阻：{reason}")),
            _ => {
                return rep.blocked(
                    if sum.stalled { BlockedReason::Stuck } else { BlockedReason::Other },
                    format!("执行员没有给出结论。{reason}（{detail}）"),
                );
            }
        };
        rep.executor_done(verdict, reason.clone(), cost);
        // 走查只记流程，不经过 Judge
        if a.kind == RunKind::Walkthrough {
            return rep.judge_done(JudgeStatus::NotRun, FinalResult::Uncertain, vec![]);
        }

        // 3. 判定员按角色配置复核本次轨迹。
        // 有其他判定员：所有判定员同时评审同一份证据，各自出结论；单判定员走下面原来的流程，行为不变。
        if !a.extra_judges.is_empty() {
            return self.judge_with_several(a, &rep, run_dir, result, &reason, judge_opts, &uploaded).await;
        }
        let judge_source = a.judge.source;
        if !matches!(judge_source, ModelSource::ClaudeCli | ModelSource::Agy) || self.0.evidence_bin.as_os_str().is_empty() {
            if !matches!(judge_source, ModelSource::ClaudeCli | ModelSource::Agy) {
                rep.log("warn", format!("判定员来源 {judge_source:?} 还没有实现，本次不判定，转待人工确认"));
            }
            return rep.judge_done(JudgeStatus::NotRun, FinalResult::Uncertain, vec![]);
        }
        let mut outcome = if judge_source == ModelSource::Agy {
            // agy 的模型名里已带推理强度，不再单独传 effort
            let opts = agent::agy_cli::AgyOpts { model: a.judge.model.clone(), ..Default::default() };
            run_judge_agy(&opts, &a.case, result, &reason, run_dir, &self.0.evidence_bin).await
        } else {
            let opts = ClaudeOpts {
                model: a.judge.model.clone(),
                effort: a.judge.effort.clone(),
                cwd: Some(run_dir.to_path_buf()),
                ..judge_opts
            };
            run_judge(&opts, &a.case, result, &reason, run_dir, &self.0.evidence_bin).await
        };
        for item in &mut outcome.items {
            let cited = item.file_refs.len();
            // Judge 已核验步骤文字的引用，节点通过步骤消息上报这些步骤。
            item.file_refs.retain(|reference| {
                reference.starts_with("step:") || uploaded.contains(reference)
            });
            if item.file_refs.len() < cited {
                item.evidence.push_str(if item.file_refs.is_empty() { "（引用的截图上传失败）" } else { "（部分截图上传失败）" });
            }
        }
        let cost = outcome.cost_usd.map_or_else(|| "未返回".to_owned(), |usd| format!("{usd:.6} 美元"));
        rep.log("info", format!("判定结束，用时 {:.1} 秒，折算费用 {cost}", outcome.wall_s));
        if outcome.status != JudgeStatus::Completed {
            rep.save_judge_output(run_dir, 0, &outcome.reason, &outcome.raw);
            rep.log("warn", outcome.reason);
        }
        rep.judge_done(outcome.status, outcome.final_result, outcome.items);
        if outcome.quota_exhausted {
            rep.quota_exhausted(judge_source);
        }
    }

    /// 一个判定员评审一次。来源还没实现、或没有证据工具时，如实返回「没运行」（待人工确认），不编造结论。
    async fn judge_one(&self, role: &RoleModel, a: &RunAssign, result: &str, reason: &str, run_dir: &Path, judge_opts: &ClaudeOpts, uploaded: &std::collections::HashSet<String>) -> agent::judge::JudgeOutcome {
        let not_run = |why: String| agent::judge::JudgeOutcome {
            status: JudgeStatus::NotRun,
            final_result: FinalResult::Uncertain,
            items: vec![],
            reason: why,
            disagreement: String::new(),
            quota_exhausted: false,
            cost_usd: None,
            wall_s: 0.0,
            raw: String::new(),
        };
        if !matches!(role.source, ModelSource::ClaudeCli | ModelSource::Agy) {
            return not_run(format!("判定员来源 {:?} 还没有实现，这个判定员没有评审，转待人工确认", role.source));
        }
        if self.0.evidence_bin.as_os_str().is_empty() {
            return not_run("没有证据工具，这个判定员没有评审，转待人工确认".into());
        }
        let mut outcome = if role.source == ModelSource::Agy {
            let opts = agent::agy_cli::AgyOpts { model: role.model.clone(), ..Default::default() };
            run_judge_agy(&opts, &a.case, result, reason, run_dir, &self.0.evidence_bin).await
        } else {
            let opts = ClaudeOpts { model: role.model.clone(), effort: role.effort.clone(), cwd: Some(run_dir.to_path_buf()), ..judge_opts.clone() };
            run_judge(&opts, &a.case, result, reason, run_dir, &self.0.evidence_bin).await
        };
        for item in &mut outcome.items {
            let cited = item.file_refs.len();
            item.file_refs.retain(|reference| reference.starts_with("step:") || uploaded.contains(reference));
            if item.file_refs.len() < cited {
                item.evidence.push_str(if item.file_refs.is_empty() { "（引用的截图上传失败）" } else { "（部分截图上传失败）" });
            }
        }
        outcome
    }

    /// 多个判定员：**同时**评审同一份证据（互不知道对方的结论），每个人的结果单独上报、单独记录；
    /// 最终结果由服务端汇总（都完成且一致才采用，否则待人工确认）。这里也按同样的规则算一份给 `judge_done`，服务端以自己的为准。
    #[allow(clippy::too_many_arguments)]
    async fn judge_with_several(&self, a: &RunAssign, rep: &Reporter, run_dir: &Path, result: &str, reason: &str, judge_opts: ClaudeOpts, uploaded: &std::collections::HashSet<String>) {
        let roles: Vec<&RoleModel> = std::iter::once(&a.judge).chain(a.extra_judges.iter()).collect();
        rep.log("info", format!("{} 个判定员同时评审", roles.len()));
        let outcomes = futures_util::future::join_all(roles.iter().map(|role| self.judge_one(role, a, result, reason, run_dir, &judge_opts, uploaded))).await;
        let mut opinions = Vec::new();
        for (seq, (role, outcome)) in roles.iter().zip(&outcomes).enumerate() {
            let cost = outcome.cost_usd.map_or_else(|| "未返回".to_owned(), |usd| format!("{usd:.6} 美元"));
            rep.log("info", format!("判定员 {} 评审结束：{:?}，用时 {:.1} 秒，折算费用 {cost}", seq + 1, outcome.final_result, outcome.wall_s));
            if outcome.status != JudgeStatus::Completed {
                rep.log("warn", format!("判定员 {} 没有完成评审：{}", seq + 1, outcome.reason));
                rep.save_judge_output(run_dir, seq, &outcome.reason, &outcome.raw);
            }
            opinions.push(JudgeOpinion {
                seq: seq as u32,
                judge: (*role).clone(),
                judge_status: outcome.status,
                final_result: outcome.final_result,
                items: if outcome.status == JudgeStatus::Completed { outcome.items.clone() } else { vec![] },
            });
        }
        let (status, final_result) = protocol::consensus(&opinions.iter().map(|o| (o.judge_status, o.final_result)).collect::<Vec<_>>());
        let primary_items = opinions.first().map(|o| o.items.clone()).unwrap_or_default();
        rep.judge_opinions(opinions);
        rep.judge_done(status, final_result, primary_items);
        for (role, outcome) in roles.iter().zip(&outcomes) {
            if outcome.quota_exhausted {
                rep.quota_exhausted(role.source);
            }
        }
    }
}

#[cfg(test)]
#[path = "real_tests.rs"]
mod tests;
