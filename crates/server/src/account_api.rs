//! 账号管理接口（参数配置 → 账号）：看账号、新增账号、改密码、删账号、改用户类型。
//! 规则 2：**密码只写不回显**，密码和密文一律不出现在任何返回值和日志里（列表只说「已配置」）；
//! 用户名按产品要求明文展示。新增、改密码、删除、改身份都只有管理员能做。

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::accounts::{AccountKey, decrypt, encrypt, identity_exists, username_hash};
use crate::api::ApiState;
use crate::configs::require_admin;
use crate::internal;

type ApiError = (StatusCode, String);

#[derive(Serialize)]
pub(crate) struct AccountView {
    id: Uuid,
    project: String,
    /// 用户名明文；服务端没配账号密钥时为 null
    username: Option<String>,
    /// 密码永远不回显，只告诉页面「已配置」
    password_set: bool,
    status: String,
    /// 身份编码，可以有多个（主播兼公会长）；空 = 不区分身份
    identities: Vec<String>,
    /// 用户来源编码（自然用户 / 投流用户，来自参数配置「用户来源」）；null = 没标
    source: Option<String>,
}

pub(crate) async fn api_list_accounts(State(state): State<ApiState>) -> Result<Json<Vec<AccountView>>, ApiError> {
    let rows = sqlx::query(
        "select a.id, p.name as project, a.username_enc, a.status, a.identities, a.source
         from test_accounts a join projects p on p.id = a.project_id
         order by p.name, a.created_at, a.id",
    )
    .fetch_all(state.app.pool())
    .await
    .map_err(|e| internal("查询账号失败", e))?;
    let key = state.app.0.accounts.as_ref().map(|pool| &pool.key);
    Ok(Json(
        rows.iter()
            .map(|r| {
                let id: Uuid = r.get("id");
                let username = key.and_then(|key| decrypt(key, id, &r.get::<Vec<u8>, _>("username_enc")).ok());
                AccountView { id, project: r.get("project"), username, password_set: true, status: r.get("status"), identities: r.get("identities"), source: r.get("source") }
            })
            .collect(),
    ))
}

fn account_key(state: &ApiState) -> Result<&AccountKey, ApiError> {
    state.app.0.accounts.as_ref().map(|pool| &pool.key).ok_or((StatusCode::SERVICE_UNAVAILABLE, "服务端没有配置账号密钥（HAFA_ACCOUNTS_KEY），不能新增或修改账号".to_string()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewAccountInput {
    username: String,
    password: String,
    #[serde(default)]
    identities: Vec<String>,
    source: Option<String>,
    /// 放进哪个项目的账号池；不写用第一个项目（以前的行为）
    #[serde(default)]
    project: Option<String>,
}

/// 新增账号（管理员）：用户名不能重复，已有同名账号直接拒绝（409），不会覆盖原账号的密码和身份。
pub(crate) async fn api_create_account(State(state): State<ApiState>, headers: HeaderMap, body: Result<Json<NewAccountInput>, JsonRejection>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let Json(input) = body.map_err(|_| (StatusCode::BAD_REQUEST, "参数格式无效".to_string()))?;
    let key = account_key(&state)?;
    let (username, password) = (input.username.trim(), input.password.trim());
    if username.is_empty() || password.is_empty() || username.chars().count() > 200 || password.chars().count() > 200 {
        return Err((StatusCode::BAD_REQUEST, "账号和密码都必须填写，各不超过 200 个字符".to_string()));
    }
    let identities = clean_identities(&state, &input.identities).await?;
    let source = clean_source(&state, input.source.as_deref()).await?;
    let project_id: Uuid = sqlx::query_scalar("select id from projects where $1::text is null or name = $1 order by created_at, id limit 1")
        .bind(input.project.as_deref().map(str::trim).filter(|p| !p.is_empty()))
        .fetch_optional(state.app.pool())
        .await
        .map_err(|e| internal("查询项目失败", e))?
        .ok_or((StatusCode::NOT_FOUND, "没有这个项目，不能新增账号".to_string()))?;
    let env = state.app.0.accounts.as_ref().map(|pool| pool.settings.env.clone()).unwrap_or_else(|| "debug".into());
    // 先占位再写：同名并发提交时只有一个能成功，不会互相覆盖
    let id = Uuid::new_v4();
    let cipher = |value: &str| encrypt(key, id, value).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "加密失败".to_string()));
    let inserted = sqlx::query(
        "insert into test_accounts (id, project_id, env, username_hash, username_enc, password_enc, nickname, tags, identities, source)
         values ($1, $2, $3, $4, $5, $6, '', '{}', $7, $8)
         on conflict (project_id, env, username_hash) do nothing",
    )
    .bind(id).bind(project_id).bind(&env).bind(username_hash(username))
    .bind(cipher(username)?).bind(cipher(password)?).bind(&identities).bind(&source)
    .execute(state.app.pool())
    .await
    .map_err(|e| internal("新增账号失败", e))?;
    if inserted.rows_affected() == 0 {
        return Err((StatusCode::CONFLICT, "这个账号已经存在，用户名不能重复；要改密码请在列表里点「修改密码」".to_string()));
    }
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PasswordInput {
    password: String,
}

/// 改密码（管理员）：只写不回显。
pub(crate) async fn api_set_account_password(State(state): State<ApiState>, headers: HeaderMap, Path(id): Path<Uuid>, body: Result<Json<PasswordInput>, JsonRejection>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let Json(input) = body.map_err(|_| (StatusCode::BAD_REQUEST, "参数格式无效".to_string()))?;
    let key = account_key(&state)?;
    let password = input.password.trim();
    if password.is_empty() || password.chars().count() > 200 {
        return Err((StatusCode::BAD_REQUEST, "密码必须填写，不超过 200 个字符".to_string()));
    }
    let enc = encrypt(key, id, password).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "加密失败".to_string()))?;
    let done = sqlx::query("update test_accounts set password_enc = $2 where id = $1")
        .bind(id)
        .bind(enc)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("修改密码失败", e))?;
    if done.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "没有这个账号".to_string()));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 删除账号（管理员）：使用中不能删；有使用记录（租约历史）的也不能删，可以把身份清空不再使用。
pub(crate) async fn api_delete_account(State(state): State<ApiState>, headers: HeaderMap, Path(id): Path<Uuid>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let result = sqlx::query("delete from test_accounts where id = $1 and status <> 'leased'")
        .bind(id)
        .execute(state.app.pool())
        .await;
    match result {
        Ok(done) if done.rows_affected() == 1 => Ok(StatusCode::NO_CONTENT),
        Ok(_) => {
            let exists: bool = sqlx::query_scalar("select exists(select 1 from test_accounts where id = $1)").bind(id).fetch_one(state.app.pool()).await.map_err(|e| internal("删除账号失败", e))?;
            if exists { Err((StatusCode::CONFLICT, "这个账号正在使用中，不能删除".to_string())) } else { Err((StatusCode::NOT_FOUND, "没有这个账号".to_string())) }
        }
        Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation() => Err((StatusCode::CONFLICT, "这个账号有使用记录，不能删除；可以把身份清空，不再使用它".to_string())),
        Err(e) => Err(internal("删除账号失败", e)),
    }
}

/// 去空格、去重，并要求每个身份都是参数配置「用户类型」里启用的配置项。
async fn clean_identities(state: &ApiState, raw: &[String]) -> Result<Vec<String>, ApiError> {
    let mut identities: Vec<String> = raw.iter().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect();
    identities.sort();
    identities.dedup();
    if identities.len() > 20 {
        return Err((StatusCode::BAD_REQUEST, "一个账号最多 20 个用户类型".to_string()));
    }
    let mut conn = state.app.pool().acquire().await.map_err(|e| internal("校验用户类型失败", e))?;
    for identity in &identities {
        if !identity_exists(&mut conn, identity).await.map_err(|e| internal("校验用户类型失败", e))? {
            return Err((StatusCode::BAD_REQUEST, "这个用户类型不在参数配置「用户类型」里，请先在参数配置里添加".to_string()));
        }
    }
    Ok(identities)
}

/// 用户来源：空 = 清除；非空必须是参数配置「用户来源」里启用的配置项。
async fn clean_source(state: &ApiState, raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(code) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let ok: bool = sqlx::query_scalar(
        "select exists(select 1 from config_items i join config_types t on t.id = i.type_id
         where t.code = 'account_source' and i.code = $1 and i.status = 'normal' and t.status = 'normal')",
    )
    .bind(code)
    .fetch_one(state.app.pool())
    .await
    .map_err(|e| internal("校验用户来源失败", e))?;
    if !ok {
        return Err((StatusCode::BAD_REQUEST, "这个用户来源不在参数配置「用户来源」里，请先在参数配置里添加".to_string()));
    }
    Ok(Some(code.to_string()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceInput {
    /// 空或 null = 清除类型
    source: Option<String>,
}

/// 设置用户来源（管理员）：自然用户 / 投流用户。
pub(crate) async fn api_set_account_source(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<SourceInput>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let Json(input) = body.map_err(|_| (StatusCode::BAD_REQUEST, "参数格式无效".to_string()))?;
    let source = clean_source(&state, input.source.as_deref()).await?;
    let done = sqlx::query("update test_accounts set source = $2 where id = $1")
        .bind(id)
        .bind(&source)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("设置用户来源失败", e))?;
    if done.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "没有这个账号".to_string()));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IdentitiesInput {
    /// 空数组 = 清除全部身份
    identities: Vec<String>,
}

/// 设置账号的身份（管理员），整体替换。每个身份都必须是参数配置「用户类型」里启用的配置项。
pub(crate) async fn api_set_account_identities(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<IdentitiesInput>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let Json(input) = body.map_err(|_| (StatusCode::BAD_REQUEST, "参数格式无效".to_string()))?;
    let identities = clean_identities(&state, &input.identities).await?;
    let done = sqlx::query("update test_accounts set identities = $2 where id = $1")
        .bind(id)
        .bind(&identities)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("设置用户类型失败", e))?;
    if done.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "没有这个账号".to_string()));
    }
    Ok(StatusCode::NO_CONTENT)
}
