//! 钉钉同步（只推送）：把群里要主席处理的事和汇报发到钉钉群的自定义机器人。平台的群消息仍是唯一记录。
//!
//! - 默认关闭：服务器本机没有配置文件就什么都不发。配置在页面上由管理员填，或直接改本机文件；页面只能写，读不回地址和密钥。
//! - 每个岗位可以配自己的机器人（名字、头像在钉钉里各自设）；没配的走默认机器人，开头标岗位。
//! - 只发文字：不发截图；走查记录里的逐步控件文字不发；发之前再过一遍脱敏（规则 2）。
//! - Webhook 地址和密钥等同于密钥：只在本机文件里（仅本人可读），不进库、日志、接口响应和报错。
//! - 每条最多试 3 次，失败原因记在消息上（规则 7）；按机器人限速。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::api::ApiState;
use crate::configs::require_admin;
use crate::groups::{engine, post_label, roster_post};
use crate::{AppState, internal};

const FILE_ENV: &str = "HAFA_DINGTALK_FILE";
const OFFICIAL: &str = "https://oapi.dingtalk.com/robot/send?access_token=";
const DEFAULT_ROBOT: &str = "default";
const TEXT_CHARS: usize = 1500;
/// 只发最近的消息：刚打开同步或服务停了很久时，不把旧账一股脑倒进钉钉
const FRESH_MIN: i32 = 15;
const MAX_ATTEMPTS: i32 = 3;
const BATCH: i64 = 30;
/// 每个机器人一分钟最多发几条（钉钉的限制是 20，留点余量）
const PER_MINUTE: usize = 18;
const TIMEOUT: Duration = Duration::from_secs(10);
const TEST_TEXT: &str = "测试平台：钉钉连接测试";
/// 页面改配置是「读出来、改、整个写回」，串行做才不会互相覆盖
static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Robot {
    webhook: String,
    /// 机器人安全设置里「加签」的密钥
    secret: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// 为真时把群里的全部发言都同步过去；默认只发要主席处理的和汇报
    #[serde(default)]
    mirror_all: bool,
    /// `default` 必填；其余键是岗位编码
    robots: HashMap<String, Robot>,
}

pub fn config_file() -> PathBuf {
    std::env::var_os(FILE_ENV).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/hafa/dingtalk.json"))
}

/// `Ok(None)` = 没有配置文件，同步关闭。错误信息里不带文件内容。
pub fn load(file: &std::path::Path) -> Result<Option<Config>, String> {
    let meta = match std::fs::metadata(file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("钉钉配置文件读不出来".into()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("钉钉配置文件权限太宽（别人可读），请执行 chmod 600 后再用".into());
        }
    }
    let raw = std::fs::read_to_string(file).map_err(|_| "钉钉配置文件读不出来".to_string())?;
    let config: Config = serde_json::from_str(&raw).map_err(|e| format!("钉钉配置文件格式不对（第 {} 行）", e.line()))?;
    if !config.robots.contains_key(DEFAULT_ROBOT) {
        return Err("钉钉配置里要有 default 机器人".into());
    }
    for (key, robot) in &config.robots {
        check_key(key)?;
        check_robot(key, robot)?;
    }
    Ok(Some(config))
}

fn check_key(key: &str) -> Result<(), String> {
    if key == DEFAULT_ROBOT || key == "chair" || roster_post(key) == Some(key) {
        Ok(())
    } else {
        Err("钉钉配置里的机器人键只能是 default 或岗位：chair、director、lead、login_tester、biz_tester、reviewer".into())
    }
}

/// 读文件和页面写入用同一套检查。报错里不带地址和密钥。
fn check_robot(key: &str, robot: &Robot) -> Result<(), String> {
    let local = robot.webhook.starts_with("http://127.0.0.1:");
    if !(robot.webhook.starts_with(OFFICIAL) || local) || robot.webhook.chars().any(char::is_whitespace) {
        return Err(format!("机器人「{key}」的 webhook 不对：要以 {OFFICIAL} 开头"));
    }
    if robot.secret.trim().is_empty() {
        return Err(format!("机器人「{key}」缺加签密钥：请在钉钉机器人的安全设置里选「加签」"));
    }
    Ok(())
}

/// 写回配置文件：先写仅本人可读的临时文件再改名，中途失败不会留下半个文件。
fn save(file: &std::path::Path, config: &Config) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = file.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&temp)?;
        out.write_all(&serde_json::to_vec_pretty(config)?)?;
        out.sync_all()?;
        std::fs::rename(&temp, file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// 配了几个机器人（没配或读不了算 0）。
pub(crate) fn robot_count(file: &std::path::Path) -> i64 {
    load(file).ok().flatten().map_or(0, |c| c.robots.len() as i64)
}

/// 加签：`HmacSHA256(密钥, "时间戳\n密钥")` 做 Base64，再做地址编码。
fn sign(secret: &str, timestamp_ms: i64) -> String {
    let mac = crate::evidence_sign::hmac_sha256(secret.as_bytes(), &[format!("{timestamp_ms}\n{secret}").as_bytes()]);
    base64::engine::general_purpose::STANDARD.encode(mac).replace('+', "%2B").replace('/', "%2F").replace('=', "%3D")
}

async fn send(client: &reqwest::Client, robot: &Robot, content: &str) -> Result<(), String> {
    let timestamp = chrono::Utc::now().timestamp_millis();
    let joiner = if robot.webhook.contains('?') { '&' } else { '?' };
    let url = format!("{}{joiner}timestamp={timestamp}&sign={}", robot.webhook, sign(&robot.secret, timestamp));
    // 错误里一律去掉地址（带 access_token 和签名）
    let response = client.post(url).json(&json!({ "msgtype": "text", "text": { "content": content } })).send().await.map_err(|e| format!("连不上钉钉：{}", e.without_url()))?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|e| format!("钉钉返回 {status}，内容读不懂：{}", e.without_url()))?;
    match body.get("errcode").and_then(Value::as_i64) {
        Some(0) => Ok(()),
        code => Err(format!("钉钉拒收（{}）：{}", code.map(|c| c.to_string()).unwrap_or_else(|| status.to_string()), body.get("errmsg").and_then(Value::as_str).unwrap_or("没有说明"))),
    }
}

/// 每个机器人最近一分钟发过几条。
#[derive(Default)]
pub struct Limiter(HashMap<String, VecDeque<Instant>>);

impl Limiter {
    fn take(&mut self, robot: &str) -> bool {
        let sent = self.0.entry(robot.to_string()).or_default();
        while sent.front().is_some_and(|t| t.elapsed() >= Duration::from_secs(60)) {
            sent.pop_front();
        }
        if sent.len() >= PER_MINUTE {
            return false;
        }
        sent.push_back(Instant::now());
        true
    }
}

/// 发一批该发的消息。返回发成功的条数。
pub async fn sweep(app: &AppState, config: &Config, limiter: &mut Limiter) -> Result<usize, sqlx::Error> {
    let rows = sqlx::query(
        "select m.id, m.text, m.author_kind, a.post, a.name, mo.name as module,
                exists (select 1 from group_members c where c.group_id = m.group_id and c.post = 'chair' and c.id = any(m.mentions)) as to_chair
         from group_messages m join groups g on g.id = m.group_id left join modules mo on mo.id = g.module_id left join group_members a on a.id = m.author_id
         where m.dingtalk_at is null and m.dingtalk_attempts < $1 and m.created_at > clock_timestamp() - make_interval(mins => $2)
           and ($3 or (m.author_kind <> 'human' and (
                 exists (select 1 from group_members c where c.group_id = m.group_id and c.post = 'chair' and c.id = any(m.mentions))
                 or (m.author_kind = 'system' and (m.text like '【模块汇报】%' or m.text like '【总监汇报】%' or m.text like '已停住：%')))))
         order by m.created_at limit $4",
    )
    .bind(MAX_ATTEMPTS)
    .bind(FRESH_MIN)
    .bind(config.mirror_all)
    .bind(BATCH)
    .fetch_all(app.pool())
    .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let Ok(client) = reqwest::Client::builder().timeout(TIMEOUT).redirect(reqwest::redirect::Policy::none()).build() else { return Ok(0) };
    let (mut done, mut blocked) = (0, HashSet::new());
    for r in rows {
        let id: Uuid = r.get("id");
        let post: Option<String> = r.get("post");
        let own = post.as_deref().and_then(|p| config.robots.get(p));
        let Some(robot) = own.or_else(|| config.robots.get(DEFAULT_ROBOT)) else { continue };
        // 限速或刚失败的机器人这一批先不发了，保持它那边的先后顺序
        if blocked.contains(&robot.webhook) {
            continue;
        }
        if !limiter.take(&robot.webhook) {
            blocked.insert(robot.webhook.clone());
            continue;
        }
        let module: Option<String> = r.get("module");
        let place = module.map(|m| format!("模块「{m}」")).unwrap_or_else(|| "总监群".into());
        let who = match (&post, r.get::<String, _>("author_kind").as_str()) {
            (Some(p), _) => {
                let (label, name): (&str, String) = (post_label(p), r.get("name"));
                if name == label { label.to_string() } else { format!("{label} {name}") }
            }
            (None, "system") => "系统".into(),
            _ => "成员".into(),
        };
        let header = if own.is_some() { format!("【{place}】") } else { format!("【{place} · {who}】") };
        let mut text: String = r.get("text");
        // 走查记录的逐步内容是手机屏幕上的文字，不往外发
        if text.starts_with("【走查记录】") {
            if let Some(at) = text.find("\n共 ") {
                text.truncate(at);
            }
        }
        let mut text = engine::clean(app, &text).await?;
        if text.chars().count() > TEXT_CHARS {
            text = format!("{}…（全文到平台上看）", text.chars().take(TEXT_CHARS).collect::<String>());
        }
        let tail = if r.get::<bool, _>("to_chair") { "\n（需要你处理，请到平台上回复）" } else { "" };
        match send(&client, robot, &format!("{header}{text}{tail}")).await {
            Ok(()) => {
                done += 1;
                sqlx::query("update group_messages set dingtalk_at = clock_timestamp(), dingtalk_attempts = dingtalk_attempts + 1, dingtalk_error = '' where id = $1").bind(id).execute(app.pool()).await?;
            }
            Err(why) => {
                tracing::warn!(message = %id, "钉钉同步失败：{why}");
                blocked.insert(robot.webhook.clone());
                sqlx::query("update group_messages set dingtalk_attempts = dingtalk_attempts + 1, dingtalk_error = left($2, 600) where id = $1").bind(id).bind(why).execute(app.pool()).await?;
            }
        }
    }
    Ok(done)
}

/// 后台同步。只在服务进程里启动；配置文件每次现读，填好或删掉不用重启。
pub fn spawn(app: AppState, every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (mut limiter, mut complained) = (Limiter::default(), String::new());
        loop {
            tokio::time::sleep(every).await;
            match load(&app.dingtalk_file()) {
                Ok(Some(config)) => {
                    complained.clear();
                    if let Err(e) = sweep(&app, &config, &mut limiter).await {
                        tracing::error!("钉钉同步的数据库操作失败：{e}");
                    }
                }
                Ok(None) => complained.clear(),
                Err(why) if why != complained => {
                    tracing::warn!("{why}");
                    complained = why;
                }
                Err(_) => {}
            }
        }
    })
}

/// `GET /api/dingtalk`：同步开没开、配了哪些岗位、最近一次失败原因。不返回地址和密钥。
pub(crate) async fn api_status(State(state): State<ApiState>, headers: HeaderMap) -> Result<impl IntoResponse, ApiError> {
    let recent: Option<String> = sqlx::query_scalar("select dingtalk_error from group_messages where dingtalk_error <> '' and created_at > clock_timestamp() - interval '1 day' order by created_at desc limit 1")
        .fetch_optional(state.app.pool())
        .await
        .map_err(|e| internal("查询钉钉同步状态失败", e))?;
    let can_write = require_admin(&state, &headers).await.is_ok();
    let body = match load(&state.app.dingtalk_file()) {
        Ok(Some(c)) => {
            let mut robots: Vec<&String> = c.robots.keys().collect();
            robots.sort();
            json!({ "configured": true, "problem": null, "mirror_all": c.mirror_all, "robots": robots, "recent_error": recent, "can_write": can_write })
        }
        Ok(None) => json!({ "configured": false, "problem": null, "mirror_all": false, "robots": [], "recent_error": null, "can_write": can_write }),
        Err(why) => json!({ "configured": false, "problem": why, "mirror_all": false, "robots": [], "recent_error": recent, "can_write": can_write }),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

// ---------------------------------------------------------------- 页面配置（只给管理员，只写不读）

type ApiError = (StatusCode, String);

fn bad(message: impl Into<String>) -> ApiError {
    (StatusCode::BAD_REQUEST, message.into())
}

fn conflict(message: impl Into<String>) -> ApiError {
    (StatusCode::CONFLICT, message.into())
}

fn file_failed(what: &str, e: std::io::Error) -> ApiError {
    internal(what, sqlx::Error::Io(e))
}

/// 现有配置；没有文件 = 空配置。文件坏了或权限不对就拒绝改，免得把手写的内容盖掉。
fn current(file: &std::path::Path) -> Result<Config, ApiError> {
    load(file).map(Option::unwrap_or_default).map_err(|why| conflict(format!("{why}。请先在服务器上修好或删掉配置文件")))
}

fn store(file: &std::path::Path, config: &Config) -> Result<StatusCode, ApiError> {
    save(file, config).map_err(|e| file_failed("写钉钉配置文件失败", e))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(crate) struct RobotBody {
    webhook: String,
    secret: String,
}

/// 新增或替换一个岗位的机器人。
pub(crate) async fn api_set_robot(State(state): State<ApiState>, UrlPath(key): UrlPath<String>, headers: HeaderMap, Json(body): Json<RobotBody>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    check_key(&key).map_err(bad)?;
    let robot = Robot { webhook: body.webhook.trim().to_string(), secret: body.secret.trim().to_string() };
    check_robot(&key, &robot).map_err(bad)?;
    let _writing = WRITING.lock().await;
    let file = state.app.dingtalk_file();
    let mut config = current(&file)?;
    if key != DEFAULT_ROBOT && !config.robots.contains_key(DEFAULT_ROBOT) {
        return Err(conflict("请先配默认机器人"));
    }
    config.robots.insert(key, robot);
    store(&file, &config)
}

/// 删掉一个机器人；删掉最后一个就删配置文件，推送随之关闭。
pub(crate) async fn api_delete_robot(State(state): State<ApiState>, UrlPath(key): UrlPath<String>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let _writing = WRITING.lock().await;
    let file = state.app.dingtalk_file();
    let mut config = current(&file)?;
    if config.robots.remove(&key).is_none() {
        return Err((StatusCode::NOT_FOUND, "这个岗位没有配机器人".into()));
    }
    if config.robots.is_empty() {
        std::fs::remove_file(&file).map_err(|e| file_failed("删除钉钉配置文件失败", e))?;
        return Ok(StatusCode::NO_CONTENT);
    }
    if key == DEFAULT_ROBOT {
        return Err(conflict("还有别的岗位机器人，默认机器人不能删。要全部关掉就先删其他的"));
    }
    store(&file, &config)
}

#[derive(Deserialize)]
pub(crate) struct MirrorBody {
    mirror_all: bool,
}

pub(crate) async fn api_set_mirror(State(state): State<ApiState>, headers: HeaderMap, Json(body): Json<MirrorBody>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let _writing = WRITING.lock().await;
    let file = state.app.dingtalk_file();
    let mut config = current(&file)?;
    if config.robots.is_empty() {
        return Err(conflict("请先配默认机器人"));
    }
    config.mirror_all = body.mirror_all;
    store(&file, &config)
}

/// 用某个机器人发一条固定的测试消息（会真的出现在钉钉群里）。
pub(crate) async fn api_test_robot(State(state): State<ApiState>, UrlPath(key): UrlPath<String>, headers: HeaderMap) -> Result<impl IntoResponse, ApiError> {
    require_admin(&state, &headers).await?;
    let config = current(&state.app.dingtalk_file())?;
    let Some(robot) = config.robots.get(&key) else { return Err((StatusCode::NOT_FOUND, "这个岗位没有配机器人".into())) };
    let who = if key == DEFAULT_ROBOT { "默认机器人" } else { post_label(&key) };
    let client = reqwest::Client::builder().timeout(TIMEOUT).redirect(reqwest::redirect::Policy::none()).build().map_err(|e| file_failed("建立连接失败", std::io::Error::other(e.without_url())))?;
    let body = match send(&client, robot, &format!("{TEST_TEXT}（{who}）")).await {
        Ok(()) => json!({ "ok": true, "detail": "钉钉已收下" }),
        Err(why) => json!({ "ok": false, "detail": why }),
    };
    Ok(Json(body))
}

#[cfg(test)]
#[path = "dingtalk_tests.rs"]
mod tests;
