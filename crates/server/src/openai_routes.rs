//! 页面接口：OpenAI 服务端角色、每月上限、用量。写入只给管理员。**任何接口都不返回 Key**。

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use agent::openai_api::FailureKind;

use crate::api::ApiState;
use crate::configs::{looks_secret, require_admin};
use crate::{internal, openai};

type ApiError = (StatusCode, String);

const CHECK_OUTPUT_TOKENS: u32 = 256;
const MAX_PRICE_USD: f64 = 10_000.0;
const MAX_CAP_USD: f64 = 1_000_000.0;

fn bad(message: impl Into<String>) -> ApiError {
    (StatusCode::BAD_REQUEST, message.into())
}

#[derive(Serialize)]
struct RoleView {
    id: Uuid,
    name: String,
    slot: String,
    model: String,
    effort: Option<String>,
    input_usd_per_m: f64,
    output_usd_per_m: f64,
    max_output_tokens: i32,
    check_status: String,
    check_detail: String,
    checked_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct UserSpend {
    name: String,
    calls: i64,
    usd: f64,
}

#[derive(Serialize)]
struct Overview {
    key_configured: bool,
    /// 没配好时说明原因
    key_problem: Option<String>,
    /// 请求实际发到哪里（用中转时让大家看得到内容发给了谁）；地址文件写错时为空
    endpoint: Option<String>,
    monthly_cap_usd: f64,
    month_spent_usd: f64,
    by_user: Vec<UserSpend>,
    roles: Vec<RoleView>,
    /// 写需求摘要用的角色（没选为空）和每份摘要的上限
    summary_role_id: Option<Uuid>,
    summary_cap_usd: f64,
    /// 当前请求者能不能改（管理员）
    can_write: bool,
}

fn to_usd(micro: i64) -> f64 {
    micro as f64 / 1e6
}

pub(crate) async fn api_overview(State(state): State<ApiState>, headers: HeaderMap) -> Result<impl IntoResponse, ApiError> {
    let can_write = require_admin(&state, &headers).await.is_ok();
    let pool = state.app.pool();
    let db = |e| internal("查询 OpenAI 配置失败", e);
    let (cap, summary_role_id, summary_cap): (i64, Option<Uuid>, i64) = sqlx::query_as("select monthly_cap_micro, summary_role_id, summary_cap_micro from openai_settings").fetch_one(pool).await.map_err(db)?;
    let users = sqlx::query(
        "select u.name, count(*) as calls, coalesce(sum(coalesce(a.cost_micro, a.reserved_micro)), 0)::bigint as micro
         from api_usage a join users u on u.id = a.user_id
         where a.created_at >= date_trunc('month', clock_timestamp() at time zone 'utc') at time zone 'utc'
         group by u.name order by micro desc, u.name",
    )
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let by_user: Vec<UserSpend> = users.iter().map(|r| UserSpend { name: r.get("name"), calls: r.get("calls"), usd: to_usd(r.get("micro")) }).collect();
    let spent: i64 = users.iter().map(|r| r.get::<i64, _>("micro")).sum();
    let roles = sqlx::query("select * from server_roles where deleted_at is null order by created_at, id")
        .fetch_all(pool)
        .await
        .map_err(db)?
        .iter()
        .map(|r| RoleView {
            id: r.get("id"),
            name: r.get("name"),
            slot: r.get("slot"),
            model: r.get("model"),
            effort: r.get("effort"),
            input_usd_per_m: to_usd(r.get("input_price_micro")),
            output_usd_per_m: to_usd(r.get("output_price_micro")),
            max_output_tokens: r.get("max_output_tokens"),
            check_status: r.get("check_status"),
            check_detail: r.get("check_detail"),
            checked_at: r.get("checked_at"),
        })
        .collect();
    let settings = state.app.openai_settings();
    let (key, endpoint) = (settings.load_key(), settings.endpoint());
    let body = Overview {
        key_configured: key.is_ok(),
        key_problem: key.err().or_else(|| endpoint.as_ref().err().cloned()),
        endpoint: endpoint.ok(),
        monthly_cap_usd: to_usd(cap),
        month_spent_usd: to_usd(spent),
        by_user,
        roles,
        summary_role_id,
        summary_cap_usd: to_usd(summary_cap),
        can_write,
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

#[derive(Deserialize)]
pub(crate) struct CapBody {
    monthly_cap_usd: f64,
}

pub(crate) async fn api_set_cap(State(state): State<ApiState>, headers: HeaderMap, Json(body): Json<CapBody>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    if !(0.0..=MAX_CAP_USD).contains(&body.monthly_cap_usd) {
        return Err(bad("每月上限要在 0 到 1000000 美元之间（0 = 停用）"));
    }
    sqlx::query("update openai_settings set monthly_cap_micro = $1")
        .bind((body.monthly_cap_usd * 1e6).round() as i64)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("保存上限失败", e))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(crate) struct SummaryBody {
    role_id: Option<Uuid>,
    cap_usd: f64,
}

/// 写需求摘要用哪个角色、每份最多花多少（只给管理员）。
pub(crate) async fn api_set_summary(State(state): State<ApiState>, headers: HeaderMap, Json(body): Json<SummaryBody>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    if !(body.cap_usd > 0.0 && body.cap_usd <= 100.0) {
        return Err(bad("每份摘要上限要大于 0、不超过 100 美元"));
    }
    if let Some(id) = body.role_id {
        let exists: bool = sqlx::query_scalar("select exists(select 1 from server_roles where id = $1 and deleted_at is null)").bind(id).fetch_one(state.app.pool()).await.map_err(|e| internal("查询角色失败", e))?;
        if !exists {
            return Err((StatusCode::NOT_FOUND, "没有这个角色".into()));
        }
    }
    sqlx::query("update openai_settings set summary_role_id = $1, summary_cap_micro = $2")
        .bind(body.role_id)
        .bind((body.cap_usd * 1e6).round() as i64)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("保存摘要设置失败", e))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(crate) struct RoleBody {
    name: String,
    slot: String,
    model: String,
    #[serde(default)]
    effort: Option<String>,
    input_usd_per_m: f64,
    output_usd_per_m: f64,
    max_output_tokens: i32,
}

struct CleanRole {
    name: String,
    slot: String,
    model: String,
    effort: Option<String>,
    input: i64,
    output: i64,
    max_output_tokens: i32,
}

fn clean(body: RoleBody) -> Result<CleanRole, ApiError> {
    let name = body.name.trim().to_string();
    let model = body.model.trim().to_string();
    let effort = body.effort.map(|e| e.trim().to_string()).filter(|e| !e.is_empty());
    if name.is_empty() || name.chars().count() > 60 {
        return Err(bad("角色名称要 1 到 60 个字"));
    }
    if model.is_empty() || model.len() > 100 || !model.chars().all(|c| c.is_ascii_graphic()) {
        return Err(bad("模型名不能为空，不能带空格和中文"));
    }
    if effort.as_ref().is_some_and(|e| e.len() > 20 || !e.chars().all(|c| c.is_ascii_alphanumeric())) {
        return Err(bad("推理强度只能是英文单词"));
    }
    // 防止有人把 Key 贴进这些会展示出来的字段
    if [Some(&name), Some(&model), effort.as_ref()].into_iter().flatten().any(|v| looks_secret(v)) {
        return Err(bad("这里不能填密码或 API Key；Key 只写在服务端本机文件里"));
    }
    if !["planner", "case_writer", "judge"].contains(&body.slot.as_str()) {
        return Err(bad("服务端角色只支持管理员、测试用例、判定员岗位"));
    }
    let price = |usd: f64| (usd > 0.0 && usd <= MAX_PRICE_USD).then(|| (usd * 1e6).round() as i64).filter(|m| *m > 0);
    let (Some(input), Some(output)) = (price(body.input_usd_per_m), price(body.output_usd_per_m)) else {
        return Err(bad("请按官网填每百万 token 的价格（美元，要大于 0），上限靠它来算"));
    };
    if !(256..=32_000).contains(&body.max_output_tokens) {
        return Err(bad("单次输出上限要在 256 到 32000 之间"));
    }
    Ok(CleanRole { name, slot: body.slot, model, effort, input, output, max_output_tokens: body.max_output_tokens })
}

fn save_error(e: sqlx::Error) -> ApiError {
    if e.as_database_error().is_some_and(|d| d.is_unique_violation()) {
        (StatusCode::CONFLICT, "已经有同名的服务端角色".into())
    } else {
        internal("保存服务端角色失败", e)
    }
}

pub(crate) async fn api_create_role(State(state): State<ApiState>, headers: HeaderMap, Json(body): Json<RoleBody>) -> Result<impl IntoResponse, ApiError> {
    require_admin(&state, &headers).await?;
    let r = clean(body)?;
    let id: Uuid = sqlx::query_scalar(
        "insert into server_roles (name, slot, model, effort, input_price_micro, output_price_micro, max_output_tokens)
         values ($1, $2, $3, $4, $5, $6, $7) returning id",
    )
    .bind(r.name)
    .bind(r.slot)
    .bind(r.model)
    .bind(r.effort)
    .bind(r.input)
    .bind(r.output)
    .bind(r.max_output_tokens)
    .fetch_one(state.app.pool())
    .await
    .map_err(save_error)?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))))
}

fn not_found() -> ApiError {
    (StatusCode::NOT_FOUND, "没有这个服务端角色".into())
}

pub(crate) async fn api_update_role(State(state): State<ApiState>, Path(id): Path<Uuid>, headers: HeaderMap, Json(body): Json<RoleBody>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let r = clean(body)?;
    // 改过之后旧的检测结果不再可信
    let done = sqlx::query(
        "update server_roles set name = $2, slot = $3, model = $4, effort = $5, input_price_micro = $6, output_price_micro = $7,
         max_output_tokens = $8, check_status = 'unchecked', check_detail = '', checked_at = null where id = $1 and deleted_at is null",
    )
    .bind(id)
    .bind(r.name)
    .bind(r.slot)
    .bind(r.model)
    .bind(r.effort)
    .bind(r.input)
    .bind(r.output)
    .bind(r.max_output_tokens)
    .execute(state.app.pool())
    .await
    .map_err(save_error)?;
    if done.rows_affected() == 0 { Err(not_found()) } else { Ok(StatusCode::NO_CONTENT) }
}

pub(crate) async fn api_delete_role(State(state): State<ApiState>, Path(id): Path<Uuid>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    // 只打删除标记：账本还要指着它
    let done = sqlx::query("update server_roles set deleted_at = clock_timestamp() where id = $1 and deleted_at is null")
        .bind(id)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("删除服务端角色失败", e))?;
    if done.rows_affected() == 0 { Err(not_found()) } else { Ok(StatusCode::NO_CONTENT) }
}

#[derive(Serialize)]
struct CheckResult {
    status: &'static str,
    detail: String,
}

/// 用一次很小的真实调用检测（会花极少额度，记在发起检测的管理员名下）。
pub(crate) async fn api_check_role(State(state): State<ApiState>, Path(id): Path<Uuid>, headers: HeaderMap) -> Result<impl IntoResponse, ApiError> {
    let admin = require_admin(&state, &headers).await?;
    let pool = state.app.pool();
    let user_id = crate::users::user_by_name(pool, &admin)
        .await
        .map_err(|e| internal("查询用户失败", e))?
        .ok_or((StatusCode::FORBIDDEN, "找不到这个管理员".to_string()))?;
    let role = openai::load_role(pool, id).await.map_err(|e| internal("查询服务端角色失败", e))?.ok_or_else(not_found)?;
    let call = openai::Call { user_id, role: &role, group: None, instructions: "这是连通性检测。", input: "只回复两个字母：OK", max_output_tokens: CHECK_OUTPUT_TOKENS };
    let (status, detail) = match openai::call(pool, &state.app.openai_settings(), call).await {
        Ok(_) => ("ok", "调用成功".to_string()),
        // 没发出请求（没 Key、到上限）：不是这个角色的问题，不改检测结果
        Err(openai::CallError::Refused(reason)) => return Err((StatusCode::CONFLICT, reason)),
        Err(openai::CallError::Db(e)) => return Err(internal("记账失败", e)),
        Err(openai::CallError::Failed(f)) => match f.kind {
            // 到了检测用的很小的输出上限：Key 和模型都是通的
            FailureKind::Incomplete if f.detail.contains("max_output_tokens") => ("ok", "调用成功（回答到了检测用的输出上限）".to_string()),
            FailureKind::Auth => ("auth_failed", f.detail),
            FailureKind::QuotaExhausted => ("quota_exhausted", f.detail),
            _ => ("failed", f.detail),
        },
    };
    sqlx::query("update server_roles set check_status = $2, check_detail = $3, checked_at = clock_timestamp() where id = $1")
        .bind(id)
        .bind(status)
        .bind(&detail)
        .execute(pool)
        .await
        .map_err(|e| internal("保存检测结果失败", e))?;
    Ok(Json(CheckResult { status, detail }))
}
