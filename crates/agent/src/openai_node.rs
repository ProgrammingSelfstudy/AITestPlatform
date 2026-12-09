//! 节点侧用 OpenAI：请求交给平台服务端转发。节点上没有 Key，只有服务端发的授权。
//!
//! 请求和回答的内容不写日志。不自动重试：花钱的请求失败了就如实上报。

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

/// 造一个带节点认证头、指向转发接口的 PUT 请求。认证信息由节点给，这里不接触。
pub type RequestFactory = Arc<dyn Fn() -> Result<reqwest::RequestBuilder, String> + Send + Sync>;

pub const PATH: &str = "/api/node/openai/responses";
const TIMEOUT: Duration = Duration::from_secs(660);

#[derive(Clone)]
pub struct Gateway {
    request: RequestFactory,
    grant: Uuid,
}

#[derive(Debug, Clone)]
pub struct GatewayError {
    /// 服务端给的分类：refused / no_grant / quota_exhausted / ...
    pub kind: String,
    pub message: String,
}

impl GatewayError {
    /// 额度或费用上限到了：要暂停并告诉用户
    pub fn out_of_quota(&self) -> bool {
        self.kind == "quota_exhausted" || (self.kind == "refused" && self.message.contains("上限"))
    }
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OpenAI 调用失败（{}）：{}", self.kind, self.message)
    }
}

fn error(kind: &str, message: impl Into<String>) -> GatewayError {
    GatewayError { kind: kind.into(), message: message.into() }
}

impl Gateway {
    pub fn new(request: RequestFactory, grant: Uuid) -> Self {
        Self { request, grant }
    }

    /// 发一轮。返回服务端回的 `{output, text, usage, cost_usd}`。
    pub async fn turn(&self, instructions: &str, input: &[Value], tools: &[Value]) -> Result<Value, GatewayError> {
        let body = json!({ "grant_id": self.grant, "instructions": instructions, "input": input, "tools": tools });
        let request = (self.request)().map_err(|e| error("network", e))?;
        let response = request.timeout(TIMEOUT).json(&body).send().await.map_err(|e| error("network", format!("连不上平台：{}", e.without_url())))?;
        let status = response.status();
        let body: Value = response.json().await.map_err(|_| error("network", format!("平台回答看不懂（HTTP {}）", status.as_u16())))?;
        if status.is_success() {
            return Ok(body);
        }
        Err(error(body["kind"].as_str().unwrap_or("server"), body["message"].as_str().unwrap_or("平台没有说明原因")))
    }

    /// 纯文本或带图的一问一答（生成用例、管理员、群发言）。没有任何工具。
    pub async fn text(&self, system: &str, prompt: &str, images: &[crate::casegen::Image], timeout: Duration) -> crate::casegen::Outcome {
        use base64::Engine as _;
        let started = std::time::Instant::now();
        let mut content = vec![json!({ "type": "input_text", "text": prompt })];
        for image in images {
            let data = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
            content.push(json!({ "type": "input_image", "image_url": format!("data:{};base64,{data}", image.media_type) }));
        }
        let input = [json!({ "role": "user", "content": content })];
        let result = tokio::time::timeout(timeout, self.turn(system, &input, &[])).await;
        let mut outcome = crate::casegen::Outcome { wall_s: started.elapsed().as_secs_f64(), ..Default::default() };
        match result {
            Err(_) => outcome.failure = Some(format!("超过时限 {} 秒", timeout.as_secs())),
            Ok(Err(e)) => {
                outcome.quota_exhausted = e.out_of_quota();
                outcome.failure = Some(e.to_string());
            }
            Ok(Ok(reply)) => match reply["text"].as_str().filter(|t| !t.trim().is_empty()) {
                Some(text) => outcome.text = text.to_string(),
                None => outcome.failure = Some("模型没有返回内容".into()),
            },
        }
        outcome
    }

    /// 角色检测：真实调用一次。
    pub async fn check(&self) -> crate::probe::Probe {
        let input = [json!({ "role": "user", "content": "只回复两个字母：OK" })];
        match self.turn("这是连通性检测。", &input, &[]).await {
            Ok(_) => crate::probe::Probe { status: protocol::CheckStatus::Ok, detail: "经平台服务端调用成功".into() },
            Err(e) => {
                let status = if e.out_of_quota() { protocol::CheckStatus::QuotaExhausted } else { protocol::CheckStatus::Failed };
                crate::probe::Probe { status, detail: e.to_string() }
            }
        }
    }
}
