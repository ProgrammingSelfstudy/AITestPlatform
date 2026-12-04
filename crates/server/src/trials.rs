//! 录制用例和试跑。
//!
//! - 录制用例：人在录制页面上录的用例和 pytest 脚本。脚本里只有占位符 `{{account.xxx}}`，保存时再查一遍不能有明文。
//! - 试跑：在发起人自己节点的一台手机上跑一次（规则 9，路由层校验节点属主）。可以带一个账号：
//!   领取时占用（账号状态标 `leased`），节点运行时取一次明文注入（规则 2），结束、作废、超时都放回 `idle`。
//!   试跑不走 AI 执行的租约表；主账号池只借 `idle` 的账号，所以两边不会同时用同一个账号。
//! - 手机互斥：领取试跑和派发 run、领取回归一样先锁设备行，并按事实排除被占用的设备。
//! - 节点没回报（崩溃、重启）不会永远占着手机和账号：节点重启、超时都会转成「出错」并释放。

use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::accounts::{self, AccountKey, PoolSettings};

/// 领取后超过这么久还没回报，当作节点没有回报。比节点自己的试跑超时（15 分钟）留出余量。
pub const CLAIM_TIMEOUT_MINUTES: i32 = 30;
const MAX_DETAIL: usize = 1800;
const MAX_OUTPUT: usize = 18000;

#[derive(Debug, thiserror::Error)]
pub enum TrialError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Conflict(&'static str),
    /// 编号已被别的用例占用，要覆盖得明确确认
    #[error("{0}")]
    Exists(String),
    #[error("这个试跑不是你的节点领走的")]
    NotYours,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

type Res<T> = Result<T, TrialError>;

// ---------------------------------------------------------------- 录制用例

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewCase {
    pub code: String,
    pub title: String,
    #[serde(default)]
    pub preconditions: Vec<String>,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub expected: Vec<serde_json::Value>,
    pub script: String,
    #[serde(default = "default_start")]
    pub start_state: String,
    /// 编号已存在时是否覆盖（覆盖前旧版本会存进历史）。不给就不覆盖，免得新录的用例悄悄顶掉旧的
    #[serde(default)]
    pub overwrite: bool,
}

fn default_start() -> String {
    "logged_in".into()
}

#[derive(Debug, Serialize)]
pub struct CaseView {
    pub id: Uuid,
    pub code: String,
    pub title: String,
    pub preconditions: serde_json::Value,
    pub steps: serde_json::Value,
    pub expected: serde_json::Value,
    pub script: String,
    pub start_state: String,
    pub version: i32,
    pub updated_by: Option<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub last_trial: Option<TrialView>,
}

#[derive(Debug, Serialize, Clone)]
pub struct TrialView {
    pub id: Uuid,
    pub case_version: i32,
    pub node_id: Uuid,
    pub serial: String,
    pub account_mode: String,
    pub account_identity: Option<String>,
    /// 用到的账号的昵称（只给昵称，不给账号本身）
    pub account_nickname: Option<String>,
    pub start_state: String,
    pub status: String,
    pub detail: String,
    pub output: String,
    pub duration_ms: Option<i32>,
    pub requested_by: Option<String>,
    pub requested_at: chrono::DateTime<chrono::Utc>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// 和 pytest 插件认的用例号一致：`TC-` 开头，后面 1～64 个字母数字和横线，第一个不能是横线。
fn valid_code(code: &str) -> bool {
    let Some(rest) = code.strip_prefix("TC-") else { return false };
    !rest.is_empty() && rest.len() <= 64 && !rest.starts_with('-') && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// 账号占位符之外，不允许出现「password = "值"」「密码：'值'」这类明文写法（纵深防御：录制工具本来就不碰明文）。
pub(crate) fn looks_like_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["password", "passwd", "pwd", "username", "账号", "密码"].iter().any(|key| {
        lower.match_indices(key).any(|(at, _)| {
            let after = lower[at + key.len()..].trim_start();
            let Some(after) = after.strip_prefix(['=', ':', '：']) else { return false };
            let after = after.trim_start();
            let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { return false };
            let body = &after[quote.len_utf8()..];
            // 引号里是占位符（{{account.xxx}}）或空的不算
            !(body.starts_with("{{") || body.starts_with(quote))
        })
    })
}

fn validate(case: &NewCase) -> Res<()> {
    let bad = |m: &str| Err(TrialError::Invalid(m.into()));
    if !valid_code(&case.code) {
        return bad("编号要写成 TC-xxx（字母数字和横线），例如 TC-REC-01");
    }
    let title = case.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return bad("标题不能为空，最多 200 字");
    }
    if case.script.trim().is_empty() || case.script.chars().count() > 200_000 {
        return bad("脚本为空或太长");
    }
    if !case.script.contains(&format!("@pytest.mark.case(\"{}\")", case.code)) {
        return bad("脚本里的 @pytest.mark.case(...) 和编号对不上");
    }
    if looks_like_secret(&case.script) || case.preconditions.iter().chain(case.steps.iter()).any(|t| looks_like_secret(t)) {
        return bad("脚本或用例里像是写了明文账号密码：账号密码只能写占位符 {{account.username}} / {{account.password}}");
    }
    if !matches!(case.start_state.as_str(), "logged_in" | "logged_out" | "any") {
        return bad("起始状态只能是 logged_in / logged_out / any");
    }
    if case.preconditions.len() > 50 || case.steps.len() > 500 || case.expected.len() > 200 {
        return bad("前置条件、步骤或预期太多");
    }
    Ok(())
}

pub async fn project_id(pool: &PgPool, project: &str) -> Res<Uuid> {
    sqlx::query_scalar("select id from projects where name = $1").bind(project).fetch_optional(pool).await?.ok_or(TrialError::NotFound("没有这个项目"))
}

/// 保存录制用例，返回（id，版本）。编号已存在时：没说覆盖就拒绝（告诉人被谁占了）；说了覆盖就先把旧版本存进历史，再升版本。
pub async fn save_case(pool: &PgPool, project: Uuid, user: Uuid, case: &NewCase) -> Res<(Uuid, i32)> {
    validate(case)?;
    let mut tx = pool.begin().await?;
    // 唯一约束同时保护尚不存在的编号。并发首次保存时，只有真正插入的请求能在这里返回。
    let inserted: Option<(Uuid, i32)> = sqlx::query_as(
        "insert into recorded_cases (project_id, code, title, preconditions, steps, expected, script, start_state, created_by, updated_by)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
         on conflict (project_id, code) do nothing returning id, version",
    )
    .bind(project)
    .bind(&case.code)
    .bind(case.title.trim())
    .bind(serde_json::json!(case.preconditions))
    .bind(serde_json::json!(case.steps))
    .bind(serde_json::json!(case.expected))
    .bind(&case.script)
    .bind(&case.start_state)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(row) = inserted {
        tx.commit().await?;
        return Ok(row);
    }
    let (id, title, version): (Uuid, String, i32) =
        sqlx::query_as("select id, title, version from recorded_cases where project_id = $1 and code = $2 for update")
            .bind(project).bind(&case.code).fetch_optional(&mut *tx).await?
            .ok_or(TrialError::Conflict("用例刚被删除，请重新保存"))?;
    if !case.overwrite {
        return Err(TrialError::Exists(format!("编号 {} 已经是「{title}」（版本 {version}）：换一个编号，或确认覆盖（旧版本会存进历史，可以恢复）", case.code)));
    }
    sqlx::query(
        "insert into recorded_case_versions (recorded_case_id, version, title, preconditions, steps, expected, script, start_state, saved_by, saved_at)
         select id, version, title, preconditions, steps, expected, script, start_state, updated_by, updated_at from recorded_cases where id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let version = sqlx::query_scalar(
        "update recorded_cases set title = $2, preconditions = $3, steps = $4, expected = $5, script = $6,
         start_state = $7, updated_by = $8, updated_at = clock_timestamp(), version = version + 1 where id = $1 returning version",
    )
    .bind(id).bind(case.title.trim()).bind(serde_json::json!(case.preconditions)).bind(serde_json::json!(case.steps))
    .bind(serde_json::json!(case.expected)).bind(&case.script).bind(&case.start_state).bind(user)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((id, version))
}

#[derive(Debug, Serialize)]
pub struct VersionView {
    pub version: i32,
    pub title: String,
    pub preconditions: serde_json::Value,
    pub steps: serde_json::Value,
    pub expected: serde_json::Value,
    pub script: String,
    pub start_state: String,
    pub saved_by: Option<String>,
    pub saved_at: chrono::DateTime<chrono::Utc>,
}

/// 历史版本（新的在前）。
pub async fn versions(pool: &PgPool, id: Uuid) -> Res<Vec<VersionView>> {
    let rows = sqlx::query(
        "select v.version, v.title, v.preconditions, v.steps, v.expected, v.script, v.start_state, u.name as saved_by, v.saved_at
         from recorded_case_versions v left join users u on u.id = v.saved_by where v.recorded_case_id = $1 order by v.version desc",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| VersionView {
            version: r.get("version"), title: r.get("title"), preconditions: r.get("preconditions"), steps: r.get("steps"), expected: r.get("expected"),
            script: r.get("script"), start_state: r.get("start_state"), saved_by: r.get("saved_by"), saved_at: r.get("saved_at"),
        })
        .collect())
}

/// 恢复成某个历史版本：当前版本先存进历史，再把那个版本的内容存成新版本（版本号继续往上，不回退）。
pub async fn restore_version(pool: &PgPool, id: Uuid, version: i32, user: Uuid) -> Res<i32> {
    let mut tx = pool.begin().await?;
    let current: Option<i32> = sqlx::query_scalar("select version from recorded_cases where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?;
    current.ok_or(TrialError::NotFound("没有这个录制用例"))?;
    let exists: bool = sqlx::query_scalar("select exists (select 1 from recorded_case_versions where recorded_case_id = $1 and version = $2)").bind(id).bind(version).fetch_one(&mut *tx).await?;
    if !exists {
        return Err(TrialError::NotFound("没有这个历史版本"));
    }
    sqlx::query(
        "insert into recorded_case_versions (recorded_case_id, version, title, preconditions, steps, expected, script, start_state, saved_by, saved_at)
         select id, version, title, preconditions, steps, expected, script, start_state, updated_by, updated_at from recorded_cases where id = $1
         on conflict (recorded_case_id, version) do nothing",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let new_version: i32 = sqlx::query_scalar(
        "update recorded_cases c set title = v.title, preconditions = v.preconditions, steps = v.steps, expected = v.expected,
           script = v.script, start_state = v.start_state, updated_by = $3, updated_at = clock_timestamp(), version = c.version + 1
         from recorded_case_versions v where c.id = $1 and v.recorded_case_id = $1 and v.version = $2 returning c.version",
    )
    .bind(id)
    .bind(version)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(new_version)
}

/// 改起始状态（保存后在试跑页面上调）。不升版本：脚本没变。
pub async fn set_start_state(pool: &PgPool, id: Uuid, start_state: &str) -> Res<()> {
    if !matches!(start_state, "logged_in" | "logged_out" | "any") {
        return Err(TrialError::Invalid("起始状态只能是 logged_in / logged_out / any".into()));
    }
    let done = sqlx::query("update recorded_cases set start_state = $2, updated_at = clock_timestamp() where id = $1").bind(id).bind(start_state).execute(pool).await?;
    if done.rows_affected() == 0 {
        return Err(TrialError::NotFound("没有这个录制用例"));
    }
    Ok(())
}

pub async fn delete_case(pool: &PgPool, id: Uuid) -> Res<()> {
    let mut tx = pool.begin().await?;
    let running: bool = sqlx::query_scalar("select exists (select 1 from trial_runs where recorded_case_id = $1 and status in ('queued', 'running'))").bind(id).fetch_one(&mut *tx).await?;
    if running {
        return Err(TrialError::Conflict("这条用例还有排队或运行中的试跑，等它结束或取消后再删"));
    }
    let done = sqlx::query("delete from recorded_cases where id = $1").bind(id).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(TrialError::NotFound("没有这个录制用例"));
    }
    tx.commit().await?;
    Ok(())
}

const TRIAL_COLUMNS: &str = "t.id, t.case_version, t.node_id, t.serial, t.account_mode, t.account_identity,
    a.nickname as account_nickname, t.start_state, t.status, t.detail, t.output, t.duration_ms,
    u.name as requested_by, t.requested_at, t.finished_at";
const TRIAL_JOINS: &str = "left join test_accounts a on a.id = coalesce(t.leased_account_id, t.account_id) left join users u on u.id = t.requested_by";

fn trial_from(row: &sqlx::postgres::PgRow) -> TrialView {
    let nickname: Option<String> = row.get("account_nickname");
    TrialView {
        id: row.get("id"),
        case_version: row.get("case_version"),
        node_id: row.get("node_id"),
        serial: row.get("serial"),
        account_mode: row.get("account_mode"),
        account_identity: row.get("account_identity"),
        account_nickname: nickname.filter(|n| !n.is_empty()),
        start_state: row.get("start_state"),
        status: row.get("status"),
        detail: row.get("detail"),
        output: row.get("output"),
        duration_ms: row.get("duration_ms"),
        requested_by: row.get("requested_by"),
        requested_at: row.get("requested_at"),
        finished_at: row.get("finished_at"),
    }
}

fn case_from(row: &sqlx::postgres::PgRow, last_trial: Option<TrialView>) -> CaseView {
    CaseView {
        id: row.get("id"),
        code: row.get("code"),
        title: row.get("title"),
        preconditions: row.get("preconditions"),
        steps: row.get("steps"),
        expected: row.get("expected"),
        script: row.get("script"),
        start_state: row.get("start_state"),
        version: row.get("version"),
        updated_by: row.get("updated_by_name"),
        updated_at: row.get("updated_at"),
        last_trial,
    }
}

// 下面几处 SQL 拼的只是本文件里写死的列和连接片段（没有任何用户输入），用户数据一律走 bind。
const CASE_SELECT: &str = "select c.*, u.name as updated_by_name from recorded_cases c left join users u on u.id = c.updated_by";

pub async fn list_cases(pool: &PgPool, project: Uuid) -> Res<Vec<CaseView>> {
    let rows = sqlx::query(AssertSqlSafe(format!("{CASE_SELECT} where c.project_id = $1 order by c.code"))).bind(project).fetch_all(pool).await?;
    let lasts = sqlx::query(AssertSqlSafe(format!(
        "select distinct on (t.recorded_case_id) t.recorded_case_id, {TRIAL_COLUMNS} from trial_runs t {TRIAL_JOINS}
         join recorded_cases c on c.id = t.recorded_case_id where c.project_id = $1
         order by t.recorded_case_id, t.requested_at desc"
    )))
    .bind(project)
    .fetch_all(pool)
    .await?;
    let mut last: std::collections::HashMap<Uuid, TrialView> = lasts.iter().map(|r| (r.get("recorded_case_id"), trial_from(r))).collect();
    Ok(rows.iter().map(|r| { let id: Uuid = r.get("id"); case_from(r, last.remove(&id)) }).collect())
}

pub async fn case_detail(pool: &PgPool, id: Uuid) -> Res<(CaseView, Vec<TrialView>)> {
    let row = sqlx::query(AssertSqlSafe(format!("{CASE_SELECT} where c.id = $1"))).bind(id).fetch_optional(pool).await?.ok_or(TrialError::NotFound("没有这个录制用例"))?;
    let trials: Vec<TrialView> = sqlx::query(AssertSqlSafe(format!("select {TRIAL_COLUMNS} from trial_runs t {TRIAL_JOINS} where t.recorded_case_id = $1 order by t.requested_at desc limit 30")))
        .bind(id)
        .fetch_all(pool)
        .await?
        .iter()
        .map(trial_from)
        .collect();
    Ok((case_from(&row, trials.first().cloned()), trials))
}

// ---------------------------------------------------------------- 试跑：排队、取消

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTrial {
    pub node_id: Uuid,
    pub serial: String,
    /// none / identity / account
    pub account_mode: String,
    #[serde(default)]
    pub account_identity: Option<String>,
    #[serde(default)]
    pub account_id: Option<Uuid>,
}

/// 试跑所属的节点，用来校验发起人是不是节点属主。
pub async fn trial_node(pool: &PgPool, id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("select node_id from trial_runs where id = $1").bind(id).fetch_optional(pool).await
}

/// 排一次试跑。设备必须是这个节点登记过的；账号按方式校验存在，真正占用在领取时。
pub async fn create_trial(pool: &PgPool, case_id: Uuid, user: Uuid, t: &NewTrial) -> Res<Uuid> {
    let mut tx = pool.begin().await?;
    let case: Option<(Uuid, i32, String, String)> =
        sqlx::query_as("select project_id, version, script, start_state from recorded_cases where id = $1 for share").bind(case_id).fetch_optional(&mut *tx).await?;
    let (project, version, script, start_state) = case.ok_or(TrialError::NotFound("没有这个录制用例"))?;
    let device: bool = sqlx::query_scalar("select exists (select 1 from devices where node_id = $1 and serial = $2)").bind(t.node_id).bind(&t.serial).fetch_one(&mut *tx).await?;
    if !device {
        return Err(TrialError::Invalid("这个节点上没有这台手机".into()));
    }
    let (identity, account) = match t.account_mode.as_str() {
        "none" => (None, None),
        "identity" => {
            let code = t.account_identity.as_deref().map(str::trim).filter(|c| !c.is_empty()).ok_or_else(|| TrialError::Invalid("请选择用户类型".into()))?;
            if !accounts::identity_exists(&mut *tx, code).await? {
                return Err(TrialError::Invalid(format!("没有这个用户类型：{code}")));
            }
            (Some(code.to_string()), None)
        }
        "account" => {
            let id = t.account_id.ok_or_else(|| TrialError::Invalid("请选择账号".into()))?;
            (None, Some(id))
        }
        _ => return Err(TrialError::Invalid("账号方式只能是 none / identity / account".into())),
    };
    if t.account_mode != "none" {
        let env = account_env().ok_or_else(|| TrialError::Invalid("试跑账号环境配置无效".into()))?;
        // 排队只允许等待暂时忙或冷却中的账号。环境、身份和绑定手机必须已经匹配。
        let matches: bool = sqlx::query_scalar(
            "select exists (select 1 from test_accounts where project_id = $1 and env = $2 and status <> 'quarantined'
               and (device_serial is null or device_serial = $3)
               and ($4::text is null or $4 = any(identities)) and ($5::uuid is null or id = $5))",
        )
        .bind(project).bind(env).bind(&t.serial).bind(identity.as_deref()).bind(account)
        .fetch_one(&mut *tx).await?;
        if !matches {
            return Err(TrialError::Invalid("当前环境和这台手机没有匹配的账号，请重新选择账号或用户类型".into()));
        }
    }
    if start_state != "any" && t.account_mode == "none" && script.contains("{{account.") {
        return Err(TrialError::Invalid("脚本里要输入账号密码，试跑时要选一个账号".into()));
    }
    if start_state == "logged_in" && t.account_mode == "none" {
        return Err(TrialError::Invalid("这条用例的起始状态是「已登录」：要选一个账号，setup 才能先登录".into()));
    }
    let id: Uuid = sqlx::query_scalar(
        "insert into trial_runs (recorded_case_id, case_version, script, start_state, node_id, serial, account_mode, account_identity, account_id, requested_by)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) returning id",
    )
    .bind(case_id).bind(version).bind(&script).bind(&start_state).bind(t.node_id).bind(&t.serial)
    .bind(&t.account_mode).bind(identity).bind(account).bind(user)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn cancel_trial(pool: &PgPool, id: Uuid) -> Res<()> {
    let done = sqlx::query("update trial_runs set status = 'cancelled', finished_at = clock_timestamp() where id = $1 and status = 'queued'").bind(id).execute(pool).await?;
    if done.rows_affected() > 0 {
        return Ok(());
    }
    let exists: bool = sqlx::query_scalar("select exists (select 1 from trial_runs where id = $1)").bind(id).fetch_one(pool).await?;
    Err(if exists { TrialError::Conflict("这个试跑已经在手机上跑或已经结束，不能取消") } else { TrialError::NotFound("没有这个试跑") })
}

// ---------------------------------------------------------------- 试跑：节点领取、取凭证、回报

/// 节点领到的试跑。
#[derive(Debug, Serialize)]
pub struct Claimed {
    pub id: Uuid,
    pub code: String,
    pub script: String,
    pub start_state: String,
    pub serial: String,
    /// 有账号：节点要去取一次凭证
    pub has_account: bool,
}

/// 释放试跑占用的账号和手机。账号放回 idle（被隔离的保持隔离）；手机没有别的占用就放回 idle。
async fn release(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "with r as (update trial_runs set account_held = false where id = $1 and account_held returning leased_account_id)
         update test_accounts a set status = case when a.status = 'quarantined' then 'quarantined' else 'idle' end
         from r where a.id = r.leased_account_id",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "update devices d set status = 'idle' from trial_runs t
         where t.id = $1 and d.node_id = t.node_id and d.serial = t.serial and d.status = 'busy'
           and not exists (select 1 from runs r where r.device_id = d.id and r.status in ('assigned','running','judging','node_lost'))
           and not exists (select 1 from regression_requests q where q.node_id = d.node_id and q.serial = d.serial and q.status = 'running')
           and not exists (select 1 from trial_runs x where x.node_id = d.node_id and x.serial = d.serial and x.status = 'running' and x.id <> t.id)",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// 把运行中的试跑转成「出错」并释放。`node` 为空表示所有节点（服务重启时用）。
pub async fn fail_running(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, node: Option<Uuid>, reason: &str) -> Result<u64, sqlx::Error> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "update trial_runs set status = 'error', detail = $2, finished_at = clock_timestamp()
         where status = 'running' and ($1::uuid is null or node_id = $1) returning id",
    )
    .bind(node)
    .bind(reason)
    .fetch_all(&mut **tx)
    .await?;
    for id in &ids {
        release(tx, *id).await?;
    }
    Ok(ids.len() as u64)
}

/// 领走后超时没回报的试跑转成「出错」并释放。
pub async fn expire_stale(pool: &PgPool, node: Option<Uuid>) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "update trial_runs set status = 'error', detail = '节点领取后超过时限没有回报结果', finished_at = clock_timestamp()
         where status = 'running' and ($1::uuid is null or node_id = $1) and claimed_at < clock_timestamp() - make_interval(mins => $2) returning id",
    )
    .bind(node)
    .bind(CLAIM_TIMEOUT_MINUTES)
    .fetch_all(&mut *tx)
    .await?;
    for id in &ids {
        release(&mut *tx, *id).await?;
    }
    tx.commit().await?;
    Ok(ids.len() as u64)
}

pub(crate) fn account_env() -> Option<String> {
    PoolSettings::from_env().map(|s| s.env)
}

/// 给试跑选一个账号：和主账号池同样的条件（同项目、同环境、空闲、冷却完、绑定的手机对得上、没被 AI 执行的租约占着）。
async fn pick_account(conn: &mut PgConnection, project: Uuid, serial: &str, identity: Option<&str>, account: Option<Uuid>) -> Result<Option<Uuid>, sqlx::Error> {
    let Some(env) = account_env() else { return Ok(None) };
    sqlx::query_scalar(
        "select id from test_accounts where project_id = $1 and env = $2
           -- 冷却到期的账号和空闲的一样可以借（主账号池在借的时候才把它们放回空闲，这里不能等）
           and (status = 'idle' or (status = 'cooling' and cooldown_until <= clock_timestamp()))
           and (device_serial is null or device_serial = $3)
           and ($4::text is null or $4 = any(identities))
           and ($5::uuid is null or id = $5)
           and (cooldown_until is null or cooldown_until <= clock_timestamp())
           and not exists (select 1 from account_leases l where l.account_id = test_accounts.id and l.released_at is null)
         order by device_serial is null, created_at, id for update skip locked limit 1",
    )
    .bind(project).bind(env).bind(serial).bind(identity).bind(account)
    .fetch_optional(conn)
    .await
}

/// 节点领取一个试跑：按排队顺序找第一个「手机空闲、要的账号借得到」的。都不满足返回 `None`，继续排队。
pub async fn claim(pool: &PgPool, node_id: Uuid) -> Result<Option<Claimed>, sqlx::Error> {
    // 超时清理单独提交，不和后面的早退放在同一个事务里
    expire_stale(pool, Some(node_id)).await?;
    let queued: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as("select id, serial, requested_by from trial_runs where node_id = $1 and status = 'queued' order by requested_at, id")
        .bind(node_id)
        .fetch_all(pool)
        .await?;
    for (trial_id, serial, requested_by) in queued {
        let mut tx = pool.begin().await?;
        // 属主可在排队期间变化。持有共享行锁直到领取提交，避免节点刚换人又派发旧主人的任务。
        let owner: Option<Uuid> = sqlx::query_scalar("select owner_user_id from nodes where id = $1 for share")
            .bind(node_id).fetch_one(&mut *tx).await?;
        if owner.is_none() || owner != requested_by {
            sqlx::query("update trial_runs set status = 'cancelled', detail = '节点属主已变更', finished_at = clock_timestamp() where id = $1 and status = 'queued'")
                .bind(trial_id).execute(&mut *tx).await?;
            tx.commit().await?;
            continue;
        }
        // 先锁设备行，和派发 run、领取回归串行化；占用按事实判断（活跃 run、运行中的回归和试跑）
        let device: Option<(Uuid, String)> = sqlx::query_as("select id, status from devices where node_id = $1 and serial = $2 for update").bind(node_id).bind(&serial).fetch_optional(&mut *tx).await?;
        let Some((device_id, status)) = device else { continue };
        let busy: bool = sqlx::query_scalar(
            "select exists (select 1 from runs r where r.device_id = $1 and r.status in ('assigned','running','judging','node_lost'))
                 or exists (select 1 from regression_requests q where q.node_id = $2 and q.serial = $3 and q.status = 'running')
                 or exists (select 1 from trial_runs x where x.node_id = $2 and x.serial = $3 and x.status = 'running')",
        )
        .bind(device_id).bind(node_id).bind(&serial)
        .fetch_one(&mut *tx)
        .await?;
        if status == "offline" || busy {
            continue;
        }
        let row = sqlx::query(
            "select t.account_mode, t.account_identity, t.account_id, t.script, t.start_state, c.code, c.project_id
             from trial_runs t join recorded_cases c on c.id = t.recorded_case_id
             where t.id = $1 and t.status = 'queued' for update of t skip locked",
        )
        .bind(trial_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else { continue };
        let mode: String = row.get("account_mode");
        let account = if mode == "none" {
            None
        } else {
            let identity: Option<String> = row.get("account_identity");
            let wanted: Option<Uuid> = row.get("account_id");
            match pick_account(&mut *tx, row.get("project_id"), &serial, identity.as_deref(), wanted).await? {
                Some(id) => Some(id),
                None => continue, // 账号暂时借不到：留在队里，看下一个
            }
        };
        if let Some(id) = account {
            sqlx::query("update test_accounts set status = 'leased', cooldown_until = null where id = $1").bind(id).execute(&mut *tx).await?;
        }
        sqlx::query(
            "update trial_runs set status = 'running', claimed_at = clock_timestamp(), leased_account_id = $2, account_held = $3 where id = $1",
        )
        .bind(trial_id)
        .bind(account)
        .bind(account.is_some())
        .execute(&mut *tx)
        .await?;
        sqlx::query("update devices set status = 'busy' where id = $1").bind(device_id).execute(&mut *tx).await?;
        tx.commit().await?;
        return Ok(Some(Claimed { id: trial_id, code: row.get("code"), script: row.get("script"), start_state: row.get("start_state"), serial, has_account: account.is_some() }));
    }
    Ok(None)
}

pub enum CredentialError {
    Forbidden,
    Gone,
    Unavailable,
    Cipher,
    Database,
}

/// 节点取一次试跑账号的明文。只能是领走它的节点、试跑还在跑、账号还占着、之前没取过。
pub async fn take_credentials(pool: &PgPool, key: Option<&AccountKey>, trial: Uuid, node: Uuid) -> Result<protocol::LeaseCredentials, CredentialError> {
    let db = |_| CredentialError::Database;
    let mut tx = pool.begin().await.map_err(db)?;
    let owner: Uuid = sqlx::query_scalar("select node_id from trial_runs where id = $1 for update").bind(trial).fetch_optional(&mut *tx).await.map_err(db)?.ok_or(CredentialError::Gone)?;
    if owner != node {
        return Err(CredentialError::Forbidden);
    }
    let (account_id, username_enc, password_enc): (Uuid, Vec<u8>, Vec<u8>) = sqlx::query_as(
        "update trial_runs t set credentials_fetched_at = clock_timestamp() from test_accounts a
         where t.id = $1 and t.node_id = $2 and t.status = 'running' and t.account_held and t.credentials_fetched_at is null
           and a.id = t.leased_account_id and a.status = 'leased'
         returning a.id, a.username_enc, a.password_enc",
    )
    .bind(trial)
    .bind(node)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or(CredentialError::Gone)?;
    let key = key.ok_or(CredentialError::Unavailable)?;
    let username = accounts::decrypt(key, account_id, &username_enc).map_err(|_| CredentialError::Cipher)?;
    let password = accounts::decrypt(key, account_id, &password_enc).map_err(|_| CredentialError::Cipher)?;
    tx.commit().await.map_err(db)?;
    Ok(protocol::LeaseCredentials { account_id, username, password })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finish {
    /// passed / failed（脚本跑出的结论）/ error（环境问题，没得到结论）
    pub status: String,
    pub detail: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

fn clip(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max { text.to_string() } else { format!("…{}", text.chars().skip(n - max + 1).collect::<String>()) }
}

/// 节点回报结果并释放账号和手机。只有领走它的节点、且仍在运行中才能回报。
pub async fn finish(pool: &PgPool, node: Uuid, id: Uuid, f: &Finish) -> Res<()> {
    if !matches!(f.status.as_str(), "passed" | "failed" | "error") {
        return Err(TrialError::Invalid("结果只能是 passed / failed / error".into()));
    }
    let mut tx = pool.begin().await?;
    let row: Option<(Uuid, String)> = sqlx::query_as("select node_id, status from trial_runs where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?;
    let (owner, status) = row.ok_or(TrialError::NotFound("没有这个试跑"))?;
    if owner != node {
        return Err(TrialError::NotYours);
    }
    if status != "running" {
        return Err(TrialError::Conflict("这个试跑已经结束（可能超时被作废了），结果没有记录"));
    }
    sqlx::query("update trial_runs set status = $2, detail = $3, output = $4, duration_ms = $5, finished_at = clock_timestamp() where id = $1")
        .bind(id)
        .bind(&f.status)
        .bind(clip(&f.detail, MAX_DETAIL))
        .bind(clip(&f.output, MAX_OUTPUT))
        .bind(f.duration_ms.map(|d| d.min(i32::MAX as u64) as i32))
        .execute(&mut *tx)
        .await?;
    release(&mut *tx, id).await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 用例号规则和插件一致() {
        assert!(valid_code("TC-REC-01") && valid_code("TC-1"));
        for bad in ["TC-", "TC--1", "tc-1", "TC-a_b", "../TC-1", "TC-1/../x"] {
            assert!(!valid_code(bad), "{bad}");
        }
    }

    #[test]
    fn 明文账号密码会被拦下_占位符不会() {
        assert!(looks_like_secret(r#"password = "abc123""#));
        assert!(looks_like_secret("密码：'qwe'"));
        assert!(!looks_like_secret(r#"ui.type_hint("Password", "{{account.password}}")"#));
        assert!(!looks_like_secret(r#"password = "{{account.password}}""#));
        assert!(!looks_like_secret("在「Password」输入框输入密码 {{account.password}}"));
    }
}
