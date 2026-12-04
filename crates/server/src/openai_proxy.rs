//! 节点上的岗位用 OpenAI：节点把请求交给服务端，服务端加上 Key 转发（Key 只在服务端，规则 2）。
//!
//! 节点只能凭服务端发的授权调用：授权绑定节点、发起人、服务端角色（模型、价格、输出上限都由角色决定，节点指定不了）。
//! 请求内容按白名单收：只有自定义函数工具，图片只能内嵌在请求里——不让节点借这把 Key 用对方的联网工具或让对方去取网址。
//! 请求和回答的内容不写日志。

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use agent::openai_api::{FailureKind, Turn};

use crate::{AppState, openai};

/// 请求体上限：生成用例出大纲时要带上全部截图
pub const MAX_BODY: usize = 140 * 1024 * 1024;
const MAX_ITEMS: usize = 1000;
/// 一项工作（生成用例、一次回答）默认最多花这么多
pub const WORK_CAP_MICRO: i64 = 20_000_000;
/// 角色检测的上限。预留按单次输出上限（最大 32000 token）的最坏情况算，要放得下贵的模型；实际只花很少
pub const CHECK_CAP_MICRO: i64 = 5_000_000;
const MAX_TOOLS: usize = 40;
const MAX_IMAGES: usize = 100;
const MAX_INSTRUCTIONS: usize = 100_000;
/// 预留费用时一张图按这么多 token 算（实测 720×1600 约 1400，留足余量）
const IMAGE_TOKENS: u64 = 6000;

/// 要发的授权。
pub struct NewGrant {
    pub node_id: Uuid,
    pub user_id: Uuid,
    pub role_id: Uuid,
    /// 推理强度；不填用服务端角色的
    pub effort: Option<String>,
    pub task_id: Option<Uuid>,
    /// 群里的工作：同时受群上限约束
    pub group_id: Option<Uuid>,
    /// 不属于测试任务时的费用上限（百万分之一美元）；测试任务用任务自己的上限
    pub cap_micro: i64,
    pub ttl_s: i32,
}

/// 派活给节点时发一条授权。
pub async fn issue(pool: &PgPool, grant: &NewGrant) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "insert into openai_grants (node_id, user_id, role_id, task_id, cap_micro, expires_at, effort, group_id)
         values ($1, $2, $3, $4, $5, clock_timestamp() + make_interval(secs => $6), $7, $8) returning id",
    )
    .bind(grant.node_id)
    .bind(grant.user_id)
    .bind(grant.role_id)
    .bind(grant.task_id)
    .bind(grant.cap_micro)
    .bind(f64::from(grant.ttl_s))
    .bind(&grant.effort)
    .bind(grant.group_id)
    .fetch_one(pool)
    .await
}

/// 某个模型按哪个服务端角色定价（管理员在参数配置里填的，同一模型取最新的那个）。
pub async fn priced_role(pool: &PgPool, model: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("select id from server_roles where model = $1 and deleted_at is null order by created_at desc limit 1").bind(model).fetch_optional(pool).await
}

/// 给节点上的一项工作发授权。角色不是 OpenAI 或模型没有价格时没有授权。
pub async fn grant_for_role(pool: &PgPool, node: Uuid, user: Uuid, role: &protocol::RoleConfig, group: Option<Uuid>, ttl_s: i32) -> Result<Option<Uuid>, sqlx::Error> {
    if role.source != protocol::ModelSource::OpenAiApi {
        return Ok(None);
    }
    let Some(role_id) = priced_role(pool, &role.default.model).await? else { return Ok(None) };
    let grant = NewGrant { node_id: node, user_id: user, role_id, effort: role.default.effort.clone(), task_id: None, group_id: group, cap_micro: WORK_CAP_MICRO, ttl_s };
    issue(pool, &grant).await.map(Some)
}

/// 派发执行时发授权。执行员不是 OpenAI、任务没有发起人或模型没有价格时没有授权，节点会如实报受阻。
pub async fn grant_for_run(pool: &PgPool, node: Uuid, run: Uuid, executor: &protocol::RoleModel, timeout_s: u32) -> Result<Option<Uuid>, sqlx::Error> {
    if executor.source != protocol::ModelSource::OpenAiApi {
        return Ok(None);
    }
    let Some(model) = executor.model.as_deref() else { return Ok(None) };
    let Some(role_id) = priced_role(pool, model).await? else { return Ok(None) };
    let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as("select t.id, t.created_by from runs r join tasks t on t.id = r.task_id where r.id = $1").bind(run).fetch_optional(pool).await?;
    let Some((task, Some(user))) = row else { return Ok(None) };
    let group: Option<Uuid> = sqlx::query_scalar("select group_id from walkthroughs where run_id = $1").bind(run).fetch_optional(pool).await?;
    // 准备环境和排队设备要的时间另外留出
    let ttl_s = i32::try_from(timeout_s).unwrap_or(i32::MAX).saturating_add(3600);
    let grant = NewGrant { node_id: node, user_id: user, role_id, effort: executor.effort.clone(), task_id: Some(task), group_id: group, cap_micro: WORK_CAP_MICRO, ttl_s };
    issue(pool, &grant).await.map(Some)
}

/// 活干完就收回。
pub async fn close(pool: &PgPool, grant: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("update openai_grants set closed_at = clock_timestamp() where id = $1 and closed_at is null").bind(grant).execute(pool).await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    grant_id: Uuid,
    instructions: String,
    input: Vec<Value>,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    format: Option<Format>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Format {
    name: String,
    schema: Value,
}

struct Failed {
    status: StatusCode,
    kind: &'static str,
    message: String,
}

fn failed(status: StatusCode, kind: &'static str, message: impl Into<String>) -> Failed {
    Failed { status, kind, message: message.into() }
}

impl IntoResponse for Failed {
    fn into_response(self) -> axum::response::Response {
        (self.status, Json(json!({ "kind": self.kind, "message": self.message }))).into_response()
    }
}

fn database(error: sqlx::Error) -> Failed {
    tracing::error!("OpenAI 转发时数据库操作失败：{error}");
    failed(StatusCode::INTERNAL_SERVER_ERROR, "server", "服务端数据库操作失败")
}

pub(crate) async fn api_responses(State(st): State<AppState>, headers: HeaderMap, body: Result<Json<Request>, JsonRejection>) -> impl IntoResponse {
    let result = match forward(&st, &headers, body).await {
        Ok(reply) => reply.into_response(),
        Err(error) => error.into_response(),
    };
    ([(header::CACHE_CONTROL, "no-store")], result)
}

/// 节点身份：必须带得出自己的节点密钥（没发过密钥的节点也不放行，这里花的是钱）。
async fn node_with_secret(st: &AppState, headers: &HeaderMap) -> Result<Uuid, Failed> {
    let node = crate::node_identity(st, headers).await.map_err(|status| failed(status, "unauthorized", "节点身份校验失败"))?;
    let keyed: Option<bool> = sqlx::query_scalar("select secret_hash is not null from nodes where id = $1").bind(node).fetch_optional(st.pool()).await.map_err(database)?;
    if keyed != Some(true) {
        return Err(failed(StatusCode::FORBIDDEN, "unauthorized", "节点身份校验失败"));
    }
    Ok(node)
}

async fn forward(st: &AppState, headers: &HeaderMap, body: Result<Json<Request>, JsonRejection>) -> Result<Json<Value>, Failed> {
    // 先认身份再看内容
    let node = node_with_secret(st, headers).await?;
    let Json(request) = body.map_err(|e| failed(e.status(), "invalid", "请求格式无效"))?;
    let checked = check(&request).map_err(|why| failed(StatusCode::BAD_REQUEST, "invalid", why))?;

    // 授权要是这个节点的、没收回没过期；测试任务还得有正在进行的执行
    let row = sqlx::query(
        "select g.user_id, g.role_id, g.effort, g.task_id, g.group_id, gr.budget_api_micro as group_cap, coalesce(t.openai_cap_micro, g.cap_micro) as cap
         from openai_grants g left join tasks t on t.id = g.task_id left join groups gr on gr.id = g.group_id
         where g.id = $1 and g.node_id = $2 and g.closed_at is null and g.expires_at > clock_timestamp()
           and (g.task_id is null or exists (select 1 from runs r where r.task_id = g.task_id and r.status in ('assigned', 'running', 'judging', 'node_lost')))",
    )
    .bind(request.grant_id)
    .bind(node)
    .fetch_optional(st.pool())
    .await
    .map_err(database)?;
    let Some(row) = row else { return Err(failed(StatusCode::FORBIDDEN, "no_grant", "这项工作没有可用的授权（已结束、过期或不属于本节点）")) };
    let Some(mut role) = openai::load_role(st.pool(), row.get("role_id")).await.map_err(database)? else {
        return Err(failed(StatusCode::CONFLICT, "refused", "这个 OpenAI 角色已经删除"));
    };
    if let Some(effort) = row.get::<Option<String>, _>("effort") {
        role.effort = Some(effort);
    }
    let group = row.get::<Option<Uuid>, _>("group_id").map(|group_id| openai::GroupCap { group_id, cap_micro: row.get::<Option<i64>, _>("group_cap").unwrap_or(0) });
    let grant = openai::GrantCap { grant_id: request.grant_id, task_id: row.get("task_id"), group, cap_micro: row.get("cap") };
    let limit = role.max_output_tokens as u32;
    let format = request.format.as_ref().map(|f| json!({ "type": "json_schema", "name": f.name, "strict": true, "schema": f.schema }));
    let input = Value::Array(request.input.clone());
    let turn = Turn {
        model: &role.model,
        effort: role.effort.as_deref(),
        instructions: &request.instructions,
        input: &input,
        tools: &request.tools,
        format: format.as_ref(),
        max_output_tokens: request.max_output_tokens.map_or(limit, |n| n.clamp(16, limit)),
    };
    match openai::turn(st.pool(), &st.openai_settings(), row.get("user_id"), &role, grant, &turn, checked.worst_input_tokens).await {
        Ok((reply, micro)) => Ok(Json(json!({
            "output": reply.output,
            "text": reply.text,
            "usage": { "input_tokens": reply.usage.input_tokens, "output_tokens": reply.usage.output_tokens },
            "cost_usd": micro as f64 / 1e6,
        }))),
        // 到上限、没配 Key：没发请求。节点要如实停下告诉用户，不换来源
        Err(openai::CallError::Refused(why)) => Err(failed(StatusCode::CONFLICT, "refused", why)),
        Err(openai::CallError::Failed(failure)) => {
            let kind = match failure.kind {
                FailureKind::Auth => "auth",
                FailureKind::QuotaExhausted => "quota_exhausted",
                FailureKind::RateLimited => "rate_limited",
                FailureKind::Timeout => "timeout",
                FailureKind::Incomplete => "incomplete",
                FailureKind::Network => "network",
                FailureKind::Api => "api",
            };
            Err(failed(StatusCode::BAD_GATEWAY, kind, failure.detail))
        }
        Err(openai::CallError::Db(error)) => Err(database(error)),
    }
}

struct Checked {
    worst_input_tokens: u64,
}

#[derive(Default)]
struct Images {
    count: usize,
    bytes: usize,
}

fn name_ok(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// 内容片段：文字，或内嵌的图片。
fn check_parts(parts: &Value, images: &mut Images) -> Result<(), &'static str> {
    if parts.is_string() {
        return Ok(());
    }
    let parts = parts.as_array().ok_or("内容要是文字或片段数组")?;
    for part in parts {
        match part["type"].as_str() {
            Some("input_text" | "output_text") if part["text"].is_string() => {}
            Some("refusal") => {}
            Some("input_image") => {
                let url = part["image_url"].as_str().ok_or("图片只能内嵌在请求里")?;
                if !["png", "jpeg", "webp", "gif"].iter().any(|t| url.starts_with(&format!("data:image/{t};base64,"))) || part.get("file_id").is_some() {
                    return Err("图片只能内嵌在请求里");
                }
                images.count += 1;
                images.bytes += url.len();
            }
            _ => return Err("不支持这种内容片段"),
        }
    }
    Ok(())
}

fn check(request: &Request) -> Result<Checked, &'static str> {
    if request.instructions.trim().is_empty() || request.instructions.len() > MAX_INSTRUCTIONS {
        return Err("要带指令，且不能太长");
    }
    if request.input.is_empty() || request.input.len() > MAX_ITEMS || request.tools.len() > MAX_TOOLS {
        return Err("对话项或工具数量不对");
    }
    let mut images = Images::default();
    for item in &request.input {
        match item["type"].as_str() {
            None | Some("message") => {
                if !matches!(item["role"].as_str(), Some("user" | "assistant")) {
                    return Err("消息只能来自 user 或 assistant");
                }
                check_parts(&item["content"], &mut images)?;
            }
            Some("function_call") if item["name"].as_str().is_some_and(name_ok) && item["call_id"].is_string() && item["arguments"].is_string() => {}
            Some("function_call_output") if item["call_id"].is_string() => check_parts(&item["output"], &mut images)?,
            Some("reasoning") => {}
            _ => return Err("不支持这种对话项"),
        }
    }
    for tool in &request.tools {
        let object = tool.as_object().ok_or("工具格式不对")?;
        if tool["type"] != "function" || !tool["name"].as_str().is_some_and(name_ok) || !tool["parameters"].is_object() {
            return Err("只能用自定义函数工具");
        }
        if object.keys().any(|k| !matches!(k.as_str(), "type" | "name" | "description" | "parameters" | "strict")) {
            return Err("工具里有不支持的字段");
        }
    }
    if request.format.as_ref().is_some_and(|f| !name_ok(&f.name) || !f.schema.is_object()) {
        return Err("回答结构格式不对");
    }
    if images.count > MAX_IMAGES {
        return Err("一次带的图片太多");
    }
    // 最坏情况：文字部分 token 数不超过字节数，图片按固定值算
    let all = request.instructions.len()
        + request.input.iter().chain(&request.tools).map(|v| v.to_string().len()).sum::<usize>()
        + request.format.as_ref().map_or(0, |f| f.schema.to_string().len());
    Ok(Checked { worst_input_tokens: all.saturating_sub(images.bytes) as u64 + 200 + images.count as u64 * IMAGE_TOKENS })
}
