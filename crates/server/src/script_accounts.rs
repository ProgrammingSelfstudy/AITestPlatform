//! 脚本自检、回归、自愈重跑时领账号。
//!
//! - 按用例要求的用户类型（`test_cases.account_identity`）从账号池里挑，和 AI 执行、试跑同一个池、同样的条件
//!   （同项目、同环境、空闲、冷却完、绑定的手机对得上、没被租约占着）；用例不要求账号就不领。
//! - 挑中就把账号标成 leased，别的执行和试跑不会再挑到它；用完由节点放回，节点不回报的按时限自动放回。
//! - 账号明文只给一次，只给领走它的节点，不落库、不进日志。
//!
//! 节点接口：
//! - `PUT  /api/node/scripts/{id}/account-hold`：`{serial, purpose}` → 201 `{hold_id, account_id}`；用例不要求账号 204；借不到 409
//! - `GET  /api/node/account-holds/{id}/credentials`：取一次明文
//! - `PUT  /api/node/account-holds/{id}/release`：放回

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde::Deserialize;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::accounts::{self, AccountKey};
use crate::api::ApiState;
use crate::trials;

/// 节点领走账号后超过这么久没放回，自动放回（自检、回归最长 15 分钟，留出余量）。
pub const HOLD_TIMEOUT_MINUTES: i32 = 30;

#[derive(Debug, PartialEq, Eq)]
pub enum HoldOutcome {
    /// 用例不要求账号
    NotNeeded,
    /// `start_state`：脚本从什么状态开始。`logged_in` 由前置准备用这个账号登录好；`logged_out` 是登录类用例，账号交给脚本自己输入
    Held { hold_id: Uuid, account_id: Uuid, start_state: String },
    /// 借不到，原因给人看
    Unavailable(String),
}

#[derive(Debug, thiserror::Error)]
pub enum HoldError {
    #[error("没有这个脚本")]
    ScriptNotFound,
    #[error("用途只能是 self_check / regression / heal")]
    BadPurpose,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// 为 `script_id` 在 `serial` 这台设备上领一个账号。
pub async fn hold(pool: &PgPool, node: Uuid, script_id: Uuid, serial: &str, purpose: &str) -> Result<HoldOutcome, HoldError> {
    if !matches!(purpose, "self_check" | "regression" | "heal") {
        return Err(HoldError::BadPurpose);
    }
    let mut tx = pool.begin().await?;
    let row = sqlx::query("select c.account_identity, c.project_id, coalesce(c.start_state, 'logged_in') as start_state from scripts s join test_cases c on c.id = s.case_id where s.id = $1")
        .bind(script_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(HoldError::ScriptNotFound)?;
    let identity: Option<String> = row.get("account_identity");
    let Some(identity) = identity.filter(|i| !i.trim().is_empty()) else { return Ok(HoldOutcome::NotNeeded) };
    if trials::account_env().is_none() {
        return Ok(HoldOutcome::Unavailable("账号池环境配置无效（HAFA_ACCOUNTS_ENV），没法领账号".into()));
    }
    let Some(account_id) = trials::pick_account(&mut tx, row.get("project_id"), serial, Some(&identity), None).await? else {
        return Ok(HoldOutcome::Unavailable(format!("账号池里暂时没有空闲的「{identity}」账号（可能都被执行或试跑占着，或者在冷却），稍后再试")));
    };
    sqlx::query("update test_accounts set status = 'leased', cooldown_until = null where id = $1").bind(account_id).execute(&mut *tx).await?;
    let hold_id: Uuid = sqlx::query_scalar("insert into script_account_holds (script_id, node_id, serial, account_id, purpose) values ($1, $2, $3, $4, $5) returning id")
        .bind(script_id)
        .bind(node)
        .bind(serial)
        .bind(account_id)
        .bind(purpose)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(HoldOutcome::Held { hold_id, account_id, start_state: row.get("start_state") })
}

/// 节点取一次明文：只能是领走它的节点、还没放回、之前没取过。
pub async fn take_credentials(pool: &PgPool, key: Option<&AccountKey>, hold: Uuid, node: Uuid) -> Result<protocol::LeaseCredentials, trials::CredentialError> {
    use trials::CredentialError as E;
    let db = |_| E::Database;
    let mut tx = pool.begin().await.map_err(db)?;
    let owner: Uuid = sqlx::query_scalar("select node_id from script_account_holds where id = $1 for update").bind(hold).fetch_optional(&mut *tx).await.map_err(db)?.ok_or(E::Gone)?;
    if owner != node {
        return Err(E::Forbidden);
    }
    let (account_id, username_enc, password_enc): (Uuid, Vec<u8>, Vec<u8>) = sqlx::query_as(
        "update script_account_holds h set credentials_fetched_at = clock_timestamp() from test_accounts a
         where h.id = $1 and h.released_at is null and h.credentials_fetched_at is null and a.id = h.account_id and a.status = 'leased'
         returning a.id, a.username_enc, a.password_enc",
    )
    .bind(hold)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or(E::Gone)?;
    let key = key.ok_or(E::Unavailable)?;
    let username = accounts::decrypt(key, account_id, &username_enc).map_err(|_| E::Cipher)?;
    let password = accounts::decrypt(key, account_id, &password_enc).map_err(|_| E::Cipher)?;
    tx.commit().await.map_err(db)?;
    Ok(protocol::LeaseCredentials { account_id, username, password })
}

/// 放回符合条件的占用：账号回到 idle（被隔离的保持隔离）。返回放回了几个。
async fn release_where(conn: &mut PgConnection, hold: Option<Uuid>, node: Option<Uuid>, older_than_minutes: Option<i32>) -> Result<u64, sqlx::Error> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "update script_account_holds set released_at = clock_timestamp()
         where released_at is null and ($1::uuid is null or id = $1) and ($2::uuid is null or node_id = $2)
           and ($3::int is null or created_at < clock_timestamp() - make_interval(mins => $3))
         returning account_id",
    )
    .bind(hold)
    .bind(node)
    .bind(older_than_minutes)
    .fetch_all(&mut *conn)
    .await?;
    if !ids.is_empty() {
        sqlx::query("update test_accounts set status = case when status = 'quarantined' then 'quarantined' else 'idle' end where id = any($1) and status in ('leased', 'quarantined')")
            .bind(&ids)
            .execute(&mut *conn)
            .await?;
    }
    Ok(ids.len() as u64)
}

/// 节点用完放回。只能放回自己领的；已经放回过的不算错。
pub async fn release(pool: &PgPool, node: Uuid, hold: Uuid) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let owner: Option<Uuid> = sqlx::query_scalar("select node_id from script_account_holds where id = $1").bind(hold).fetch_optional(&mut *tx).await?;
    if owner != Some(node) {
        return Ok(false);
    }
    release_where(&mut tx, Some(hold), Some(node), None).await?;
    tx.commit().await?;
    Ok(true)
}

/// 超过时限没放回的自动放回（节点崩溃、断网）。
pub async fn expire_stale(pool: &PgPool) -> Result<u64, sqlx::Error> {
    // 放回占用和把账号改回空闲要一起成功：中间断开的话，占用已标记放回而账号还是 leased，以后再也扫不到
    let mut tx = pool.begin().await?;
    let released = release_where(&mut tx, None, None, Some(HOLD_TIMEOUT_MINUTES)).await?;
    tx.commit().await?;
    Ok(released)
}

/// 服务重启时全部放回：节点之后取凭证、放回都会被拒，不能让账号一直占着。
pub async fn release_all(conn: &mut PgConnection) -> Result<u64, sqlx::Error> {
    release_where(conn, None, None, None).await
}

// ---------------------------------------------------------------- 接口

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HoldBody {
    serial: String,
    purpose: String,
}

pub(crate) async fn hold_api(State(state): State<ApiState>, Path(id): Path<String>, request: axum::extract::Request) -> axum::response::Response {
    let node = match crate::node_identity(&state.app, request.headers()).await {
        Ok(node) => node,
        Err(status) => return status.into_response(),
    };
    let Ok(bytes) = axum::body::to_bytes(request.into_body(), 4096).await else { return StatusCode::PAYLOAD_TOO_LARGE.into_response() };
    let Ok(body) = serde_json::from_slice::<HoldBody>(&bytes) else { return (StatusCode::BAD_REQUEST, "请求格式不对").into_response() };
    let Ok(script_id) = id.parse::<Uuid>() else { return (StatusCode::NOT_FOUND, "没有这个脚本").into_response() };
    if body.serial.trim().is_empty() || body.serial.chars().count() > 128 {
        return (StatusCode::UNPROCESSABLE_ENTITY, "设备序列号为空或太长").into_response();
    }
    match hold(state.app.pool(), node, script_id, &body.serial, &body.purpose).await {
        Ok(HoldOutcome::NotNeeded) => StatusCode::NO_CONTENT.into_response(),
        Ok(HoldOutcome::Held { hold_id, account_id, start_state }) => (StatusCode::CREATED, Json(serde_json::json!({"hold_id": hold_id, "account_id": account_id, "start_state": start_state}))).into_response(),
        Ok(HoldOutcome::Unavailable(why)) => (StatusCode::CONFLICT, why).into_response(),
        Err(HoldError::ScriptNotFound) => (StatusCode::NOT_FOUND, "没有这个脚本").into_response(),
        Err(e @ HoldError::BadPurpose) => (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()).into_response(),
        Err(HoldError::Db(_)) => {
            tracing::error!("给脚本领账号时数据库操作失败");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub(crate) async fn credentials_api(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap) -> axum::response::Response {
    let node = match crate::node_identity(&state.app, &headers).await {
        Ok(node) => node,
        Err(status) => return status.into_response(),
    };
    let Ok(hold) = id.parse::<Uuid>() else { return StatusCode::GONE.into_response() };
    use trials::CredentialError as E;
    match take_credentials(state.app.pool(), state.app.account_key(), hold, node).await {
        Ok(credentials) => Json(credentials).into_response(),
        Err(E::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(E::Gone) => StatusCode::GONE.into_response(),
        Err(E::Unavailable) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Err(E::Cipher) => {
            tracing::error!("解密脚本账号凭证失败");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(E::Database) => {
            tracing::error!("读取脚本账号时数据库操作失败");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub(crate) async fn release_api(State(state): State<ApiState>, Path(id): Path<String>, headers: HeaderMap) -> axum::response::Response {
    let node = match crate::node_identity(&state.app, &headers).await {
        Ok(node) => node,
        Err(status) => return status.into_response(),
    };
    let Ok(hold) = id.parse::<Uuid>() else { return StatusCode::NOT_FOUND.into_response() };
    match release(state.app.pool(), node, hold).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => {
            tracing::error!("放回脚本账号时数据库操作失败");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
