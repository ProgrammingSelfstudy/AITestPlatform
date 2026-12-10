//! 页面发起的试跑：节点轮询平台、领取本节点的试跑、在指定的手机上跑录制用例的脚本、回报。
//!
//! - 只领**本节点**的试跑（节点身份由令牌和节点密钥确认）：谁发起谁用自己的手机（规则 9）。
//! - 一次只跑一个。和 AI 执行、回归共用同一把按序列号的本地设备锁；服务端领取时也按事实排除被占用的手机。
//! - 账号：领到的试跑带账号时，节点向平台取**一次**明文，只经 stdin 交给 pytest 插件（规则 2）：
//!   不进命令行、环境变量、日志；回报的输出里再按明文精确替换成占位符。
//! - 结论：脚本跑出的通过 / 失败如实回报；前置状态失败、关房失败、超时、取不到账号这类环境问题报「出错」。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::selfcheck_run::{environment_failure, run_pytest_with, write_package, CheckConfig};

/// 试跑需要的节点配置。和自检 / 回归的区别：手机不固定，每次用领到的那台。
pub struct TrialConfig {
    pub platform_http: Url,
    pub node_token: String,
    pub node_id: Uuid,
    pub python: String,
    pub automation_dir: PathBuf,
    pub audio_dir: PathBuf,
    pub state_dir: PathBuf,
    pub package: String,
    pub activity: String,
    /// 各手机的底部坐标偏移
    pub bottom_shift: HashMap<String, i32>,
    /// 设备白名单（空 = 不限）：不在白名单里的手机不跑
    pub allow: Vec<String>,
    pub timeout: Duration,
    pub work_dir: PathBuf,
}

impl TrialConfig {
    fn check(&self, serial: &str) -> CheckConfig {
        CheckConfig {
            platform_http: self.platform_http.clone(),
            node_token: self.node_token.clone(),
            node_id: self.node_id,
            python: self.python.clone(),
            automation_dir: self.automation_dir.clone(),
            audio_dir: self.audio_dir.clone(),
            state_dir: self.state_dir.clone(),
            package: self.package.clone(),
            activity: self.activity.clone(),
            serial: serial.to_string(),
            bottom_shift: self.bottom_shift.get(serial).copied().unwrap_or(0),
            timeout: self.timeout,
            work_dir: self.work_dir.clone(),
        }
    }

    fn url(&self, segments: &[&str]) -> anyhow::Result<Url> {
        let mut url = self.platform_http.clone();
        url.path_segments_mut().map_err(|_| anyhow::anyhow!("平台地址不能带路径"))?.pop_if_empty().extend(segments);
        Ok(url)
    }

    fn authed(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        crate::with_node_secret(request.bearer_auth(&self.node_token).header("X-Node-Id", self.node_id.to_string()))
    }
}

#[derive(Deserialize)]
struct Claimed {
    id: Uuid,
    code: String,
    script: String,
    start_state: String,
    serial: String,
    has_account: bool,
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

/// 结论：passed / failed / error，加给人看的说明和（已脱敏的）输出。
#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub status: &'static str,
    pub detail: String,
    pub output: String,
}

/// 把输出里的明文账号密码和设备序列号换掉。先长后短，免得短的把长的切坏。
pub fn redact(text: &str, secrets: &[(&str, &str)]) -> String {
    let mut pairs: Vec<&(&str, &str)> = secrets.iter().filter(|(value, _)| value.chars().count() >= 3).collect();
    pairs.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    pairs.iter().fold(text.to_string(), |acc, (value, placeholder)| acc.replace(value, placeholder))
}

/// JUnit 报告中必须恰好有一个目标用例。收集错误、跳过、报告缺失均不能证明它通过。
fn testcase_outcome(report: &str) -> Option<&'static str> {
    let xml = roxmltree::Document::parse(report).ok()?;
    let mut cases = xml.descendants().filter(|n| n.has_tag_name("testcase"));
    let case = cases.next()?;
    if cases.next().is_some() || case.attribute("name") != Some("test_recorded_case") {
        return None;
    }
    if case.children().any(|n| n.has_tag_name("skipped") || n.has_tag_name("error")) {
        return Some("error");
    }
    if case.children().any(|n| n.has_tag_name("failure")) {
        return Some("failed");
    }
    Some("passed")
}

fn classify(code: Option<i32>, output: &str, report: &str) -> Verdict {
    let tail = |n: usize| -> String {
        let chars: Vec<char> = output.trim().chars().collect();
        chars[chars.len().saturating_sub(n)..].iter().collect()
    };
    match (code, testcase_outcome(report)) {
        (Some(0), Some("passed")) => Verdict { status: "passed", detail: tail(2000).lines().last().unwrap_or("通过").to_string(), output: tail(18000) },
        (Some(1), Some("failed")) => Verdict { status: "failed", detail: format!("脚本失败：\n{}", tail(1500)), output: tail(18000) },
        _ => Verdict {
            status: "error",
            detail: format!("{}，未得到有效试跑结论（退出码 {}）：\n{}",
                environment_failure(output).unwrap_or("目标用例未正常完成"),
                code.map_or_else(|| "未知".into(), |c| c.to_string()), tail(1500)),
            output: tail(18000),
        },
    }
}

/// 节点刚启动：这个进程肯定没有在跑试跑，之前领走而没回报的作废，放回账号和手机。
pub async fn abandon_stale(cfg: &TrialConfig) -> anyhow::Result<()> {
    let client = crate::platform_client(Duration::from_secs(30))?;
    let response = cfg.authed(client.put(cfg.url(&["api", "node", "trial-runs", "abandon"])?)).send().await.context("连不上平台服务端")?;
    if response.status() != StatusCode::NO_CONTENT {
        bail!("作废旧的试跑失败：平台返回 {}", response.status());
    }
    Ok(())
}

/// 领一个试跑并跑完，返回是否处理了一个。
pub async fn poll_once(cfg: &TrialConfig) -> anyhow::Result<bool> {
    let client = crate::platform_client(Duration::from_secs(30))?;
    let response = cfg.authed(client.put(cfg.url(&["api", "node", "trial-runs", "claim"])?)).send().await.context("连不上平台服务端")?;
    let claimed: Claimed = match response.status() {
        StatusCode::NO_CONTENT => return Ok(false),
        StatusCode::OK => response.json().await.context("平台返回的试跑格式不对")?,
        other => bail!("领取试跑失败：平台返回 {other}"),
    };
    tracing::info!("领到试跑 {}：{}", claimed.id, claimed.code);
    let started = Instant::now();
    let verdict = {
        // 和 AI 执行、回归共用按序列号的本地设备锁
        let _device = crate::recorder::lock_device(&claimed.serial).await;
        match run_trial(cfg, &client, &claimed).await {
            Ok(v) => v,
            Err(error) => Verdict { status: "error", detail: redact(&format!("{error:#}"), &[(claimed.serial.as_str(), "（设备序列号）")]), output: String::new() },
        }
    };
    report(cfg, &client, claimed.id, &verdict, started.elapsed()).await?;
    Ok(true)
}

async fn run_trial(cfg: &TrialConfig, client: &reqwest::Client, claimed: &Claimed) -> anyhow::Result<Verdict> {
    if !cfg.allow.is_empty() && !cfg.allow.contains(&claimed.serial) {
        bail!("这台手机不在本节点的设备白名单（HAFA_DEVICE_ALLOW）里，没有跑");
    }
    let credentials = if claimed.has_account {
        let response = cfg.authed(client.get(cfg.url(&["api", "node", "trial-runs", &claimed.id.to_string(), "credentials"])?)).send().await.context("取账号时连不上平台服务端")?;
        match response.status() {
            StatusCode::OK => Some(response.json::<Credentials>().await.context("平台返回的账号格式不对")?),
            StatusCode::SERVICE_UNAVAILABLE => bail!("平台没有配置账号密钥（HAFA_ACCOUNTS_KEY），取不到账号"),
            other => bail!("取试跑账号失败：平台返回 {other}"),
        }
    } else {
        None
    };
    let check = cfg.check(&claimed.serial);
    std::fs::create_dir_all(&cfg.work_dir).context("无法创建试跑工作目录")?;
    let driver = include_str!("../../../automation/hafa_automation/recorder/trial_case.py");
    let root = write_package(&cfg.work_dir, &BTreeMap::from([("test_recording.py".into(), driver.to_owned())]))?;
    // 有账号时给插件一个租约标识（它据此从 stdin 读凭证）；凭证本身只走 stdin
    let mut env = vec![
        ("HAFA_START_STATE".into(), claimed.start_state.clone()),
        ("HAFA_TRIAL_CASE".into(), claimed.code.clone()),
        ("PYTEST_ADDOPTS".into(), "--junitxml=trial-result.xml --confcutdir=.".into()),
    ];
    let stdin = credentials.as_ref().map(|c| json!({"username": c.username, "password": c.password}).to_string());
    if credentials.is_some() {
        env.push(("HAFA_ACCOUNT_ID".into(), format!("trial-{}", claimed.id)));
    }
    let result = async {
        std::fs::write(root.join("recording.txt"), &claimed.script).context("无法写入录制步骤")?;
        run_pytest_with(&check, &root, &env, stdin.as_deref(), "试跑").await
    }.await;
    let report = std::fs::read_to_string(root.join("trial-result.xml")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&root);
    let mut secrets: Vec<(&str, &str)> = vec![(claimed.serial.as_str(), "（设备序列号）")];
    if let Some(c) = &credentials {
        secrets.push((c.password.as_str(), "{{account.password}}"));
        secrets.push((c.username.as_str(), "{{account.username}}"));
    }
    let (code, output) = result.map_err(|e| anyhow::anyhow!(redact(&format!("{e:#}"), &secrets)))?;
    let mut verdict = classify(code, &output, &report);
    verdict.detail = redact(&verdict.detail, &secrets);
    verdict.output = redact(&verdict.output, &secrets);
    Ok(verdict)
}

/// 回报结果。瞬时网络错误和 5xx 重试（最多 3 次）；服务端明确拒绝（试跑已被作废等）不重试。
async fn report(cfg: &TrialConfig, client: &reqwest::Client, id: Uuid, v: &Verdict, elapsed: Duration) -> anyhow::Result<()> {
    let target = cfg.url(&["api", "node", "trial-runs", &id.to_string(), "result"])?;
    let body = json!({"status": v.status, "detail": v.detail, "output": v.output, "duration_ms": elapsed.as_millis().min(u64::MAX as u128) as u64});
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        match cfg.authed(client.put(target.clone())).json(&body).send().await {
            Ok(r) if r.status() == StatusCode::NO_CONTENT => return Ok(()),
            Ok(r) if r.status().is_server_error() => last = format!("平台返回 {}", r.status()),
            Ok(r) => bail!("回报试跑结果被平台拒绝：{}（{}）", r.status(), r.text().await.unwrap_or_default()),
            Err(e) => last = format!("连不上平台服务端：{e}"),
        }
    }
    bail!("回报试跑结果失败（已重试 3 次）：{last}。试跑会一直显示运行中，直到超时作废")
}

/// 一直轮询。出错只记日志、下一轮再试，不退出。
pub async fn serve(cfg: TrialConfig, interval: Duration) {
    let mut wait = Duration::from_secs(2);
    while let Err(error) = abandon_stale(&cfg).await {
        tracing::warn!("启动时作废旧试跑失败，{} 秒后重试：{error:#}", wait.as_secs());
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(60));
    }
    loop {
        match poll_once(&cfg).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => tracing::warn!("处理试跑出错：{error:#}"),
        }
        tokio::time::sleep(interval).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 结果归类_通过失败和环境问题分开() {
        let report = |inner: &str| format!(r#"<testsuites><testsuite><testcase name="test_recorded_case">{inner}</testcase></testsuite></testsuites>"#);
        assert_eq!(classify(Some(0), "1 passed", &report("")).status, "passed");
        assert_eq!(classify(Some(1), "等待超时", &report("<failure/>")).status, "failed");
        assert_eq!(classify(Some(1), "准备前置状态失败", &report("<error/>")).status, "error");
        assert_eq!(classify(Some(0), "1 skipped", &report("<skipped/>")).status, "error");
        assert_eq!(classify(Some(0), "1 passed", "").status, "error");
        assert_eq!(classify(Some(0), "1 passed", &report("").replace("test_recorded_case", "test_other")).status, "error");
        assert_eq!(classify(Some(5), "no tests ran", "").status, "error");
        assert_eq!(classify(None, "", &report("")).status, "error");
    }

    #[test]
    fn 输出里的明文和序列号都换成占位符_长的先换() {
        let out = redact("login qa@x.com / pw qa@x.com-pass on R5CR123", &[("R5CR123", "（设备序列号）"), ("qa@x.com", "{{account.username}}"), ("qa@x.com-pass", "{{account.password}}")]);
        assert_eq!(out, "login {{account.username}} / pw {{account.password}} on （设备序列号）");
        assert_eq!(redact("ab", &[("ab", "X")]), "ab", "太短的值不替换，免得误伤");
    }
}
