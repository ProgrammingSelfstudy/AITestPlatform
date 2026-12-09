//! OpenAI API 的服务端一侧：读本机 Key 文件、按发起人记账、每月上限和群上限（规则 1、2、9）。
//!
//! 每次调用**先预留后结算**：预留在一个带全局锁的事务里做，并发调用不会一起越过上限。
//! 说不清有没有计费的失败按预留数算。任何失败都不重试、不换模型、不换来源。

use std::path::PathBuf;
use std::time::Duration;

use agent::openai_api::{self, Ask, Billing, Failure, OpenAiKey, Reply, Turn, TurnReply, Usage};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// 每次调用的整体时限
const TIMEOUT: Duration = Duration::from_secs(300);
/// 记账锁（`pg_advisory_xact_lock` 的键，只在这里用）
const LEDGER_LOCK: i64 = 0x4f50_4149;
const KEY_FILE_ENV: &str = "HAFA_OPENAI_KEY_FILE";
/// 接口地址文件和 Key 文件放在同一个目录
const BASE_URL_FILE: &str = "openai.base_url";

#[derive(Debug, Clone)]
pub struct OpenAiSettings {
    /// 没有地址文件时用的接口地址
    pub base_url: String,
    pub key_file: PathBuf,
    /// 本机的接口地址文件（用中转服务时写在这里）。只能在服务器本机改，页面改不了，免得 Key 被引到别处
    pub base_url_file: Option<PathBuf>,
}

impl OpenAiSettings {
    pub fn configured() -> Self {
        let key_file = std::env::var_os(KEY_FILE_ENV).map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/hafa/openai.key")
        });
        let base_url_file = Some(key_file.with_file_name(BASE_URL_FILE));
        Self { base_url: openai_api::DEFAULT_BASE_URL.into(), key_file, base_url_file }
    }

    /// 实际使用的接口地址。地址文件存在但写错时直接报错，**不退回官方地址**（会把 Key 发到别处）。
    pub fn endpoint(&self) -> Result<String, String> {
        let Some(file) = &self.base_url_file else { return Ok(self.base_url.clone()) };
        let raw = match std::fs::read_to_string(file) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(self.base_url.clone()),
            Err(_) => return Err("OpenAI 接口地址文件读不出来".into()),
        };
        check_base_url(raw.trim())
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

/// 地址必须是 https（本机调试允许 http://127.0.0.1 和 localhost），不能带用户名、参数。
fn check_base_url(url: &str) -> Result<String, String> {
    let wrong = || "OpenAI 接口地址不对：要写成 https://域名/v1 这样的单独一行".to_string();
    let (secure, rest) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (_, Some(rest)) => (false, rest),
        _ => return Err(wrong()),
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || url.chars().any(|c| c.is_whitespace() || matches!(c, '@' | '?' | '#' | '\\')) {
        return Err(wrong());
    }
    let name = host.split(':').next().unwrap_or_default();
    if !secure && name != "127.0.0.1" && name != "localhost" {
        return Err("OpenAI 接口地址必须用 https，否则 Key 和内容是明文传输".into());
    }
    Ok(url.trim_end_matches('/').to_string())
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

/// 一次 `call` 最坏情况下的费用（和 `call` 预留额度的算法一样）。调用方据此检查自己的上限。
pub fn worst_micro(role: &ServerRole, instructions: &str, input: &str, max_output_tokens: u32) -> i64 {
    let bytes = (instructions.len() + input.len()) as u64 + 200;
    cost(role, Usage { input_tokens: bytes, output_tokens: u64::from(max_output_tokens) })
}

/// 一次调用按实际用量的费用。
pub fn spent_micro(role: &ServerRole, usage: Usage) -> i64 {
    cost(role, usage)
}

pub fn usd(micro: i64) -> String {
    format!("{:.4} 美元", micro as f64 / 1e6)
}

/// 节点经授权发起的调用，另受这项工作的上限约束。
#[derive(Debug, Clone, Copy)]
pub struct GrantCap {
    pub grant_id: Uuid,
    /// 测试任务：同一任务的多个授权合起来算
    pub task_id: Option<Uuid>,
    pub group: Option<GroupCap>,
    pub cap_micro: i64,
}

/// 记账要用的信息。
struct Charge<'a> {
    user_id: Uuid,
    role: &'a ServerRole,
    group: Option<GroupCap>,
    grant: Option<GrantCap>,
    /// 最坏情况下的用量
    worst: Usage,
}

async fn used(tx: &mut sqlx::PgConnection, column: &'static str, id: Uuid) -> Result<i64, sqlx::Error> {
    let sql = format!("select coalesce(sum(coalesce(cost_micro, reserved_micro)), 0)::bigint from api_usage where {column} = $1");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(id).fetch_one(tx).await
}

async fn reserve(pool: &PgPool, charge: &Charge<'_>) -> Result<Uuid, CallError> {
    let reserved = cost(charge.role, charge.worst);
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
    if let Some(group) = charge.group {
        let spent = used(&mut tx, "group_id", group.group_id).await?;
        if spent.saturating_add(reserved) > group.cap_micro {
            return Err(CallError::Refused(format!("本群 OpenAI 上限 {} 快用完了：已用 {}，这次最多要 {}。已暂停", usd(group.cap_micro), usd(spent), usd(reserved))));
        }
    }
    if let Some(grant) = charge.grant {
        let (what, spent) = match grant.task_id {
            Some(task) => ("本任务", used(&mut tx, "task_id", task).await?),
            None => ("本次工作", used(&mut tx, "grant_id", grant.grant_id).await?),
        };
        if spent.saturating_add(reserved) > grant.cap_micro {
            return Err(CallError::Refused(format!("{what} OpenAI 上限 {} 快用完了：已用 {}，这次最多要 {}。已暂停", usd(grant.cap_micro), usd(spent), usd(reserved))));
        }
    }
    let id: Uuid = sqlx::query_scalar("insert into api_usage (user_id, role_id, group_id, grant_id, task_id, model, reserved_micro) values ($1, $2, $3, $4, $5, $6, $7) returning id")
        .bind(charge.user_id)
        .bind(charge.role.id)
        .bind(charge.group.map(|g| g.group_id))
        .bind(charge.grant.map(|g| g.grant_id))
        .bind(charge.grant.and_then(|g| g.task_id))
        .bind(&charge.role.model)
        .bind(reserved)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

/// 按这次实际有没有花钱结账。
async fn settle(pool: &PgPool, usage_id: Uuid, role: &ServerRole, outcome: Result<Usage, &Failure>) -> Result<(), sqlx::Error> {
    let (status, spent, usage, error) = match outcome {
        Ok(usage) => ("done", Some(cost(role, usage)), Some(usage), ""),
        Err(failure) => match failure.billing {
            Billing::None => ("failed", Some(0), None, failure.detail.as_str()),
            Billing::Known(usage) => ("failed", Some(cost(role, usage)), Some(usage), failure.detail.as_str()),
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
    Ok(())
}

pub async fn call(pool: &PgPool, settings: &OpenAiSettings, call: Call<'_>) -> Result<Reply, CallError> {
    let key = settings.load_key().map_err(CallError::Refused)?;
    let endpoint = settings.endpoint().map_err(CallError::Refused)?;
    // 最坏情况：token 数不会超过字节数（外加接口自己的少量包装），输出按上限算
    let bytes = (call.instructions.len() + call.input.len()) as u64 + 200;
    let worst = Usage { input_tokens: bytes, output_tokens: u64::from(call.max_output_tokens) };
    let usage_id = reserve(pool, &Charge { user_id: call.user_id, role: call.role, group: call.group, grant: None, worst }).await?;
    let ask = Ask {
        model: &call.role.model,
        effort: call.role.effort.as_deref(),
        instructions: call.instructions,
        input: call.input,
        max_output_tokens: call.max_output_tokens,
    };
    let result = openai_api::respond(&endpoint, &key, &ask, TIMEOUT).await;
    settle(pool, usage_id, call.role, result.as_ref().map(|r| r.usage)).await?;
    result.map_err(CallError::Failed)
}

/// 节点经授权发起的一轮（带历史和工具）。`worst_input_tokens` 是调用方对输入量的保守估计。
pub async fn turn(pool: &PgPool, settings: &OpenAiSettings, user_id: Uuid, role: &ServerRole, grant: GrantCap, turn: &Turn<'_>, worst_input_tokens: u64) -> Result<(TurnReply, i64), CallError> {
    let key = settings.load_key().map_err(CallError::Refused)?;
    let endpoint = settings.endpoint().map_err(CallError::Refused)?;
    let worst = Usage { input_tokens: worst_input_tokens, output_tokens: u64::from(turn.max_output_tokens) };
    let usage_id = reserve(pool, &Charge { user_id, role, group: grant.group, grant: Some(grant), worst }).await?;
    let result = openai_api::turn(&endpoint, &key, turn, TIMEOUT).await;
    settle(pool, usage_id, role, result.as_ref().map(|r| r.usage)).await?;
    result.map(|r| {
        let spent = cost(role, r.usage);
        (r, spent)
    })
    .map_err(CallError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 接口地址只收_https_和本机_http_写错不退回官方地址() {
        assert_eq!(check_base_url("https://relay.example/v1/").unwrap(), "https://relay.example/v1");
        assert!(check_base_url("http://127.0.0.1:9000/v1").is_ok());
        for bad in ["http://relay.example/v1", "http://127.0.0.1.evil.example/v1", "relay.example", "https://", "https://u:p@relay.example/v1", "https://relay.example/v1?k=1", "https://a.example/v1\nhttps://b.example"] {
            assert!(check_base_url(bad).is_err(), "{bad}");
        }
        let dir = std::env::temp_dir().join(format!("openai-url-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join(BASE_URL_FILE);
        let settings = OpenAiSettings { base_url: openai_api::DEFAULT_BASE_URL.into(), key_file: dir.join("k"), base_url_file: Some(file.clone()) };
        assert_eq!(settings.endpoint().unwrap(), openai_api::DEFAULT_BASE_URL);
        std::fs::write(&file, "写错了\n").unwrap();
        assert!(settings.endpoint().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
