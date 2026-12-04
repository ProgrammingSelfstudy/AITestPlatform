//! 飞书同步（只推送）：把群里要主席处理的事和汇报发到飞书群的自定义机器人。平台的群消息仍是唯一记录。
//!
//! - 默认关闭：服务器本机没有配置文件就什么都不发。配置在页面上由管理员填，或直接改本机文件；页面只能写，读不回地址和密钥。
//! - 每个岗位可以配自己的机器人（名字、头像在飞书里各自设）；某个模块还可以单独配（比如发到它自己的群）。
//!   选机器人的顺序：本模块的该岗位 → 本模块默认 → 公用的该岗位 → 公用默认。没用上岗位机器人时开头标岗位。
//! - 只发文字：不发截图；走查记录里的逐步控件文字不发；发之前再过一遍脱敏（规则 2）。
//! - Webhook 地址和密钥等同于密钥：只在本机文件里（仅本人可读），不进库、日志、接口响应和报错。
//! - 每条最多试 3 次，失败原因记在消息上（规则 7）；按机器人限速。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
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

const FILE_ENV: &str = "HAFA_FEISHU_FILE";
const OFFICIAL: &str = "https://open.feishu.cn/open-apis/bot/v2/hook/";
const DEFAULT_ROBOT: &str = "default";
const TEXT_CHARS: usize = 1500;
/// 只发最近的消息：刚打开同步或服务停了很久时，不把旧账一股脑倒进飞书
const FRESH_MIN: i32 = 15;
const MAX_ATTEMPTS: i32 = 3;
const BATCH: i64 = 30;
/// 每个机器人的发送上限（飞书的限制是每分钟 100 条、每秒 5 条，留点余量）
const PER_MINUTE: usize = 90;
const PER_SECOND: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(10);
const TEST_TEXT: &str = "测试平台：飞书连接测试";
/// 页面改配置是「读出来、改、整个写回」，串行做才不会互相覆盖
static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Robot {
    webhook: String,
    /// 机器人安全设置里「签名校验」的密钥
    secret: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// 为真时把群里的全部发言都同步过去；默认只发要主席处理的和汇报
    #[serde(default)]
    mirror_all: bool,
    /// 公用机器人。`default` 必填；其余键是岗位编码
    robots: HashMap<String, Robot>,
    /// 模块单独配的机器人：模块标识 → 同样的键（都可以不配）
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    modules: BTreeMap<String, HashMap<String, Robot>>,
}

impl Config {
    /// 某条消息该用哪个机器人；第二项表示用的是不是发言岗位自己的机器人。
    fn pick(&self, module: Option<&str>, post: Option<&str>) -> Option<(&Robot, bool)> {
        [module.and_then(|m| self.modules.get(m)), Some(&self.robots)].into_iter().flatten().find_map(|set| {
            post.and_then(|p| set.get(p)).map(|r| (r, true)).or_else(|| set.get(DEFAULT_ROBOT).map(|r| (r, false)))
        })
    }

    /// 公用（`None`）或某个模块的那一组机器人。
    fn set(&self, module: Option<&str>) -> Option<&HashMap<String, Robot>> {
        match module {
            None => Some(&self.robots),
            Some(m) => self.modules.get(m),
        }
    }

    fn count(&self) -> usize {
        self.robots.len() + self.modules.values().map(HashMap::len).sum::<usize>()
    }
}

pub fn config_file() -> PathBuf {
    std::env::var_os(FILE_ENV).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/hafa/feishu.json"))
}

/// `Ok(None)` = 没有配置文件，同步关闭。错误信息里不带文件内容。
pub fn load(file: &std::path::Path) -> Result<Option<Config>, String> {
    let meta = match std::fs::metadata(file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("飞书配置文件读不出来".into()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("飞书配置文件权限太宽（别人可读），请执行 chmod 600 后再用".into());
        }
    }
    let raw = std::fs::read_to_string(file).map_err(|_| "飞书配置文件读不出来".to_string())?;
    let config: Config = serde_json::from_str(&raw).map_err(|e| format!("飞书配置文件格式不对（第 {} 行）", e.line()))?;
    if !config.robots.contains_key(DEFAULT_ROBOT) {
        return Err("飞书配置里要有 default 机器人".into());
    }
    for (key, robot) in &config.robots {
        check_key(key, false)?;
        check_robot(key, robot)?;
    }
    for (module, set) in &config.modules {
        if Uuid::parse_str(module).is_err() {
            return Err("飞书配置里 modules 的键要是模块标识".into());
        }
        for (key, robot) in set {
            check_key(key, true)?;
            check_robot(key, robot)?;
        }
    }
    Ok(Some(config))
}

fn check_key(key: &str, in_module: bool) -> Result<(), String> {
    // 总监只在总监群发言，不属于任何模块
    if in_module && key == "director" {
        return Err("测试总监不属于某个模块，请在公用机器人里配".into());
    }
    if key == DEFAULT_ROBOT || key == "chair" || roster_post(key) == Some(key) {
        Ok(())
    } else {
        Err("飞书配置里的机器人键只能是 default 或岗位：chair、director、lead、login_tester、biz_tester、reviewer".into())
    }
}

/// 读文件和页面写入用同一套检查。报错里不带地址和密钥。
fn check_robot(key: &str, robot: &Robot) -> Result<(), String> {
    let official = robot.webhook.strip_prefix(OFFICIAL).is_some_and(|token| !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    let local = robot.webhook.starts_with("http://127.0.0.1:") && !robot.webhook.chars().any(char::is_whitespace);
    if !(official || local) {
        return Err(format!("机器人「{key}」的 webhook 不对：要是 {OFFICIAL} 开头的完整地址"));
    }
    if robot.secret.trim().is_empty() {
        return Err(format!("机器人「{key}」缺密钥：请在飞书机器人的安全设置里打开「签名校验」"));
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
    load(file).ok().flatten().map_or(0, |c| c.count() as i64)
}

/// 签名：以 "时间戳（秒）\n密钥" 作 HmacSHA256 的密钥、对空内容计算，再做 Base64。
fn sign(secret: &str, timestamp_s: i64) -> String {
    let mac = crate::evidence_sign::hmac_sha256(format!("{timestamp_s}\n{secret}").as_bytes(), &[]);
    base64::engine::general_purpose::STANDARD.encode(mac)
}

async fn send(client: &reqwest::Client, robot: &Robot, content: &str) -> Result<(), String> {
    let timestamp = chrono::Utc::now().timestamp();
    // 飞书会把文字里的 <at …> 当成提醒指令（包括提醒所有人），发出去前把尖括号换成全角
    let content = content.replace('<', "＜");
    let request = json!({ "timestamp": timestamp.to_string(), "sign": sign(&robot.secret, timestamp), "msg_type": "text", "content": { "text": content } });
    // 错误里一律去掉地址（地址本身就是凭证）
    let response = client.post(&robot.webhook).json(&request).send().await.map_err(|e| format!("连不上飞书：{}", e.without_url()))?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|e| format!("飞书返回 {status}，内容读不懂：{}", e.without_url()))?;
    match body.get("code").and_then(Value::as_i64) {
        Some(0) => Ok(()),
        code => Err(format!("飞书拒收（{}）：{}", code.map(|c| c.to_string()).unwrap_or_else(|| status.to_string()), body.get("msg").and_then(Value::as_str).unwrap_or("没有说明"))),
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
        if sent.len() >= PER_MINUTE || sent.iter().rev().take_while(|t| t.elapsed() < Duration::from_secs(1)).count() >= PER_SECOND {
            return false;
        }
        sent.push_back(Instant::now());
        true
    }
}

/// 发一批该发的消息。返回发成功的条数。
pub async fn sweep(app: &AppState, config: &Config, limiter: &mut Limiter) -> Result<usize, sqlx::Error> {
    let rows = sqlx::query(
        "select m.id, m.text, m.author_kind, a.post, a.name, mo.name as module, g.module_id,
                exists (select 1 from group_members c where c.group_id = m.group_id and c.post = 'chair' and c.id = any(m.mentions)) as to_chair
         from group_messages m join groups g on g.id = m.group_id left join modules mo on mo.id = g.module_id left join group_members a on a.id = m.author_id
         where m.feishu_at is null and m.feishu_attempts < $1 and m.created_at > clock_timestamp() - make_interval(mins => $2)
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
        let module_id = r.get::<Option<Uuid>, _>("module_id").map(|m| m.to_string());
        let Some((robot, own)) = config.pick(module_id.as_deref(), post.as_deref()) else { continue };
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
        let header = if own { format!("【{place}】") } else { format!("【{place} · {who}】") };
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
                sqlx::query("update group_messages set feishu_at = clock_timestamp(), feishu_attempts = feishu_attempts + 1, feishu_error = '' where id = $1").bind(id).execute(app.pool()).await?;
            }
            Err(why) => {
                tracing::warn!(message = %id, "飞书同步失败：{why}");
                blocked.insert(robot.webhook.clone());
                sqlx::query("update group_messages set feishu_attempts = feishu_attempts + 1, feishu_error = left($2, 600) where id = $1").bind(id).bind(why).execute(app.pool()).await?;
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
            match load(&app.feishu_file()) {
                Ok(Some(config)) => {
                    complained.clear();
                    if let Err(e) = sweep(&app, &config, &mut limiter).await {
                        tracing::error!("飞书同步的数据库操作失败：{e}");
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

/// `GET /api/feishu`：同步开没开、公用和各模块配了哪些岗位、最近一次失败原因。不返回地址和密钥。
pub(crate) async fn api_status(State(state): State<ApiState>, headers: HeaderMap) -> Result<impl IntoResponse, ApiError> {
    let recent: Option<String> = sqlx::query_scalar("select feishu_error from group_messages where feishu_error <> '' and created_at > clock_timestamp() - interval '1 day' order by created_at desc limit 1")
        .fetch_optional(state.app.pool())
        .await
        .map_err(|e| internal("查询飞书同步状态失败", e))?;
    let modules: Vec<Value> = sqlx::query("select m.id, p.name as project, m.name from modules m join projects p on p.id = m.project_id order by p.name, m.name")
        .fetch_all(state.app.pool())
        .await
        .map_err(|e| internal("查询模块失败", e))?
        .iter()
        .map(|r| json!({ "id": r.get::<Uuid, _>("id"), "project": r.get::<String, _>("project"), "name": r.get::<String, _>("name") }))
        .collect();
    let can_write = require_admin(&state, &headers).await.is_ok();
    let (config, problem) = match load(&state.app.feishu_file()) {
        Ok(config) => (config, None),
        Err(why) => (None, Some(why)),
    };
    let keys = |set: &HashMap<String, Robot>| {
        let mut keys: Vec<String> = set.keys().cloned().collect();
        keys.sort();
        keys
    };
    let body = json!({
        "configured": config.is_some(),
        "mirror_all": config.as_ref().is_some_and(|c| c.mirror_all),
        "robots": config.as_ref().map(|c| keys(&c.robots)).unwrap_or_default(),
        "module_robots": config.as_ref().map(|c| c.modules.iter().map(|(m, set)| (m.clone(), keys(set))).collect::<BTreeMap<_, _>>()).unwrap_or_default(),
        "modules": modules,
        "recent_error": if config.is_some() || problem.is_some() { recent } else { None },
        "problem": problem,
        "can_write": can_write,
    });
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
    save(file, config).map_err(|e| file_failed("写飞书配置文件失败", e))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(crate) struct RobotBody {
    webhook: String,
    secret: String,
}

/// 不带 `module` = 公用机器人。
#[derive(Deserialize)]
pub(crate) struct Scope {
    module: Option<Uuid>,
}

/// 新增或替换一个机器人。
pub(crate) async fn api_set_robot(State(state): State<ApiState>, UrlPath(key): UrlPath<String>, Query(scope): Query<Scope>, headers: HeaderMap, Json(body): Json<RobotBody>) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    check_key(&key, scope.module.is_some()).map_err(bad)?;
    let robot = Robot { webhook: body.webhook.trim().to_string(), secret: body.secret.trim().to_string() };
    check_robot(&key, &robot).map_err(bad)?;
    if let Some(module) = scope.module {
        module_name(&state, module).await?;
    }
    let _writing = WRITING.lock().await;
    let file = state.app.feishu_file();
    let mut config = current(&file)?;
    if (scope.module.is_some() || key != DEFAULT_ROBOT) && !config.robots.contains_key(DEFAULT_ROBOT) {
        return Err(conflict("请先配公用的默认机器人"));
    }
    match scope.module {
        None => config.robots.insert(key, robot),
        Some(module) => config.modules.entry(module.to_string()).or_default().insert(key, robot),
    };
    store(&file, &config)
}

async fn module_name(state: &ApiState, module: Uuid) -> Result<String, ApiError> {
    sqlx::query_scalar("select name from modules where id = $1")
        .bind(module)
        .fetch_optional(state.app.pool())
        .await
        .map_err(|e| internal("查询模块失败", e))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "没有这个模块".into()))
}

/// 删掉一个机器人；删掉最后一个就删配置文件，推送随之关闭。
pub(crate) async fn api_delete_robot(State(state): State<ApiState>, UrlPath(key): UrlPath<String>, Query(scope): Query<Scope>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    require_admin(&state, &headers).await?;
    let _writing = WRITING.lock().await;
    let file = state.app.feishu_file();
    let mut config = current(&file)?;
    let removed = match scope.module.map(|m| m.to_string()) {
        None => config.robots.remove(&key),
        Some(module) => {
            let removed = config.modules.get_mut(&module).and_then(|set| set.remove(&key));
            config.modules.retain(|_, set| !set.is_empty());
            removed
        }
    };
    if removed.is_none() {
        return Err((StatusCode::NOT_FOUND, "这个岗位没有配机器人".into()));
    }
    if config.count() == 0 {
        std::fs::remove_file(&file).map_err(|e| file_failed("删除飞书配置文件失败", e))?;
        return Ok(StatusCode::NO_CONTENT);
    }
    if !config.robots.contains_key(DEFAULT_ROBOT) {
        return Err(conflict("还有别的机器人，公用的默认机器人不能删。要全部关掉就先删其他的"));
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
    let file = state.app.feishu_file();
    let mut config = current(&file)?;
    if config.robots.is_empty() {
        return Err(conflict("请先配公用的默认机器人"));
    }
    config.mirror_all = body.mirror_all;
    store(&file, &config)
}

/// 用某个机器人发一条固定的测试消息（会真的出现在飞书群里）。
pub(crate) async fn api_test_robot(State(state): State<ApiState>, UrlPath(key): UrlPath<String>, Query(scope): Query<Scope>, headers: HeaderMap) -> Result<impl IntoResponse, ApiError> {
    require_admin(&state, &headers).await?;
    let config = current(&state.app.feishu_file())?;
    let module = scope.module.map(|m| m.to_string());
    let Some(robot) = config.set(module.as_deref()).and_then(|set| set.get(&key)) else { return Err((StatusCode::NOT_FOUND, "这个岗位没有配机器人".into())) };
    let mut who = if key == DEFAULT_ROBOT { "默认机器人" } else { post_label(&key) }.to_string();
    if let Some(module) = scope.module {
        who = format!("模块「{}」{who}", module_name(&state, module).await?);
    }
    let client = reqwest::Client::builder().timeout(TIMEOUT).redirect(reqwest::redirect::Policy::none()).build().map_err(|e| file_failed("建立连接失败", std::io::Error::other(e.without_url())))?;
    let body = match send(&client, robot, &format!("{TEST_TEXT}（{who}）")).await {
        Ok(()) => json!({ "ok": true, "detail": "飞书已收下" }),
        Err(why) => json!({ "ok": false, "detail": why }),
    };
    Ok(Json(body))
}

#[cfg(test)]
#[path = "feishu_tests.rs"]
mod tests;
