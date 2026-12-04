//! 角色可用性检测：配完角色后，在节点本机真的探一下这个来源能不能用。
//!
//! - Claude / Gemini（agy）：先查本机登录（只接受会员 / 个人账号），再真调一次模型（一句极短的提示）。
//! - Codex：先查 `codex login status`（只接受 ChatGPT 登录），再用 `codex exec` 真调一次模型（只读沙箱、不落会话）。
//! - DeepSeek：运行器还在开发中，如实报失败，不假装可用。
//!
//! 失败时给用户看原始错误（截断到 300 字），不得带 Key；这里没有任何路径会读到 Key。

use std::time::Duration;

use protocol::{CheckStatus, ModelSource};


use crate::{agy_cli, claude_cli};

const PROMPT: &str = "这是一次可用性检测。请只回复两个字母：OK";
const MAX_DETAIL: usize = 300;

#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub status: CheckStatus,
    pub detail: String,
}

fn short(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_DETAIL {
        return text.to_string();
    }
    let cut: String = text.chars().take(MAX_DETAIL).collect();
    format!("{cut}…（已截断）")
}

fn probe(status: CheckStatus, detail: impl Into<String>) -> Probe {
    Probe { status, detail: detail.into() }
}

/// 探测一个来源 + 模型。`model` 来自角色配置，代码里不写死。
pub async fn check(source: ModelSource, model: Option<&str>) -> Probe {
    check_with(source, model, &claude_cli::ClaudeOpts::default(), &agy_cli::AgyOpts::default(), "codex").await
}

/// 命令行路径可注入，测试里换成假脚本。
pub async fn check_with(source: ModelSource, model: Option<&str>, claude: &claude_cli::ClaudeOpts, agy: &agy_cli::AgyOpts, _codex_bin: &str) -> Probe {
    match source {
        ModelSource::ClaudeCli => check_claude(model, claude).await,
        ModelSource::Agy => check_agy(model, agy).await,
        ModelSource::CodexExec => probe(CheckStatus::Failed, crate::casegen::CODEX_DISABLED),
        ModelSource::DeepSeek => probe(CheckStatus::Failed, "DeepSeek 的运行器还在开发中，暂时不能检测"),
        ModelSource::OpenAiApi => probe(CheckStatus::Failed, "OpenAI API 的 Key 在服务端，节点不能检测；请在服务端角色里检测"),
    }
}

async fn check_claude(model: Option<&str>, base: &claude_cli::ClaudeOpts) -> Probe {
    if let Err(reason) = claude_cli::check_login(base).await {
        return probe(CheckStatus::NotLoggedIn, reason);
    }
    let opts = claude_cli::ClaudeOpts { model: model.map(str::to_owned), total_timeout: Duration::from_secs(90), ..base.clone() };
    let out = claude_cli::run_text_only(&opts, PROMPT).await;
    match out.failure {
        None if !out.text.trim().is_empty() => probe(CheckStatus::Ok, "已真实调用一次模型，响应正常"),
        None => probe(CheckStatus::Failed, "调用成功但模型没有返回内容"),
        Some(claude_cli::Failure::Quota(m)) => probe(CheckStatus::QuotaExhausted, short(&m)),
        Some(claude_cli::Failure::Auth(m)) => probe(CheckStatus::NotLoggedIn, short(&m)),
        Some(claude_cli::Failure::Exit { code, stderr }) => probe(CheckStatus::Failed, short(&format!("命令行异常退出（退出码 {code:?}）：{stderr}"))),
        Some(claude_cli::Failure::Result { message, .. }) => probe(CheckStatus::Failed, short(&message)),
        Some(other) => probe(CheckStatus::Failed, short(&format!("{other:?}"))),
    }
}

async fn check_agy(model: Option<&str>, base: &agy_cli::AgyOpts) -> Probe {
    if let Err(reason) = agy_cli::check_login(base).await {
        return probe(CheckStatus::NotLoggedIn, reason);
    }
    let opts = agy_cli::AgyOpts { model: model.map(str::to_owned), total_timeout: Duration::from_secs(120), ..base.clone() };
    let out = agy_cli::run(&opts, PROMPT).await;
    match out.failure {
        None if !out.violations.is_empty() || !out.denied.is_empty() => probe(CheckStatus::Failed, "模型在检测里调用了不该用的工具，已拦下"),
        None if !out.text.trim().is_empty() => probe(CheckStatus::Ok, "已真实调用一次模型，响应正常"),
        None => probe(CheckStatus::Failed, "调用成功但模型没有返回内容"),
        Some(agy_cli::Failure::Quota(m)) => probe(CheckStatus::QuotaExhausted, short(&m)),
        Some(agy_cli::Failure::Auth(m)) => probe(CheckStatus::NotLoggedIn, short(&m)),
        Some(other) => probe(CheckStatus::Failed, short(&format!("{other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deepseek还没实现时如实报失败() {
        let p = check(ModelSource::DeepSeek, Some("m")).await;
        assert_eq!(p.status, CheckStatus::Failed);
        assert!(p.detail.contains("开发中"));
    }

    #[tokio::test]
    async fn codex_已停用_不运行命令行() {
        let p = check_with(ModelSource::CodexExec, Some("m"), &Default::default(), &Default::default(), "/不存在的/codex").await;
        assert_eq!(p.status, CheckStatus::Failed);
        assert!(p.detail.contains("已停用"));
    }

    #[tokio::test]
    #[ignore]
    async fn 真实探测() {
        let models = [(ModelSource::ClaudeCli, "claude-opus-5-5"), (ModelSource::Agy, "gemini-4-neon-high")];
        for (source, model) in models {
            let p = check(source, Some(model)).await;
            println!("{source:?}：{:?}｜{}", p.status, p.detail);
        }
    }

    #[test]
    fn 过长的原始错误被截断() {
        let long = "错".repeat(1000);
        let s = short(&long);
        assert!(s.chars().count() < 320 && s.contains("已截断"));
    }
}
