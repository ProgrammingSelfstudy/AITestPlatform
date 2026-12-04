//! OpenAI API（Responses 接口）的最小客户端。只给**服务端**用：Key 在服务端本机（规则 1、2），节点要用也是请服务端转发。
//!
//! 不做自动重试、不换模型、不换来源。失败时返回已脱敏的原始错误，并说明这次有没有可能被计费，
//! 记账的人据此决定扣不扣预算（说不清就按扣算）。模型名由调用方从角色配置传入（规则 3）。

use std::time::Duration;

use serde_json::{json, Value};

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const MAX_DETAIL: usize = 600;

/// API Key。`Debug` 永远不输出内容；只在拼请求头时取用。
#[derive(Clone)]
pub struct OpenAiKey(String);

impl OpenAiKey {
    pub fn new(raw: &str) -> Option<Self> {
        let key = raw.trim();
        (!key.is_empty() && key.chars().all(|c| c.is_ascii_graphic())).then(|| Self(key.to_string()))
    }
}

impl std::fmt::Debug for OpenAiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenAiKey(<已隐藏>)")
    }
}

#[derive(Debug, Clone)]
pub struct Ask<'a> {
    pub model: &'a str,
    pub effort: Option<&'a str>,
    pub instructions: &'a str,
    pub input: &'a str,
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub text: String,
    pub usage: Usage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// Key 无效或没有权限
    Auth,
    /// 账户额度用完
    QuotaExhausted,
    /// 限流
    RateLimited,
    /// 接口返回的其他错误
    Api,
    /// 连不上
    Network,
    Timeout,
    /// 回答不完整（通常是到了输出上限）
    Incomplete,
}

/// 这次失败有没有花钱。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Billing {
    /// 确定没有计费（请求被拒或根本没发出去）
    None,
    /// 说不清（请求可能已经在执行）
    Unknown,
    /// 接口给了用量
    Known(Usage),
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub kind: FailureKind,
    /// 已脱敏、已截断的原始错误
    pub detail: String,
    pub billing: Billing,
}

fn fail(kind: FailureKind, detail: impl AsRef<str>, billing: Billing, key: &OpenAiKey) -> Failure {
    Failure { kind, detail: redact(detail.as_ref(), key), billing }
}

/// 去掉错误信息里的 Key：完整的 Key，以及接口回显的打码形式（`sk-abc***xyz`）。
fn redact(text: &str, key: &OpenAiKey) -> String {
    let text = text.replace(&key.0, "<已隐藏>");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("sk-") {
        out.push_str(&rest[..at]);
        out.push_str("<已隐藏>");
        rest = rest[at + 3..].trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '*'));
    }
    out.push_str(rest);
    match out.char_indices().nth(MAX_DETAIL) {
        Some((end, _)) => format!("{}…（已截断）", &out[..end]),
        None => out,
    }
}

fn usage_of(body: &Value) -> Option<Usage> {
    Some(Usage { input_tokens: body.pointer("/usage/input_tokens")?.as_u64()?, output_tokens: body.pointer("/usage/output_tokens")?.as_u64()? })
}

fn output_text(body: &Value) -> String {
    let parts = body["output"].as_array().into_iter().flatten().filter(|item| item["type"] == "message");
    parts
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter(|c| c["type"] == "output_text")
        .filter_map(|c| c["text"].as_str())
        .collect()
}

/// 一次带历史和工具的请求（节点上的岗位经服务端转发）。`input`、`tools` 由调用方先校验过。
#[derive(Debug, Clone)]
pub struct Turn<'a> {
    pub model: &'a str,
    pub effort: Option<&'a str>,
    pub instructions: &'a str,
    pub input: &'a Value,
    pub tools: &'a [Value],
    /// 要按固定结构回答时：`text.format`
    pub format: Option<&'a Value>,
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone)]
pub struct TurnReply {
    /// 原样的输出项（文字、工具调用、推理），下一轮要原样带回去
    pub output: Vec<Value>,
    pub text: String,
    pub usage: Usage,
}

/// 发一次请求；回答完整时返回整个响应和用量。
async fn send(base_url: &str, key: &OpenAiKey, body: &Value, timeout: Duration) -> Result<(Value, Option<Usage>), Failure> {
    // 不跟随重定向：Key 只发给配置的地址
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| fail(FailureKind::Network, e.to_string(), Billing::None, key))?;
    let url = format!("{}/responses", base_url.trim_end_matches('/'));
    let response = client.post(url).bearer_auth(&key.0).json(body).send().await.map_err(|e| {
        if e.is_connect() {
            fail(FailureKind::Network, format!("连不上 OpenAI：{e}"), Billing::None, key)
        } else if e.is_timeout() {
            fail(FailureKind::Timeout, "OpenAI 请求超时", Billing::Unknown, key)
        } else {
            fail(FailureKind::Network, format!("请求 OpenAI 失败：{e}"), Billing::Unknown, key)
        }
    })?;
    let status = response.status();
    let raw = response.text().await.map_err(|e| {
        let billing = if status.is_success() { Billing::Unknown } else { Billing::None };
        fail(FailureKind::Network, format!("读取 OpenAI 回答失败：{e}"), billing, key)
    })?;
    if !status.is_success() {
        let error: Value = serde_json::from_str(&raw).unwrap_or_default();
        let code = error.pointer("/error/code").and_then(Value::as_str).unwrap_or_default();
        let message = error.pointer("/error/message").and_then(Value::as_str).unwrap_or(&raw);
        let kind = match status.as_u16() {
            401 | 403 => FailureKind::Auth,
            429 if code == "insufficient_quota" => FailureKind::QuotaExhausted,
            429 => FailureKind::RateLimited,
            _ => FailureKind::Api,
        };
        // 5xx 时请求可能已经在执行
        let billing = if status.is_server_error() { Billing::Unknown } else { Billing::None };
        return Err(fail(kind, format!("OpenAI 返回 {}：{message}", status.as_u16()), billing, key));
    }
    let body: Value = serde_json::from_str(&raw).map_err(|_| fail(FailureKind::Api, "OpenAI 回答不是合法 JSON", Billing::Unknown, key))?;
    let usage = usage_of(&body);
    let billing = usage.map_or(Billing::Unknown, Billing::Known);
    if body["status"] != "completed" {
        let why = body.pointer("/incomplete_details/reason").or_else(|| body.pointer("/error/message")).and_then(Value::as_str).unwrap_or("未说明原因");
        return Err(fail(FailureKind::Incomplete, format!("OpenAI 回答不完整：{why}"), billing, key));
    }
    Ok((body, usage))
}

fn base_body(model: &str, effort: Option<&str>, instructions: &str, input: Value, max_output_tokens: u32) -> Value {
    let mut body = json!({
        "model": model,
        "instructions": instructions,
        "input": input,
        "max_output_tokens": max_output_tokens,
        "store": false,
    });
    if let Some(effort) = effort {
        body["reasoning"] = json!({ "effort": effort });
    }
    body
}

pub async fn respond(base_url: &str, key: &OpenAiKey, ask: &Ask<'_>, timeout: Duration) -> Result<Reply, Failure> {
    let body = base_body(ask.model, ask.effort, ask.instructions, json!(ask.input), ask.max_output_tokens);
    let (body, usage) = send(base_url, key, &body, timeout).await?;
    let billing = usage.map_or(Billing::Unknown, Billing::Known);
    let text = output_text(&body);
    match usage {
        Some(usage) if !text.trim().is_empty() => Ok(Reply { text, usage }),
        Some(_) => Err(fail(FailureKind::Api, "OpenAI 回答里没有文字", billing, key)),
        None => Err(fail(FailureKind::Api, "OpenAI 回答里没有用量，无法记账", Billing::Unknown, key)),
    }
}

pub async fn turn(base_url: &str, key: &OpenAiKey, turn: &Turn<'_>, timeout: Duration) -> Result<TurnReply, Failure> {
    let mut body = base_body(turn.model, turn.effort, turn.instructions, turn.input.clone(), turn.max_output_tokens);
    // 不让对方存会话，推理内容加密带回来，下一轮原样送回
    body["include"] = json!(["reasoning.encrypted_content"]);
    if !turn.tools.is_empty() {
        body["tools"] = json!(turn.tools);
        body["parallel_tool_calls"] = json!(false);
    }
    if let Some(format) = turn.format {
        body["text"] = json!({ "format": format });
    }
    let (body, usage) = send(base_url, key, &body, timeout).await?;
    let Some(usage) = usage else { return Err(fail(FailureKind::Api, "OpenAI 回答里没有用量，无法记账", Billing::Unknown, key)) };
    let output = body["output"].as_array().cloned().unwrap_or_default();
    if output.is_empty() {
        return Err(fail(FailureKind::Api, "OpenAI 回答是空的", Billing::Known(usage), key));
    }
    Ok(TurnReply { text: output_text(&body), output, usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 错误信息里的密钥和打码密钥都去掉() {
        let key = OpenAiKey::new("sk-proj-abcdefghij123456\n").unwrap();
        let text = redact("Incorrect API key provided: sk-proj-abcd****3456. 完整的 sk-proj-abcdefghij123456 也不行", &key);
        assert!(!text.contains("sk-") && !text.contains("3456"), "{text}");
        assert!(!format!("{key:?}").contains("abcd"));
    }

    #[test]
    fn 空白或带空格的密钥不接受() {
        assert!(OpenAiKey::new("  \n").is_none());
        assert!(OpenAiKey::new("sk-a b").is_none());
    }
}
