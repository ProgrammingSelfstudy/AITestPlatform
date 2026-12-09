//! 有密码的名字使用浏览器会话。没有密码的名字只能查看和做不花额度、不占手机的记录。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::{
    Argon2, PasswordHash,
    password_hash::{PasswordHasher, PasswordVerifier},
};
use axum::http::HeaderMap;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{new_node_secret, secret_hash};

/// 创建用户，返回明文个人令牌（只此一次，库里没有明文）。
pub async fn create_user(pool: &PgPool, name: &str) -> Result<String, sqlx::Error> {
    let token = format!("u_{}", new_node_secret());
    sqlx::query("insert into users (name, token_hash) values ($1, $2)")
        .bind(name)
        .bind(secret_hash(&token))
        .execute(pool)
        .await?;
    Ok(token)
}

/// 按用户名找用户（本机管理命令用）。
pub async fn user_by_name(pool: &PgPool, name: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("select id from users where name = $1").bind(name).fetch_optional(pool).await
}

// ---------------------------------------------------------------- 浏览器身份

/// 名字：去首尾空白，1 到 40 个字，不能有控制字符。名字不是机密，只用来标明「谁在跑」和「这是谁的节点」。
pub fn clean_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    let count = name.chars().count();
    (count >= 1 && count <= 40 && !name.chars().any(char::is_control)).then(|| name.to_string())
}

/// 把 `%E5%B0%8F%E6%98%8E` 这样的百分号编码还原成文字。HTTP 头里不能直接放中文，前端用 encodeURIComponent 编码。
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// 浏览器请求里的「我是谁」：来自 `x-user-name`（百分号编码）。没带或格式不对返回 `None`。
pub fn name_from_headers(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-user-name")?.to_str().ok()?;
    clean_name(&percent_decode(raw)?)
}

pub enum BrowserUser {
    Unspecified,
    Unregistered(String),
    LoginRequired,
    Identified(Uuid),
}

impl BrowserUser {
    pub(crate) fn require(self) -> Result<Uuid, &'static str> {
        match self {
            Self::Identified(user) => Ok(user),
            Self::LoginRequired => Err(NEED_LOGIN_MESSAGE),
            Self::Unspecified | Self::Unregistered(_) => Err(NEED_NAME_MESSAGE),
        }
    }
}

fn token_hash_from_headers(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all("x-user-token").iter();
    let token = values.next()?.to_str().ok()?;
    (!token.is_empty() && values.next().is_none()).then(|| secret_hash(token))
}

/// 解析浏览器请求的发起人。有密码的名字需要属于这个用户的有效会话，无密码的名字按登记记录识别。
pub async fn browser_user(pool: &PgPool, headers: &HeaderMap) -> Result<BrowserUser, sqlx::Error> {
    let Some(name) = name_from_headers(headers) else { return Ok(BrowserUser::Unspecified) };
    let row: Option<(Uuid, bool)> = sqlx::query_as(
        "select id, password_hash is null or exists (
             select 1 from user_sessions where token_hash = $2 and user_id = users.id and expires_at > now()
         ) from users where name = $1",
    )
    .bind(&name)
    .bind(token_hash_from_headers(headers))
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some((user, true)) => BrowserUser::Identified(user),
        Some((_, false)) => BrowserUser::LoginRequired,
        None => BrowserUser::Unregistered(name),
    })
}

pub(crate) async fn start_session(pool: &PgPool, user: Uuid) -> anyhow::Result<String> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("生成会话令牌失败"))?;
    let token = hex::encode(random);
    sqlx::query("insert into user_sessions (token_hash, user_id, expires_at) values ($1, $2, now() + interval '8760 hours')")
        .bind(secret_hash(&token))
        .bind(user)
        .execute(pool)
        .await?;
    Ok(token)
}

pub(crate) async fn end_session(pool: &PgPool, headers: &HeaderMap) -> Result<(), sqlx::Error> {
    if let Some(hash) = token_hash_from_headers(headers) {
        sqlx::query("delete from user_sessions where token_hash = $1").bind(hash).execute(pool).await?;
    }
    Ok(())
}

/// 建一个设了密码的管理员账号；名字已被占返回 `false`。只给服务器上的命令行用。
pub async fn create_admin(pool: &PgPool, name: &str, password: &str) -> anyhow::Result<bool> {
    if !matches!(register_with_password(pool, name, password).await?, Register::Created) {
        return Ok(false);
    }
    sqlx::query("update users set is_admin = true where name = $1").bind(name).execute(pool).await?;
    Ok(true)
}

/// 这个用户设了密码没有。花额度、占手机的操作只认设了密码并登录着的账号。
pub(crate) async fn has_password(pool: &PgPool, user: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select password_hash is not null from users where id = $1").bind(user).fetch_one(pool).await
}

/// 创建名字的结果。
pub enum Register {
    Created,
    /// 名字已经有人登记
    Taken,
}

pub const MIN_PASSWORD_CHARS: usize = 6;
pub const MAX_PASSWORD_CHARS: usize = 128;

/// 页面上创建名字：名字合格、密码长度合格，名字没被占才登记，密码只存 argon2 哈希。
pub async fn register_with_password(pool: &PgPool, name: &str, password: &str) -> anyhow::Result<Register> {
    let password = password.to_string();
    // argon2 吃 CPU，放到阻塞线程里算，别卡住异步运行时
    let hash = tokio::task::spawn_blocking(move || Argon2::default().hash_password(password.as_bytes()).map(|h| h.to_string()))
        .await?
        .map_err(|e| anyhow::anyhow!("计算密码哈希失败：{e}"))?;
    let user: Option<Uuid> = sqlx::query_scalar("insert into users (name, password_hash) values ($1, $2) on conflict (name) do nothing returning id")
        .bind(name)
        .bind(hash)
        .fetch_optional(pool)
        .await?;
    if user.is_none() {
        return Ok(Register::Taken);
    }
    Ok(Register::Created)
}

const FAILURE_LIMIT: u8 = 5;
const LOCK_TIME: Duration = Duration::from_secs(5 * 60);

pub(crate) enum PasswordCheck {
    Matched(Uuid),
    Rejected,
    Locked,
}

#[derive(Default)]
struct PasswordFailures {
    count: u8,
    locked_until: Option<Instant>,
}

impl PasswordFailures {
    fn locked(&mut self, now: Instant) -> bool {
        if let Some(until) = self.locked_until {
            if now < until {
                return true;
            }
            *self = Self::default();
        }
        false
    }

    fn record_failure(&mut self, now: Instant) {
        self.count += 1;
        if self.count == FAILURE_LIMIT {
            self.locked_until = Some(now + LOCK_TIME);
        }
    }
}

/// 登录和管理员密码校验共用计数。同一个名字串行验证，其他名字各自处理。
#[derive(Default)]
pub(crate) struct PasswordAuth {
    failures: Mutex<HashMap<String, Arc<tokio::sync::Mutex<PasswordFailures>>>>,
}

impl PasswordAuth {
    pub(crate) async fn check(&self, pool: &PgPool, name: &str, password: String, require_admin: bool) -> anyhow::Result<PasswordCheck> {
        // 管理员名字可能由运维直接入库，计数键用定长摘要。
        let key = secret_hash(name);
        let attempts = Arc::clone(self.failures.lock().unwrap().entry(key.clone()).or_default());
        let mut failures = attempts.lock().await;
        if failures.locked(Instant::now()) {
            return Ok(PasswordCheck::Locked);
        }
        let candidate: Option<(Uuid, String)> = sqlx::query_as(
            "select id, password_hash from users where name = $1 and password_hash is not null and (not $2 or is_admin)",
        )
        .bind(name)
        .bind(require_admin)
        .fetch_optional(pool)
        .await?;
        let user = tokio::task::spawn_blocking(move || match candidate {
            Some((user, hash)) => PasswordHash::new(&hash)
                .is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
                .then_some(user),
            None => {
                // 无可用密码时也做一次哈希，避免从校验耗时直接区分名字和密码错误。
                let _ = Argon2::default().hash_password(password.as_bytes());
                None
            }
        })
        .await?;
        if let Some(user) = user {
            *failures = PasswordFailures::default();
            let mut by_name = self.failures.lock().unwrap();
            // 有排队请求时继续共用同一把锁。
            if Arc::strong_count(&attempts) == 2 {
                by_name.remove(&key);
            }
            Ok(PasswordCheck::Matched(user))
        } else {
            failures.record_failure(Instant::now());
            Ok(PasswordCheck::Rejected)
        }
    }
}

pub async fn list_names(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("select name from users order by name").fetch_all(pool).await
}

pub const NEED_NAME_MESSAGE: &str = "先在右上角登录账号";
pub const NEED_PASSWORD_MESSAGE: &str = "这个名字没有设密码，不能做会花额度或占手机的操作：请在右上角登录一个设了密码的账号";
pub(crate) const NEED_LOGIN_MESSAGE: &str = "这个名字设了密码，请先登录";

#[cfg(test)]
#[test]
fn 密码失败五次后锁五分钟_期间的请求不延长锁定() {
    let now = Instant::now();
    let mut failures = PasswordFailures::default();
    for _ in 0..FAILURE_LIMIT {
        assert!(!failures.locked(now));
        failures.record_failure(now);
    }
    assert!(failures.locked(now + LOCK_TIME - Duration::from_secs(1)));
    assert!(!failures.locked(now + LOCK_TIME));
    assert_eq!(failures.count, 0);
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn 名字规则_去空白_长度_控制字符() {
        assert_eq!(clean_name("  小明 ").as_deref(), Some("小明"));
        for bad in ["", "   ", "带\n换行"] {
            assert!(clean_name(bad).is_none(), "{bad:?}");
        }
        assert!(clean_name(&"长".repeat(41)).is_none());
        assert!(clean_name(&"长".repeat(40)).is_some());
    }

    #[test]
    fn 请求头里的中文名字靠百分号编码传() {
        let mut h = HeaderMap::new();
        h.insert("x-user-name", "%E5%B0%8F%E6%98%8E".parse().unwrap());
        assert_eq!(name_from_headers(&h).as_deref(), Some("小明"));
        h.insert("x-user-name", "alice".parse().unwrap());
        assert_eq!(name_from_headers(&h).as_deref(), Some("alice"));
        for bad in ["%E5%B0", "%ZZ", "%FF%FE", "%0A"] {
            h.insert("x-user-name", bad.parse().unwrap());
            assert!(name_from_headers(&h).is_none(), "{bad}");
        }
        assert!(name_from_headers(&HeaderMap::new()).is_none());
    }
}
