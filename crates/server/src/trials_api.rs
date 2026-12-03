//! 录制用例和试跑的接口。
//!
//! 页面：
//! - `GET  /api/projects/{project}/recorded-cases`：列表（带最近一次试跑）
//! - `POST /api/projects/{project}/recorded-cases`：保存（同编号覆盖并升版本），要「我是谁」
//! - `GET  /api/recorded-cases/{id}`：详情和最近 30 次试跑
//! - `POST /api/recorded-cases/{id}/start-state`、`POST /api/recorded-cases/{id}/delete`
//! - `POST /api/recorded-cases/{id}/trials`：在**自己的节点**上排一次试跑（规则 9）
//! - `POST /api/trial-runs/{id}/cancel`：取消排队中的试跑
//! - `GET  /api/projects/{project}/trial-accounts`：选账号用，只给昵称和用户类型，不给账号本身和密码
//!
//! 节点（节点令牌 + 节点密钥）：领取、作废旧的、取一次凭证（no-store）、回报结果。

use axum::Json;
use axum::body::to_bytes;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde::Deserialize;
use uuid::Uuid;

use crate::api::{ApiState, require_browser_user};
use crate::trials::{self, TrialError};

type Failure = (StatusCode, String);

fn fail(status: StatusCode, message: &str) -> Failure {
    (status, message.to_string())
}

fn failure(error: TrialError) -> Failure {
    match error {
        TrialError::Invalid(m) => (StatusCode::UNPROCESSABLE_ENTITY, m),
        TrialError::NotFound(m) => (StatusCode::NOT_FOUND, m.into()),
        TrialError::Conflict(m) => (StatusCode::CONFLICT, m.into()),
        TrialError::Exists(m) => (StatusCode::CONFLICT, m),
        TrialError::NotYours => (StatusCode::FORBIDDEN, error.to_string()),
        TrialError::Db(e) => internal(&e),
    }
}

/// 原始数据库错误只写日志，不返回给调用方。
fn internal(error: &sqlx::Error) -> Failure {
    tracing::error!("录制用例/试跑接口查询失败：{error}");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "查询失败")
}

fn uuid(id: &str, what: &'static str) -> Result<Uuid, Failure> {
    id.parse().map_err(|_| fail(StatusCode::NOT_FOUND, what))
}

async fn require_owner(state: &ApiState, headers: &HeaderMap, node_id: Uuid) -> Result<(), Failure> {
    let user = require_browser_user(state, headers).await?;
    match crate::users::check_node_owner(state.app.pool(), node_id, user).await.map_err(|e| internal(&e))? {
        crate::users::NodeOwner::Owned => Ok(()),
        crate::users::NodeOwner::Missing => Err(fail(StatusCode::NOT_FOUND, "没有这个节点")),
        crate::users::NodeOwner::NotYours => Err(fail(StatusCode::FORBIDDEN, "只能用自己的节点试跑（谁发起谁用自己的手机）")),
    }
}

// ---------------------------------------------------------------- 页面

pub(crate) async fn list(State(state): State<ApiState>, Path(project): Path<String>) -> Result<impl IntoResponse, Failure> {
    let pid = trials::project_id(state.app.pool(), &project).await.map_err(failure)?;
    Ok(Json(trials::list_cases(state.app.pool(), pid).await.map_err(failure)?))
}

pub(crate) async fn save(State(state): State<ApiState>, Path(project): Path<String>, headers: HeaderMap, Json(body): Json<trials::NewCase>) -> Result<impl IntoResponse, Failure> {
    let user = require_browser_user(&state, &headers).await?;
    let pid = trials::project_id(state.app.pool(), &project).await.map_err(failure)?;
    let (id, version) = trials::save_case(state.app.pool(), pid, user, &body).await.map_err(failure)?;
    Ok((StatusCode::OK, Json(serde_json::json!({"id": id, "version": version}))))
}

pub(crate) async fn detail(State(state): State<ApiState>, Path(id): Path<String>) -> Result<impl IntoResponse, Failure> {
    let id = uuid(&id, "没有这个录制用例")?;
    let (case, trials) = trials::case_detail(state.app.pool(), id).await.map_err(failure)?;
    Ok(Json(serde_json::json!({"case": case, "trials": trials})))
}

pub(crate) async fn versions(State(state): State<ApiState>, Path(id): Path<String>) -> Result<impl IntoResponse, Failure> {
    let id = uuid(&id, "没有这个录制用例")?;
    Ok(Json(trials::versions(state.app.pool(), id).await.map_err(failure)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Restore {
    version: i32,
}

pub(crate) async fn restore(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap, Json(body): Json<Restore>) -> Result<impl IntoResponse, Failure> {
    let user = require_browser_user(&state, &headers).await?;
    let id = uuid(&id, "没有这个录制用例")?;
    let version = trials::restore_version(state.app.pool(), id, body.version, user).await.map_err(failure)?;
    Ok(Json(serde_json::json!({"version": version})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartState {
    start_state: String,
}

pub(crate) async fn set_start_state(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap, Json(body): Json<StartState>) -> Result<StatusCode, Failure> {
    require_browser_user(&state, &headers).await?;
    let id = uuid(&id, "没有这个录制用例")?;
    trials::set_start_state(state.app.pool(), id, &body.start_state).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn delete(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap) -> Result<StatusCode, Failure> {
    require_browser_user(&state, &headers).await?;
    let id = uuid(&id, "没有这个录制用例")?;
    trials::delete_case(state.app.pool(), id).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn create_trial(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap, Json(body): Json<trials::NewTrial>) -> Result<impl IntoResponse, Failure> {
    require_owner(&state, &headers, body.node_id).await?;
    let user = require_browser_user(&state, &headers).await?;
    let id = uuid(&id, "没有这个录制用例")?;
    let trial = trials::create_trial(state.app.pool(), id, user, &body).await.map_err(failure)?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": trial}))))
}

pub(crate) async fn cancel_trial(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap) -> Result<StatusCode, Failure> {
    let id = uuid(&id, "没有这个试跑")?;
    let node = trials::trial_node(state.app.pool(), id).await.map_err(|e| internal(&e))?.ok_or_else(|| fail(StatusCode::NOT_FOUND, "没有这个试跑"))?;
    require_owner(&state, &headers, node).await?;
    trials::cancel_trial(state.app.pool(), id).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Serialize, sqlx::FromRow)]
pub(crate) struct AccountChoice {
    id: Uuid,
    nickname: String,
    identities: Vec<String>,
    status: String,
    /// 绑定在某台手机上的账号只能在那台手机上用
    device_serial: Option<String>,
}

/// 选账号用的列表：只给昵称、用户类型、状态，不给账号本身，更不给密码（规则 2）。
pub(crate) async fn accounts(State(state): State<ApiState>, Path(project): Path<String>) -> Result<impl IntoResponse, Failure> {
    let pid = trials::project_id(state.app.pool(), &project).await.map_err(failure)?;
    let rows: Vec<AccountChoice> = sqlx::query_as("select id, nickname, identities, status, device_serial from test_accounts where project_id = $1 and env = $2 order by created_at, id")
        .bind(pid)
        .bind(trials::account_env())
        .fetch_all(state.app.pool())
        .await
        .map_err(|e| internal(&e))?;
    Ok(Json(rows))
}

// ---------------------------------------------------------------- 节点

async fn node_of(state: &ApiState, headers: &HeaderMap) -> Result<Uuid, Failure> {
    crate::node_identity(&state.app, headers).await.map_err(|status| (status, String::new()))
}

/// `PUT /api/node/trial-runs/claim`：节点领一个试跑。有就返回 200 和要跑的脚本、手机；没有返回 204。
pub(crate) async fn claim(State(state): State<ApiState>, headers: HeaderMap) -> Result<axum::response::Response, Failure> {
    let node = node_of(&state, &headers).await?;
    match trials::claim(state.app.pool(), node).await.map_err(|e| internal(&e))? {
        Some(claimed) => Ok(Json(claimed).into_response()),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

/// `PUT /api/node/trial-runs/abandon`：节点进程刚启动：它自己肯定没有在跑试跑，之前领走而没回报的都作废，放回账号和手机。
pub(crate) async fn abandon(State(state): State<ApiState>, headers: HeaderMap) -> Result<StatusCode, Failure> {
    let node = node_of(&state, &headers).await?;
    let mut tx = state.app.pool().begin().await.map_err(|e| internal(&e))?;
    trials::fail_running(&mut tx, Some(node), "节点进程重启，这次试跑的结果没有回报").await.map_err(|e| internal(&e))?;
    tx.commit().await.map_err(|e| internal(&e))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/node/trial-runs/{id}/credentials`：节点取一次试跑账号的明文（只能取一次，不缓存）。
pub(crate) async fn credentials(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap) -> impl IntoResponse {
    let result = async {
        let node = crate::node_identity(&state.app, &headers).await?;
        let id: Uuid = id.parse().map_err(|_| StatusCode::GONE)?;
        use trials::CredentialError as E;
        trials::take_credentials(state.app.pool(), state.app.account_key(), id, node).await.map(Json).map_err(|error| match error {
            E::Forbidden => StatusCode::FORBIDDEN,
            E::Gone => StatusCode::GONE,
            E::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            E::Cipher => {
                tracing::error!("解密试跑账号凭证失败");
                StatusCode::INTERNAL_SERVER_ERROR
            }
            E::Database => {
                tracing::error!("读取试跑账号时数据库操作失败");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        })
    }
    .await;
    ([(header::CACHE_CONTROL, "no-store")], result)
}

/// `PUT /api/node/trial-runs/{id}/result`：节点回报结果。
pub(crate) async fn result(State(state): State<ApiState>, Path(id): Path<String>, request: Request) -> Result<StatusCode, Failure> {
    let node = node_of(&state, request.headers()).await?;
    let id = uuid(&id, "没有这个试跑")?;
    let bytes = to_bytes(request.into_body(), 128 * 1024).await.map_err(|_| fail(StatusCode::PAYLOAD_TOO_LARGE, "请求体太大"))?;
    let body: trials::Finish = serde_json::from_slice(&bytes).map_err(|_| fail(StatusCode::BAD_REQUEST, "请求格式不对"))?;
    trials::finish(state.app.pool(), node, id, &body).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}
