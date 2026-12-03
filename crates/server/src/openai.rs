//! OpenAI API 的服务端一侧：读本机 Key 文件、按发起人记账、每月上限和群上限（规则 1、2、9）。
//!
//! 每次调用**先预留后结算**：预留在一个带全局锁的事务里做，并发调用不会一起越过上限。
//! 说不清有没有计费的失败按预留数算。任何失败都不重试、不换模型、不换来源。

use std::path::PathBuf;
use std::time::Duration;

use agent::openai_api::{self, Ask, Billing, Failure, OpenAiKey, Reply, Usage};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// 每次调用的整体时限
const TIMEOUT: Duration = Duration::from_secs(300);
/// 记账锁（`pg_advisory_xact_lock` 的键，只在这里用）
const LEDGER_LOCK: i64 = 0x4f50_4149;
const KEY_FILE_ENV: &str = "HAFA_OPENAI_KEY_FILE";

#[derive(Debug, Clone)]
pub struct OpenAiSettings {
    pub base_url: String,
    pub key_file: PathBuf,
}

impl OpenAiSettings {
    pub fn configured() -> Self {
        let key_file = std::env::var_os(KEY_FILE_ENV).map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/hafa/openai.key")
        });
        Self { base_url: openai_api::DEFAULT_BASE_URL.into(), key_file }
    }

    /// 每次调用时现读：填好或换掉 Key 不用重启。错误信息里不带文件内容。
    pub fn load_key(&self) -> Result<OpenAiKey, String> {
        let missing = format!("服务端还没配置 OpenAI Key：请写进 {KEY_FILE_ENV} 指定的文件（默认 ~/.config/hafa/openai.key），权限设为 600");
        let meta = std::fs::metadata(&self.key_file).map_err(|_| missing.clone())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err("OpenAI Key 文件权限太宽（别人可读），请执行 chmod 600 后再用".into());
            }
        }
        let raw = std::fs::read_to_string(&self.key_file).map_err(|_| "OpenAI Key 文件读不出来".to_string())?;
        OpenAiKey::new(&raw).ok_or_else(|| "OpenAI Key 文件是空的，或者内容不是单独一个 Key".to_string())
    }
}

#[derive(Debug, Clone)]
pub struct ServerRole {
    pub id: Uuid,
    pub model: String,
    pub effort: Option<String>,
    pub input_price_micro: i64,
    pub output_price_micro: i64,
    pub max_output_tokens: i32,
}

pub async fn load_role(pool: &PgPool, id: Uuid) -> Result<Option<ServerRole>, sqlx::Error> {
    let row = sqlx::query("select id, model, effort, input_price_micro, output_price_micro, max_output_tokens from server_roles where id = $1 and deleted_at is null")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| ServerRole {
        id: r.get("id"),
        model: r.get("model"),
        effort: r.get("effort"),
        input_price_micro: r.get("input_price_micro"),
        output_price_micro: r.get("output_price_micro"),
        max_output_tokens: r.get("max_output_tokens"),
    }))
}

/// 群的花费上限（百万分之一美元）。
#[derive(Debug, Clone, Copy)]
pub struct GroupCap {
    pub group_id: Uuid,
    pub cap_micro: i64,
}

#[derive(Debug, Clone)]
pub struct Call<'a> {
    /// 发起人：费用记在这个人名下
    pub user_id: Uuid,
    pub role: &'a ServerRole,
    pub group: Option<GroupCap>,
    pub instructions: &'a str,
    pub input: &'a str,
    pub max_output_tokens: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// 没发请求：没 Key、没设上限、到上限
    #[error("{0}")]
    Refused(String),
    #[error("{}", .0.detail)]
    Failed(Failure),
    #[error("记账失败")]
    Db(#[from] sqlx::Error),
}

/// 费用，向上取整。
fn cost(role: &ServerRole, usage: Usage) -> i64 {
    let micro = u128::from(usage.input_tokens) * role.input_price_micro as u128 + u128::from(usage.output_tokens) * role.output_price_micro as u128;
    i64::try_from(micro.div_ceil(1_000_000)).unwrap_or(i64::MAX)
}

fn usd(micro: i64) -> String {
    format!("{:.4} 美元", micro as f64 / 1e6)
}

async fn reserve(pool: &PgPool, call: &Call<'_>) -> Result<Uuid, CallError> {
    // 最坏情况：token 数不会超过字节数（外加接口自己的少量包装），输出按上限算
    let bytes = (call.instructions.len() + call.input.len()) as u64 + 200;
    let reserved = cost(call.role, Usage { input_tokens: bytes, output_tokens: u64::from(call.max_output_tokens) });
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1)").bind(LEDGER_LOCK).execute(&mut *tx).await?;
    let cap: i64 = sqlx::query_scalar("select monthly_cap_micro from openai_settings").fetch_one(&mut *tx).await?;
    if cap == 0 {
        return Err(CallError::Refused("还没设 OpenAI 每月上限，请管理员先设置".into()));
    }
    let month: i64 = sqlx::query_scalar(
        "select coalesce(sum(coalesce(cost_micro, reserved_micro)), 0)::bigint from api_usage
         where created_at >= date_trunc('month', clock_timestamp() at time zone 'utc') at time zone 'utc'",
    )
    .fetch_one(&mut *tx)
    .await?;
    if month.saturating_add(reserved) > cap {
        return Err(CallError::Refused(format!("OpenAI 本月上限 {} 快用完了：已用 {}，这次最多要 {}。已暂停", usd(cap), usd(month), usd(reserved))));
    }
    if let Some(group) = call.group {
        let used: i64 = sqlx::query_scalar("select coalesce(sum(coalesce(cost_micro, reserved_micro)), 0)::bigint from api_usage where group_id = $1")
            .bind(group.group_id)
            .fetch_one(&mut *tx)
            .await?;
        if used.saturating_add(reserved) > group.cap_micro {
            return Err(CallError::Refused(format!("本群 OpenAI 上限 {} 快用完了：已用 {}，这次最多要 {}。已暂停", usd(group.cap_micro), usd(used), usd(reserved))));
        }
    }
    let id: Uuid = sqlx::query_scalar("insert into api_usage (user_id, role_id, group_id, model, reserved_micro) values ($1, $2, $3, $4, $5) returning id")
        .bind(call.user_id)
        .bind(call.role.id)
        .bind(call.group.map(|g| g.group_id))
        .bind(&call.role.model)
        .bind(reserved)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn call(pool: &PgPool, settings: &OpenAiSettings, call: Call<'_>) -> Result<Reply, CallError> {
    let key = settings.load_key().map_err(CallError::Refused)?;
    let usage_id = reserve(pool, &call).await?;
    let ask = Ask {
        model: &call.role.model,
        effort: call.role.effort.as_deref(),
        instructions: call.instructions,
        input: call.input,
        max_output_tokens: call.max_output_tokens,
    };
    let result = openai_api::respond(&settings.base_url, &key, &ask, TIMEOUT).await;
    let (status, spent, usage, error) = match &result {
        Ok(reply) => ("done", Some(cost(call.role, reply.usage)), Some(reply.usage), ""),
        Err(failure) => match failure.billing {
            Billing::None => ("failed", Some(0), None, failure.detail.as_str()),
            Billing::Known(usage) => ("failed", Some(cost(call.role, usage)), Some(usage), failure.detail.as_str()),
            Billing::Unknown => ("unknown", None, None, failure.detail.as_str()),
        },
    };
    sqlx::query("update api_usage set status = $2, cost_micro = $3, input_tokens = $4, output_tokens = $5, error = $6 where id = $1")
        .bind(usage_id)
        .bind(status)
        .bind(spent)
        .bind(usage.map(|u| u.input_tokens as i64))
        .bind(usage.map(|u| u.output_tokens as i64))
        .bind(error)
        .execute(pool)
        .await?;
    result.map_err(CallError::Failed)
}
