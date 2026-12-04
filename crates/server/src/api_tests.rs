use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::ServiceExt;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Method, Request as HttpRequest};
use protocol::{ExecutorDone, FinalResult, JudgeDone, JudgeItem, JudgeStatus, Step, Verdict};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgPoolOptions;

use super::*;
use crate::cases::{self, NewCase};
use crate::test_support::test_state;
use crate::{Config, Inner, app_with_paths};

const MODELS: &str = r#"{
  "roles": [
    {"id":"executor-codex","slot":"executor","name":"执行员 · Codex","source":"codex_exec",
     "default":{"model":"测试执行模型","effort":"max"},
     "models":[{"model":"测试执行模型","efforts":["high","max"]},{"model":"另一执行模型","efforts":["low"]}]},
    {"id":"judge-claude","slot":"judge","name":"判定员 · Claude","source":"claude_cli",
     "default":{"model":"测试判定模型","effort":null},
     "models":[{"model":"测试判定模型","efforts":[]}]},
    {"id":"judge-agy","slot":"judge","name":"判定员 · Gemini","source":"agy",
     "default":{"model":"测试Gemini模型","effort":null},
     "models":[{"model":"测试Gemini模型","efforts":[]}]}
  ]
}"#;
const TOKEN: &str = "test-node-token";
/// 测试用户的名字「测试用户」，请求头里中文要百分号编码（身份只记名字，不是机密）
const USER_NAME: &str = "%E6%B5%8B%E8%AF%95%E7%94%A8%E6%88%B7";
const REVIEW_TOKEN: &str = "synthetic-review-token-012345";
const CREATE_ROUTE: &str = "/api/tasks";
const BAD_CANCEL_ROUTE: &str = "/api/runs/not-a-uuid/cancel";
const REVIEW_ROUTE: &str = "/api/runs/00000000-0000-0000-0000-000000000000/reviews";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const MP4: &[u8] = b"\0\0\0\x10ftypisom\0\0\0\0";
const WRITE_HEADERS: [(&str, &str); 4] = [
    ("host", "127.0.0.1:5173"),
    ("origin", "http://localhost:5173"),
    ("x-requested-with", "ai-test-platform"),
    ("content-type", "application/json"),
];

fn config() -> Config {
    Config {
        node_token: TOKEN.into(),
        hello_timeout: Duration::from_secs(1),
        heartbeat_s: 1,
        lost_grace: Duration::from_secs(120),
    }
}

fn lazy_state() -> AppState {
    AppState(Arc::new(Inner {
        cfg: config(),
        pool: PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1/unused_test_db")
            .unwrap(),
        accounts: None,
        password_auth: Default::default(),
        conns: tokio::sync::Mutex::new(HashMap::new()),
        roles: Default::default(),
        apps: Default::default(),
        admin_asks: Default::default(),
        group_turns: Default::default(),
        openai: std::sync::RwLock::new(crate::openai::OpenAiSettings::configured()),
        feishu_file: std::sync::RwLock::new(crate::feishu::config_file()),
    }))
}

/// 审核口令已取消，保留这个函数只是让现有测试的调用不用改。
fn with_token(state: AppState, _token: Option<&str>) -> AppState {
    state
}

fn review_headers(token: &str) -> Vec<(&str, &str)> {
    let mut headers = WRITE_HEADERS.to_vec();
    headers.push(("x-review-token", token));
    headers
}

struct TempPaths {
    root: PathBuf,
    paths: Paths,
}

impl TempPaths {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("platform-api-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let paths = Paths {
            models: root.join("models.json"),
            data: root.join("data"),
        };
        Self { root, paths }
    }

    fn with_config() -> Self {
        let temp = Self::new();
        std::fs::write(&temp.paths.models, MODELS).unwrap();
        temp
    }

    fn app(&self, state: AppState) -> Router {
        app_with_paths(state, self.paths.clone(), false)
    }
}

impl Drop for TempPaths {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
) -> (StatusCode, HeaderMap, Bytes) {
    let mut request = HttpRequest::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = call_http(
        app.clone().into_service::<Body>(),
        request.body(body.into()).unwrap(),
    )
    .await;
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, files::MAX_SIZE).await.unwrap(),
    )
}

async fn call_http<S>(mut service: S, request: HttpRequest<Body>) -> Response
where
    S: ServiceExt<HttpRequest<Body>, Response = Response, Error = Infallible>,
{
    service.call(request).await.unwrap()
}

fn text(body: &Bytes) -> &str {
    std::str::from_utf8(body).unwrap()
}

fn json_body(body: &Bytes) -> Value {
    serde_json::from_slice(body).unwrap()
}

fn payload(node: Uuid, codes: &[&str]) -> Value {
    json!({
        "project": "hafa",
        "node_id": node,
        "case_codes": codes,
        "executor": {"model": "测试执行模型", "effort": "max", "source": "claude_cli"},
        "judge": {"model": "测试判定模型", "source": "codex_exec"},
    })
}

async fn browser_post(app: &Router, path: &str, body: Value) -> (StatusCode, HeaderMap, Bytes) {
    request(
        app,
        Method::POST,
        path,
        &{
            let mut headers = review_headers(REVIEW_TOKEN);
            headers.push(("x-user-name", USER_NAME));
            headers
        },
        body.to_string(),
    )
    .await
}

async fn rejected(headers: &[(&str, &str)]) {
    let temp = TempPaths::new();
    let app = temp.app(with_token(lazy_state(), Some(REVIEW_TOKEN)));
    let mut headers = headers.to_vec();
    headers.push(("x-review-token", REVIEW_TOKEN));
    for path in [
        "/api/tasks",
        "/api/runs/00000000-0000-0000-0000-000000000000/cancel",
    ] {
        let (status, _, body) = request(&app, Method::POST, path, &headers, "{}").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.is_empty());
    }
}

#[tokio::test]
async fn 写接口拒绝非回环_host_防_dns_重绑定() {
    for host in [
        "rebind.invalid:5173",
        "127.0.0.1.rebind.invalid",
        "localhost.",
        "127.1",
        "localhost@rebind.invalid",
        "rebind.invalid@localhost",
    ] {
        let mut headers = WRITE_HEADERS;
        headers[0].1 = host;
        rejected(&headers).await;
    }
    rejected(&WRITE_HEADERS[1..]).await;
}

#[tokio::test]
async fn 写接口拒绝非回环或非法_origin() {
    for origin in [
        "https://other.invalid",
        "null",
        "http://localhost@other.invalid",
        "http://localhost/path",
        "http://localhost, http://other.invalid",
    ] {
        let mut headers = WRITE_HEADERS;
        headers[1].1 = origin;
        rejected(&headers).await;
    }
    let mut duplicates = WRITE_HEADERS.to_vec();
    duplicates.push(("origin", "http://other.invalid"));
    rejected(&duplicates).await;
}

#[tokio::test]
async fn 写接口要求专用请求头() {
    rejected(&[WRITE_HEADERS[0], WRITE_HEADERS[1], WRITE_HEADERS[3]]).await;
    let mut headers = WRITE_HEADERS;
    headers[2].1 = "XMLHttpRequest";
    rejected(&headers).await;
}

#[tokio::test]
async fn 写接口要求application_json() {
    rejected(&WRITE_HEADERS[..3]).await;
    for mime in [
        "text/plain",
        "application/x-www-form-urlencoded",
        "application/json-other",
    ] {
        let mut headers = WRITE_HEADERS;
        headers[3].1 = mime;
        rejected(&headers).await;
    }
}

#[tokio::test]
async fn 回环写请求通过且_get_不受同一规则限制() {
    let temp = TempPaths::with_config();
    let app = temp.app(with_token(lazy_state(), Some(REVIEW_TOKEN)));
    // 坏 JSON 被业务处理器拒绝，说明这些合法的写请求已通过中间件。
    for (host, origin) in [
        ("127.0.0.1", None),
        ("LOCALHOST:5173", Some("http://127.0.0.1:8080")),
        ("[::1]:65535", Some("https://[::1]")),
    ] {
        let mut headers = vec![("host", host), WRITE_HEADERS[2], WRITE_HEADERS[3]];
        if let Some(origin) = origin {
            headers.push(("origin", origin));
        }
        headers.push(("x-review-token", REVIEW_TOKEN));
        let (status, _, body) = request(&app, Method::POST, "/api/tasks", &headers, "{").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(text(&body).contains("任务参数格式无效"));
    }
    let (status, _, _) = request(
        &app,
        Method::GET,
        "/api/models",
        &[
            ("host", "external.invalid"),
            ("origin", "http://external.invalid"),
        ],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn 正确口令下局域网创建和取消保留原有参数错误码() {
    let temp = TempPaths::new();
    let state = with_token(lazy_state(), Some(REVIEW_TOKEN));
    let app = app_with_paths(state, temp.paths.clone(), true);
    let mut headers = review_headers(REVIEW_TOKEN);
    headers[0].1 = "192.168.1.10:5173";
    headers[1].1 = "http://192.168.1.10:5173";

    let (status, _, body) = request(&app, Method::POST, CREATE_ROUTE, &headers, "{").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&body).contains("任务参数格式无效"));
    let (status, _, body) = request(&app, Method::POST, BAD_CANCEL_ROUTE, &headers, "{}").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(text(&body), "没有这个 run");
}

#[tokio::test]
async fn models_缺失时返回500和中文说明() {
    let temp = TempPaths::new();
    let app = temp.app(lazy_state());
    let (status, _, body) = request(&app, Method::GET, "/api/models", &[], "").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(text(&body).contains("模型配置文件不存在"));
}

#[tokio::test]
async fn models_原样返回每次重读并拒绝坏配置() {
    let temp = TempPaths::with_config();
    let app = temp.app(lazy_state());
    let (status, headers, body) = request(&app, Method::GET, "/api/models", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
    assert_eq!(text(&body), MODELS);
    let changed = MODELS.replace("测试判定模型", "新判定模型");
    std::fs::write(&temp.paths.models, &changed).unwrap();
    let (_, _, body) = request(&app, Method::GET, "/api/models", &[], "").await;
    assert_eq!(text(&body), changed);
    // 坏配置：不是 JSON、缺 roles、没有判定员岗位、重复 id、还没有运行器的来源（deepseek）、默认值不在列表里
    let no_judge = r#"{"roles":[{"id":"e","slot":"executor","name":"x","source":"codex_exec","default":{"model":"m","effort":"high"},"models":[{"model":"m","efforts":["high"]}]}]}"#;
    let dup = MODELS.replace("judge-agy", "judge-claude");
    let deepseek = MODELS.replace("\"source\":\"agy\"", "\"source\":\"deepseek\"");
    let bad_default = MODELS.replace("\"model\":\"测试Gemini模型\",\"effort\":null", "\"model\":\"不存在\",\"effort\":null");
    for broken in ["{", "{}", no_judge, dup.as_str(), deepseek.as_str(), bad_default.as_str()] {
        std::fs::write(&temp.paths.models, broken).unwrap();
        let (status, _, body) = request(&app, Method::GET, "/api/models", &[], "").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(text(&body).contains("模型配置文件格式"));
    }
}

#[tokio::test]
async fn 创建任务拒绝未配置的模型和强度() {
    let temp = TempPaths::with_config();
    let app = temp.app(with_token(lazy_state(), Some(REVIEW_TOKEN)));
    let good = payload(Uuid::new_v4(), &["TC-04"]);
    for (role, field, value, message) in [
        ("executor", "model", "未配置", "执行员模型"),
        ("executor", "effort", "low", "推理强度"),
        ("judge", "model", "未配置", "判定员模型"),
    ] {
        let mut body = good.clone();
        body[role][field] = json!(value);
        let (status, _, bytes) = browser_post(&app, "/api/tasks", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(text(&bytes).contains(message));
    }
}

#[tokio::test]
async fn 创建任务按角色选来源_不写角色用岗位第一个() {
    let temp = TempPaths::with_config();
    let app = temp.app(with_token(lazy_state(), Some(REVIEW_TOKEN)));
    let good = payload(Uuid::new_v4(), &["TC-04"]);
    // 选了 Gemini 角色但模型是 Claude 角色的：该角色下没有这个模型
    let mut body = good.clone();
    body["judge"]["role"] = json!("judge-agy");
    let (status, _, bytes) = browser_post(&app, "/api/tasks", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("判定员模型"));
    // 不存在的角色
    let mut body = good.clone();
    body["judge"]["role"] = json!("judge-nope");
    let (status, _, bytes) = browser_post(&app, "/api/tasks", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("判定员角色"));
    // 没有档位的模型不能带强度
    let mut body = good;
    body["judge"]["role"] = json!("judge-agy");
    body["judge"]["model"] = json!("测试Gemini模型");
    let (status, _, _) = browser_post(&app, "/api/tasks", body).await;
    assert_ne!(status, StatusCode::BAD_REQUEST, "角色和模型匹配时校验应通过（后面的节点属主校验另有结果）");
}

// ---------------------------------------------------------------- 节点角色配置

fn report_role(id: &str, slot: protocol::RoleSlot, source: ModelSource, model: &str, efforts: &[&str], default_effort: Option<&str>, status: protocol::CheckStatus) -> protocol::RoleReport {
    protocol::RoleReport {
        config: RoleConfig {
            id: id.into(),
            slot,
            name: format!("角色-{id}"),
            source,
            default: protocol::RoleDefault { model: model.into(), effort: default_effort.map(str::to_owned) },
            models: vec![protocol::RoleModelOption { model: model.into(), efforts: efforts.iter().map(|e| e.to_string()).collect() }],
        },
        key_configured: false,
        check: protocol::RoleCheck { status, detail: None, checked_at: None },
    }
}

fn user_headers(token: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![("x-user-name", token)]
}

fn set_roles_body(roles: Value) -> String {
    json!({ "roles": roles }).to_string()
}

fn role_json(id: &str, slot: &str, source: &str, model: &str) -> Value {
    json!({"id": id, "slot": slot, "name": id, "source": source, "default": {"model": model, "effort": null}, "models": [{"model": model, "efforts": []}]})
}

#[tokio::test]
async fn 角色接口_查看公开_修改和检测只能是节点主人() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    // 查看是公开的：不填名字也能看，只是不知道「是不是你的」
    let (status, _, bytes) = request(&world.app, Method::GET, &path, &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&bytes)["mine"].is_null());
    // 填了名字：是主人 mine=true；别人 mine=false；没登记的名字 mine=false 并说明原因
    sqlx::query("insert into users (name) values ('other-user')").execute(world.state.pool()).await.unwrap();
    let mine = |name: &'static str| {
        let (app, path) = (world.app.clone(), path.clone());
        async move { json_body(&request(&app, Method::GET, &path, &user_headers(name), "").await.2) }
    };
    assert_eq!(mine(USER_NAME).await["mine"], true);
    assert_eq!(mine("other-user").await["mine"], false);
    let unknown = mine("nobody").await;
    assert_eq!(unknown["mine"], false);
    assert!(unknown["name_problem"].as_str().unwrap().contains("还没有登记"), "{unknown}");
    // 不存在的节点 404
    assert_eq!(request(&world.app, Method::GET, &format!("/api/nodes/{}/roles", Uuid::new_v4()), &[], "").await.0, StatusCode::NOT_FOUND);
    // 修改和检测（花额度）：没填名字 / 名字没登记 401；别人的节点 403；没有属主的节点 403
    let write = |name: Option<&'static str>| {
        let mut h = review_headers(REVIEW_TOKEN);
        if let Some(name) = name {
            h.push(("x-user-name", name));
        }
        let (app, path) = (world.app.clone(), format!("{path}/init-template"));
        async move { request(&app, Method::POST, &path, &h, "{}").await.0 }
    };
    assert_eq!(write(None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(write(Some("nobody")).await, StatusCode::UNAUTHORIZED);
    assert_eq!(write(Some("other-user")).await, StatusCode::FORBIDDEN, "别人的节点：能看，不能改");
    sqlx::query("update nodes set owner_user_id = null where id = $1").bind(world.node).execute(world.state.pool()).await.unwrap();
    assert_eq!(write(Some(USER_NAME)).await, StatusCode::FORBIDDEN, "没有属主的节点谁都不能改");
}

#[tokio::test]
async fn 角色接口_离线不返回角色_保存先校验再转发() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    world.state.set_roles_report_for_test(world.node, protocol::RolesReport { roles: vec![report_role("a", protocol::RoleSlot::Judge, ModelSource::Agy, "m", &[], None, protocol::CheckStatus::Ok)] });
    // 测试里节点没有 WebSocket 连接：离线，不返回上一次的（可能过期的）角色
    let (status, headers, bytes) = request(&world.app, Method::GET, &path, &user_headers(USER_NAME), "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(json_body(&bytes), json!({"online": false, "roles": [], "mine": true, "name_problem": null, "unowned": false}));
    // 保存：无效配置先被拒（400），不会因为节点离线而掩盖
    let post = |body: String| {
        let mut headers = review_headers(REVIEW_TOKEN);
        headers.push(("x-user-name", USER_NAME));
        let (app, path) = (world.app.clone(), path.clone());
        async move {
            request(&app, Method::POST, &path, &headers, body).await
        }
    };
    let exec = role_json("e", "executor", "codex_exec", "m");
    let judge = role_json("j", "judge", "agy", "m");
    for (roles, why) in [
        (json!([exec, role_json("j", "judge", "deepseek", "m")]), "还没有运行器的来源"),
        (json!([exec, role_json("j", "judge", "codex_exec", "m")]), "来源和岗位不匹配"),
        (json!([exec, judge, role_json("j", "judge", "agy", "m")]), "id 重复"),
    ] {
        let (status, _, bytes) = post(set_roles_body(roles)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}：{}", text(&bytes));
    }
    // 配置合法但节点离线：409，如实告知
    let (status, _, bytes) = post(set_roles_body(json!([exec, judge]))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(text(&bytes).contains("节点离线"));
    // 角色可以一个一个配置：只有执行员、只有判定员、清空，保存时都不挡（都走到节点离线这一步）；
    // 两个岗位都要有，是派任务的时候才检查
    for (roles, what) in [(json!([exec]), "只有执行员"), (json!([judge]), "只有判定员"), (json!([]), "清空")] {
        let (status, _, bytes) = post(set_roles_body(roles)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{what}：{}", text(&bytes));
    }
    // 检测：节点上没有这个角色 404；有但离线 409
    let check = |role: &str| {
        let mut h = review_headers(REVIEW_TOKEN);
        h.push(("x-user-name", USER_NAME));
        let (app, p) = (world.app.clone(), format!("{path}/{role}/check"));
        async move { request(&app, Method::POST, &p, &h, "{}").await }
    };
    assert_eq!(check("不存在").await.0, StatusCode::NOT_FOUND);
    assert_eq!(check("a").await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn 创建任务用节点上报的角色_没检测通过或没配置都拒绝() {
    let world = World::new().await;
    let exec = |status| report_role("exec", protocol::RoleSlot::Executor, ModelSource::CodexExec, "测试执行模型", &["high", "max"], Some("max"), status);
    let judge = |id: &str, source, status| report_role(id, protocol::RoleSlot::Judge, source, "测试判定模型", &[], None, status);
    let post = |body: Value| browser_post(&world.app, "/api/tasks", body);
    // 节点上报了空列表：提示去配置
    world.state.set_roles_report_for_test(world.node, protocol::RolesReport { roles: vec![] });
    let (status, _, bytes) = post(payload(world.node, &["TC-04"])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("还没有配置角色"));
    // 角色存在但没检测通过：拒绝，并说明是哪个角色
    world.state.set_roles_report_for_test(world.node, protocol::RolesReport { roles: vec![exec(protocol::CheckStatus::Ok), judge("judge-agy", ModelSource::Agy, protocol::CheckStatus::Failed)] });
    let mut body = payload(world.node, &["TC-04"]);
    body["judge"]["role"] = json!("judge-agy");
    let (status, _, bytes) = post(body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("还没有检测通过") && text(&bytes).contains("角色-judge-agy"), "{}", text(&bytes));
    // 全部通过：用所选角色的来源建任务（来源由服务端按角色定，不信请求里带的）
    // 节点的命令行能力里要有 agy，否则创建任务本身会拒绝（这是原有的另一道校验）
    sqlx::query("update nodes set caps = $2 where id = $1").bind(world.node)
        .bind(json!({"model_sources": [{"source": "claude_cli"}, {"source": "codex_exec"}, {"source": "agy"}]}))
        .execute(world.state.pool()).await.unwrap();
    world.state.set_roles_report_for_test(world.node, protocol::RolesReport { roles: vec![exec(protocol::CheckStatus::Ok), judge("judge-agy", ModelSource::Agy, protocol::CheckStatus::Ok)] });
    let mut body = payload(world.node, &["TC-04"]);
    body["judge"]["role"] = json!("judge-agy");
    let (status, _, bytes) = post(body).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let task = json_body(&bytes)["task_id"].clone();
    let (_, _, detail) = request(&world.app, Method::GET, &format!("/api/tasks/{}", task.as_str().unwrap()), &[], "").await;
    assert_eq!(json_body(&detail)["judge"]["source"], "agy");
    // 别人拿自己的令牌往这个节点发任务：403，不泄露角色情况
    sqlx::query("insert into users (name) values ('another-person')").execute(world.state.pool()).await.unwrap();
    let mut headers = review_headers(REVIEW_TOKEN);
    headers.push(("x-user-name", "another-person"));
    let (status, _, _) = request(&world.app, Method::POST, "/api/tasks", &headers, payload(world.node, &["TC-04"]).to_string()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------- 模块与用例生成请求

fn casegen_body(node: Uuid, module: &str) -> Value {
    use base64::Engine as _;
    json!({
        "module": module,
        "doc": "# 需求\n用户可以进入语聊房。账号 {{account.username}}。",
        "ui_links": ["https://example.com/design/1"],
        "screenshots": [{"data_b64": base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nxxxx")}],
        "node_id": node,
    })
}

#[tokio::test]
async fn 模块和生成请求_必填校验_去重_只能用自己的节点() {
    let world = World::new().await;
    let path = "/api/projects/hafa/casegen-requests";
    // 必填缺项：400，并说明缺什么
    for (key, value, expect) in [
        ("module", json!(""), "模块必填"),
        ("doc", json!(""), "需求文档必填"),
        ("screenshots", json!([]), "UI 区域截图必填"),
        ("ui_links", json!(["javascript:alert(1)"]), "http"),
        ("doc", json!("密码：hunter2"), "明文密码"),
    ] {
        let mut body = casegen_body(world.node, "语聊房");
        body[key] = value;
        let (status, _, bytes) = browser_post(&world.app, path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}");
        assert!(text(&bytes).contains(expect), "{key}：{}", text(&bytes));
        assert!(!text(&bytes).contains("hunter2"), "错误里不能回显密码");
    }
    // 项目不存在：404；别人的令牌往这个节点发：403
    let (status, _, _) = browser_post(&world.app, "/api/projects/不存在的项目/casegen-requests", casegen_body(world.node, "m")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    sqlx::query("insert into users (name) values ('casegen-other')").execute(world.state.pool()).await.unwrap();
    let mut headers = review_headers(REVIEW_TOKEN);
    headers.push(("x-user-name", "casegen-other"));
    let (status, _, _) = request(&world.app, Method::POST, path, &headers, casegen_body(world.node, "语聊房").to_string()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // 成功：201；同模块同节点再提交：409
    let (status, _, bytes) = browser_post(&world.app, path, casegen_body(world.node, "语聊房")).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let created = json_body(&bytes);
    let (status, _, bytes) = browser_post(&world.app, path, casegen_body(world.node, "语聊房")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{}", text(&bytes));
    // 另一个模块用同一份文档：项目级文档只存一份
    let (status, _, bytes) = browser_post(&world.app, path, casegen_body(world.node, "个人主页")).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(json_body(&bytes)["doc_id"], created["doc_id"]);
    let docs: i64 = sqlx::query_scalar("select count(*) from project_docs").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(docs, 1);
    // 详情：截图数、链接、状态
    let id = created["request_id"].as_str().unwrap();
    let (status, _, bytes) = request(&world.app, Method::GET, &format!("/api/casegen-requests/{id}"), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let detail = json_body(&bytes);
    assert_eq!((detail["status"].as_str(), detail["screenshot_count"].as_i64(), detail["module"].as_str()), (Some("queued"), Some(1), Some("语聊房")));
    assert_eq!(detail["ui_links"], json!(["https://example.com/design/1"]));
    // 模块列表带最近一次请求；老用例不属于任何模块
    let (status, _, bytes) = request(&world.app, Method::GET, "/api/projects/hafa/modules", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let modules = json_body(&bytes);
    assert_eq!(modules.as_array().unwrap().len(), 2);
    assert_eq!(modules[0]["latest_request"]["status"], "queued");
    assert_eq!(modules[0]["case_count"], 0);
    // 单独建模块：幂等；名字不合法 400
    let (status, _, _) = browser_post(&world.app, "/api/projects/hafa/modules", json!({"name": "  "})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = browser_post(&world.app, "/api/projects/hafa/modules", json!({"name": "语聊房"})).await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/projects/hafa/modules", &[], "").await;
    assert_eq!(json_body(&bytes).as_array().unwrap().len(), 2, "重复建同名模块不能多出一个");
}

#[tokio::test]
async fn 测试用例岗位只允许能看图的来源() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    let post = |roles: Value| {
        let mut headers = review_headers(REVIEW_TOKEN);
        headers.push(("x-user-name", USER_NAME));
        let (app, path) = (world.app.clone(), path.clone());
        async move { request(&app, Method::POST, &path, &headers, set_roles_body(roles)).await }
    };
    let base = vec![role_json("e", "executor", "codex_exec", "m"), role_json("j", "judge", "agy", "m")];
    let with = |extra: Value| { let mut v = base.clone(); v.push(extra); json!(v) };
    // agy 的图片输入还没验证：不能当测试用例角色；deepseek 没有运行器
    for source in ["agy", "deepseek"] {
        let (status, _, bytes) = post(with(role_json("w", "case_writer", source, "m"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{source}：{}", text(&bytes));
    }
    // Claude、Codex 能当：校验通过，只是测试里节点离线所以 409
    for source in ["claude_cli", "codex_exec"] {
        let (status, _, bytes) = post(with(role_json("w", "case_writer", source, "m"))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{source}：{}", text(&bytes));
    }
    // 测试用例岗位可以不配（不是必需岗位）
    let (status, _, _) = post(json!(base)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn 保存角色报错要指出是哪个角色_哪条规则() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    let post = |roles: Value| {
        let mut headers = review_headers(REVIEW_TOKEN);
        headers.push(("x-user-name", USER_NAME));
        let (app, path) = (world.app.clone(), path.clone());
        async move { request(&app, Method::POST, &path, &headers, set_roles_body(roles)).await }
    };
    let base = vec![role_json("e", "executor", "codex_exec", "m"), role_json("j", "judge", "claude_cli", "m")];
    // 节点上已有一个 UI 走查角色用了 Gemini：整组保存都会失败，报错必须点出这个角色和原因，不能只说「配置无效」
    let mut roles = base.clone();
    roles.push(role_json("u", "ui_review", "agy", "m"));
    let (status, _, bytes) = post(json!(roles)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body = text(&bytes);
    assert!(body.contains("UI 走查") && body.contains("Gemini") && body.contains("图片输入还没验证"), "{body}");
    // id 重复：点出是哪个 id
    let mut dup = base.clone();
    dup.push(role_json("e", "case_writer", "claude_cli", "m"));
    let (status, _, bytes) = post(json!(dup)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("角色 id「e」重复"), "{}", text(&bytes));
}

#[tokio::test]
async fn 执行员岗位允许_codex_和_gemini_不允许_claude() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    let post = |roles: Value| {
        let mut headers = review_headers(REVIEW_TOKEN);
        headers.push(("x-user-name", USER_NAME));
        let (app, path) = (world.app.clone(), path.clone());
        async move { request(&app, Method::POST, &path, &headers, set_roles_body(roles)).await }
    };
    // Codex、Gemini（agy）能当执行员：校验通过，测试里节点离线所以 409
    for source in ["codex_exec", "agy"] {
        let (status, _, bytes) = post(json!([role_json("e", "executor", source, "m"), role_json("j", "judge", "claude_cli", "m")])).await;
        assert_eq!(status, StatusCode::CONFLICT, "{source}：{}", text(&bytes));
    }
    // Claude 不能当执行员（它没有接设备工具）；deepseek 没有运行器
    for source in ["claude_cli", "deepseek"] {
        let (status, _, bytes) = post(json!([role_json("e", "executor", source, "m"), role_json("j", "judge", "agy", "m")])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{source}：{}", text(&bytes));
    }
}

#[tokio::test]
async fn 节点领取生成请求并回报_用例入库为草稿且不能执行() {
    let world = World::new().await;
    let node_headers = |node: Uuid| vec![("authorization", format!("Bearer {TOKEN}")), ("x-node-id", node.to_string())];
    let send = |method: Method, path: String, node: Uuid, body: String| {
        let (app, headers) = (world.app.clone(), node_headers(node));
        async move {
            let mut borrowed: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
            borrowed.push(("content-type", "application/json"));
            request(&app, method, &path, &borrowed, body).await
        }
    };
    let (status, _, bytes) = browser_post(&world.app, "/api/projects/hafa/casegen-requests", casegen_body(world.node, "语聊房")).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let id = json_body(&bytes)["request_id"].as_str().unwrap().to_string();
    // 别的节点领不到这个请求；自己的节点领到：带文档、链接、截图
    let other = Uuid::new_v4();
    sqlx::query("insert into nodes (id, caps, online) values ($1,'{}',true)").bind(other).execute(world.state.pool()).await.unwrap();
    let (status, _, _) = send(Method::PUT, "/api/node/casegen-requests/claim".into(), other, String::new()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, bytes) = send(Method::PUT, "/api/node/casegen-requests/claim".into(), world.node, String::new()).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    let claimed = json_body(&bytes);
    assert_eq!((claimed["id"].as_str(), claimed["module"].as_str(), claimed["project"].as_str()), (Some(id.as_str()), Some("语聊房"), Some("hafa")));
    assert!(claimed["doc"].as_str().unwrap().contains("语聊房"));
    assert_eq!(claimed["screenshots"].as_array().unwrap().len(), 1);
    assert_eq!(claimed["screenshots"][0]["content_type"], "image/png");
    // 已被领走：再领是空的；别的节点不能回报
    let (status, _, _) = send(Method::PUT, "/api/node/casegen-requests/claim".into(), world.node, String::new()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let good = "id: G1\ntitle: 进入语聊房\nlevel: 简单流程\nplatform: [android]\nsteps:\n  - 点击语聊房入口\nexpected:\n  - 出现语聊房页面\n";
    let body = |ok: bool, text: &str| json!({"ok": ok, "detail": "测试", "cases_text": text}).to_string();
    let result = format!("/api/casegen-requests/{id}/result");
    let (status, _, _) = send(Method::PUT, result.clone(), other, body(true, good)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // 格式不合格：整批不入库，请求转失败并说明
    let (status, _, bytes) = send(Method::PUT, result.clone(), world.node, body(true, "id: G1\ntitle: 没步骤\nexpected:\n  - x\n")).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    assert_eq!(json_body(&bytes)["status"], "failed");
    let n: i64 = sqlx::query_scalar("select count(*) from test_cases where origin = 'generated'").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(n, 0, "不合格的整批不能入库");
    // 失败后可以重新提交（失败的请求不再占着「同模块只能一个」）并成功
    let (status, _, bytes) = browser_post(&world.app, "/api/projects/hafa/casegen-requests", casegen_body(world.node, "语聊房")).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let id2 = json_body(&bytes)["request_id"].as_str().unwrap().to_string();
    let (status, _, _) = send(Method::PUT, "/api/node/casegen-requests/claim".into(), world.node, String::new()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, bytes) = send(Method::PUT, format!("/api/casegen-requests/{id2}/result"), world.node, body(true, good)).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    let done = json_body(&bytes);
    assert_eq!(done["status"], "finished");
    let code = done["codes"][0].as_str().unwrap().to_string();
    assert!(code.starts_with("GEN-"), "{code}");
    let row: (String, String, String, bool) = sqlx::query_as("select origin, review_status, status, module_id is not null from test_cases where code = $1").bind(&code).fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(row, ("generated".into(), "draft".into(), "active".into(), true));
    // 草稿不能执行：创建任务被拒并说明原因；老用例不受影响
    let (status, _, bytes) = browser_post(&world.app, "/api/tasks", payload(world.node, &[&code])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("还没有通过复核和人工确认"), "{}", text(&bytes));
    let (status, _, _) = browser_post(&world.app, "/api/tasks", payload(world.node, &["TC-04"])).await;
    assert_eq!(status, StatusCode::CREATED);
    // 模块列表能看到草稿数量
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/projects/hafa/modules", &[], "").await;
    assert_eq!(json_body(&bytes)[0]["case_count"], 1);
    assert_eq!(json_body(&bytes)[0]["approved_count"], 0);
}

#[tokio::test]
async fn 生成请求按节点上报的测试用例角色校验() {
    let world = World::new().await;
    let path = "/api/projects/hafa/casegen-requests";
    let writer = |id: &str, status| report_role(id, protocol::RoleSlot::CaseWriter, ModelSource::ClaudeCli, "m", &[], None, status);
    // 节点上报了角色但没有测试用例角色：拒绝并提示去配置
    world.state.set_roles_report_for_test(world.node, protocol::RolesReport { roles: vec![report_role("e", protocol::RoleSlot::Executor, ModelSource::CodexExec, "m", &["high"], Some("high"), protocol::CheckStatus::Ok)] });
    let (status, _, bytes) = browser_post(&world.app, path, casegen_body(world.node, "语聊房")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("还没有配置「测试用例」角色"), "{}", text(&bytes));
    // 有但没检测通过：拒绝；指定了没检测通过的角色：拒绝并说明是哪个，不退回别的
    world.state.set_roles_report_for_test(world.node, protocol::RolesReport { roles: vec![writer("w-bad", protocol::CheckStatus::Failed), writer("w-ok", protocol::CheckStatus::Ok)] });
    let mut body = casegen_body(world.node, "语聊房");
    body["writer_role"] = json!("w-bad");
    let (status, _, bytes) = browser_post(&world.app, path, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("还没有检测通过") && text(&bytes).contains("角色-w-bad"), "{}", text(&bytes));
    let mut body = casegen_body(world.node, "语聊房");
    body["writer_role"] = json!("不存在");
    assert_eq!(browser_post(&world.app, path, body).await.0, StatusCode::BAD_REQUEST);
    // 不指定：用第一个检测通过的，并记在请求里
    let (status, _, bytes) = browser_post(&world.app, path, casegen_body(world.node, "语聊房")).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let id: Uuid = json_body(&bytes)["request_id"].as_str().unwrap().parse().unwrap();
    let stored: Option<String> = sqlx::query_scalar("select writer_role from casegen_requests where id = $1").bind(id).fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(stored.as_deref(), Some("w-ok"));
}

/// 建一个模块并让节点生成两条草稿用例，返回（模块 id、请求 id、两条用例编号）。
async fn generated_module(world: &World, module: &str) -> (Uuid, Uuid, Vec<String>) {
    let node_headers = vec![("authorization", format!("Bearer {TOKEN}")), ("x-node-id", world.node.to_string()), ("content-type", "application/json".to_string())];
    let send = |method: Method, path: String, body: String| {
        let (app, headers) = (world.app.clone(), node_headers.clone());
        async move {
            let borrowed: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
            request(&app, method, &path, &borrowed, body).await
        }
    };
    let (status, _, bytes) = browser_post(&world.app, "/api/projects/hafa/casegen-requests", casegen_body(world.node, module)).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let created = json_body(&bytes);
    let request_id: Uuid = created["request_id"].as_str().unwrap().parse().unwrap();
    let module_id: Uuid = created["module_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(send(Method::PUT, "/api/node/casegen-requests/claim".into(), String::new()).await.0, StatusCode::OK);
    let two = "id: G1\ntitle: 进入语聊房\nsteps:\n  - 点击入口\nexpected:\n  - 出现语聊房\n---\nid: G2\ntitle: 退出语聊房\nsteps:\n  - 点击退出\nexpected:\n  - 回到首页\n";
    let (status, _, bytes) = send(Method::PUT, format!("/api/casegen-requests/{request_id}/result"), json!({"ok": true, "detail": "", "cases_text": two}).to_string()).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    let done = json_body(&bytes);
    // 回报成功时把用例摘要给节点，评审员据此复核
    assert_eq!(done["cases"].as_array().unwrap().len(), 2);
    assert_eq!(done["cases"][0]["expected"], json!(["出现语聊房"]));
    let codes = done["codes"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect();
    (module_id, request_id, codes)
}

fn node_put(world: &World, node: Uuid, path: String, body: Value) -> impl std::future::Future<Output = (StatusCode, HeaderMap, Bytes)> {
    let app = world.app.clone();
    async move {
        let headers = [("authorization", format!("Bearer {TOKEN}")), ("x-node-id", node.to_string()), ("content-type", "application/json".to_string())];
        let borrowed: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        request(&app, Method::PUT, &path, &borrowed, body.to_string()).await
    }
}

async fn status_of_case(world: &World, code: &str) -> (String, String) {
    sqlx::query_as("select review_status, review_note from test_cases where code = $1").bind(code).fetch_one(world.state.pool()).await.unwrap()
}

const GOOD_YAML: &str = "id: G\ntitle: 进入语聊房\nsteps:\n  - 点击入口\nexpected:\n  - 出现语聊房\n";

#[tokio::test]
async fn 逐条生成_一条一条入库_失败保留已有的_继续只生成没生成的() {
    let world = World::new().await;
    let (status, _, bytes) = browser_post(&world.app, "/api/projects/hafa/casegen-requests", casegen_body(world.node, "语聊房")).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let request_id: Uuid = json_body(&bytes)["request_id"].as_str().unwrap().parse().unwrap();
    let put = |path: String, body: Value| node_put(&world, world.node, path, body);
    let claim = || async { put("/api/node/casegen-requests/claim".into(), json!({})).await };
    let (status, _, bytes) = claim().await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&bytes)["outline"].is_null(), "第一次领到时还没有大纲");

    // 大纲：越界的截图编号被丢掉；同一请求只能有一份大纲；没大纲时不能提交用例
    let no_outline = put(format!("/api/casegen-requests/{request_id}/cases/1"), json!({"text": GOOD_YAML})).await.0;
    assert_eq!(no_outline, StatusCode::CONFLICT);
    let outline = json!({"items": [{"title": "进入语聊房", "scope": "入口", "shots": [1, 99]}, {"title": "退出语聊房"}, {"title": "房间设置"}]});
    let (status, _, bytes) = put(format!("/api/casegen-requests/{request_id}/outline"), outline.clone()).await;
    assert_eq!((status, json_body(&bytes)["total"].clone()), (StatusCode::OK, json!(3)), "{}", text(&bytes));
    assert_eq!(put(format!("/api/casegen-requests/{request_id}/outline"), outline).await.0, StatusCode::CONFLICT);
    let detail = json_body(&request(&world.app, Method::GET, &format!("/api/casegen-requests/{request_id}"), &[], "").await.2);
    assert_eq!((detail["done"].clone(), detail["total"].clone(), detail["outline"][0]["shots"].clone()), (json!(0), json!(3), json!([1])));

    // 第 1 条：提交后立刻在库里（草稿），不用等整批结束；模块列表的进度同步
    let (status, _, bytes) = put(format!("/api/casegen-requests/{request_id}/cases/1"), json!({"text": GOOD_YAML})).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    let saved = json_body(&bytes);
    assert_eq!(saved["saved"], json!(true));
    let code1 = saved["case"]["code"].as_str().unwrap().to_string();
    assert_eq!(status_of_case(&world, &code1).await.0, "draft");
    let modules = json_body(&request(&world.app, Method::GET, "/api/projects/hafa/modules", &[], "").await.2);
    assert_eq!((modules[0]["case_count"].clone(), modules[0]["latest_request"]["done"].clone(), modules[0]["latest_request"]["total"].clone()), (json!(1), json!(1), json!(3)));
    // 同一条不能重复提交
    assert_eq!(put(format!("/api/casegen-requests/{request_id}/cases/1"), json!({"text": GOOD_YAML})).await.0, StatusCode::CONFLICT);
    // 第 2 条不合格：只标这一条失败，不影响别的；不存在的序号 404
    let (status, _, bytes) = put(format!("/api/casegen-requests/{request_id}/cases/2"), json!({"text": "id: x\ntitle: 缺步骤\n"})).await;
    assert_eq!((status, json_body(&bytes)["saved"].clone()), (StatusCode::OK, json!(false)), "{}", text(&bytes));
    assert_eq!(put(format!("/api/casegen-requests/{request_id}/cases/9"), json!({"text": GOOD_YAML})).await.0, StatusCode::NOT_FOUND);

    // 节点报失败（比如超时）：已经生成的 1 条保留，状态是「部分完成」，说明剩下的没生成
    let (status, _, bytes) = put(format!("/api/casegen-requests/{request_id}/result"), json!({"ok": false, "detail": "codex exec 超时（总时限 600 秒）"})).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    let done = json_body(&bytes);
    assert_eq!(done["status"], json!("partial"));
    assert!(done["detail"].as_str().unwrap().contains("已生成 1/3 条") && done["detail"].as_str().unwrap().contains("超时"), "{done}");
    assert_eq!(status_of_case(&world, &code1).await.0, "draft", "失败不能丢已经生成的");
    // 部分完成的请求也能复核已生成的那条
    let (status, _, _) = put(format!("/api/casegen-requests/{request_id}/review"), json!({"ok": true, "detail": "ok", "reviews": [{"code": code1, "verdict": "ok", "reason": "对得上"}]})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_of_case(&world, &code1).await.0, "reviewed_ok");

    // 继续生成：只有发起人能点；没通过校验的那条改回待生成，已生成的不动
    sqlx::query("insert into users (name) values ('unrelated')").execute(world.state.pool()).await.unwrap();
    let resume_as = |name: &'static str| {
        let mut h = review_headers(REVIEW_TOKEN);
        h.push(("x-user-name", name));
        let (app, path) = (world.app.clone(), format!("/api/casegen-requests/{request_id}/resume"));
        async move { request(&app, Method::POST, &path, &h, "{}".to_string()).await.0 }
    };
    assert_eq!(resume_as("unrelated").await, StatusCode::FORBIDDEN);
    assert_eq!(resume_as(USER_NAME).await, StatusCode::NO_CONTENT);
    assert_eq!(resume_as(USER_NAME).await, StatusCode::CONFLICT, "已经重新排队，不能连点");
    let (status, _, bytes) = claim().await;
    assert_eq!(status, StatusCode::OK);
    let statuses: Vec<String> = json_body(&bytes)["outline"].as_array().unwrap().iter().map(|i| i["status"].as_str().unwrap().to_string()).collect();
    assert_eq!(statuses, ["done", "pending", "pending"], "已生成的保持 done，不会再生成");
    for no in [2, 3] {
        let (status, _, bytes) = put(format!("/api/casegen-requests/{request_id}/cases/{no}"), json!({"text": GOOD_YAML})).await;
        assert_eq!((status, json_body(&bytes)["saved"].clone()), (StatusCode::OK, json!(true)), "{}", text(&bytes));
    }
    let (_, _, bytes) = put(format!("/api/casegen-requests/{request_id}/result"), json!({"ok": true, "detail": ""})).await;
    assert_eq!(json_body(&bytes)["status"], json!("finished"));
    let total: i64 = sqlx::query_scalar("select count(*) from test_cases where origin = 'generated'").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(total, 3, "三条用例各一条，没有重复生成");
    assert_eq!(resume_as(USER_NAME).await, StatusCode::CONFLICT, "全部生成完了不能再继续");
}

#[tokio::test]
async fn 逐条生成_步骤过多_超过建议线只提醒_超过上限当没通过校验() {
    let world = World::new().await;
    let (_, _, bytes) = browser_post(&world.app, "/api/projects/hafa/casegen-requests", casegen_body(world.node, "语聊房")).await;
    let request_id: Uuid = json_body(&bytes)["request_id"].as_str().unwrap().parse().unwrap();
    let put = |path: String, body: Value| node_put(&world, world.node, path, body);
    put("/api/node/casegen-requests/claim".into(), json!({})).await;
    put(format!("/api/casegen-requests/{request_id}/outline"), json!({"items": [{"title": "一"}, {"title": "二"}, {"title": "三"}]})).await;
    let with_steps = |n: usize| {
        let steps: String = (1..=n).map(|i| format!("  - 点击第 {i} 个按钮\n")).collect();
        format!("id: G1\ntitle: 步骤很多\nlevel: 简单流程\nplatform: [android]\nsteps:\n{steps}expected:\n  - 出现页面\n")
    };
    // 25 步：不提醒；26 步：入库但备注里提醒拆分；41 步：当没通过校验
    let (_, _, bytes) = put(format!("/api/casegen-requests/{request_id}/cases/1"), json!({"text": with_steps(25)})).await;
    let code1 = json_body(&bytes)["case"]["code"].as_str().unwrap().to_string();
    let (_, _, bytes) = put(format!("/api/casegen-requests/{request_id}/cases/2"), json!({"text": with_steps(26)})).await;
    let saved = json_body(&bytes);
    assert_eq!(saved["saved"], json!(true), "{saved}");
    let code2 = saved["case"]["code"].as_str().unwrap().to_string();
    let (_, _, bytes) = put(format!("/api/casegen-requests/{request_id}/cases/3"), json!({"text": with_steps(41)})).await;
    let rejected = json_body(&bytes);
    assert_eq!(rejected["saved"], json!(false), "{rejected}");
    assert!(rejected["reason"].as_str().unwrap().contains("步骤太多"), "{rejected}");
    let note = |code: String| {
        let pool = world.state.pool().clone();
        async move { sqlx::query_scalar::<_, String>("select note from test_cases where code = $1").bind(code).fetch_one(&pool).await.unwrap() }
    };
    assert_eq!(note(code1).await, "");
    assert!(note(code2).await.contains("步骤过多（26 步）"));
}

#[tokio::test]
async fn 逐条生成_一条都没生成就失败_卡住超时按进度算() {
    let world = World::new().await;
    let (_, _, bytes) = browser_post(&world.app, "/api/projects/hafa/casegen-requests", casegen_body(world.node, "语聊房")).await;
    let request_id: Uuid = json_body(&bytes)["request_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(node_put(&world, world.node, "/api/node/casegen-requests/claim".into(), json!({})).await.0, StatusCode::OK);
    // 出大纲就失败：一条都没生成，状态是 failed
    let (_, _, bytes) = node_put(&world, world.node, format!("/api/casegen-requests/{request_id}/result"), json!({"ok": false, "detail": "codex exec 超时"})).await;
    assert_eq!(json_body(&bytes)["status"], json!("failed"));
    // 失败的也能继续（重新出大纲）
    let mut h = review_headers(REVIEW_TOKEN);
    h.push(("x-user-name", USER_NAME));
    let (status, _, _) = request(&world.app, Method::POST, &format!("/api/casegen-requests/{request_id}/resume"), &h, "{}".to_string()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(node_put(&world, world.node, "/api/node/casegen-requests/claim".into(), json!({})).await.0, StatusCode::OK);
    node_put(&world, world.node, format!("/api/casegen-requests/{request_id}/outline"), json!({"items": [{"title": "A"}, {"title": "B"}]})).await;
    node_put(&world, world.node, format!("/api/casegen-requests/{request_id}/cases/1"), json!({"text": GOOD_YAML})).await;
    // 卡住太久没有进度：有已生成的转「部分完成」，不是失败；进度回报会刷新计时
    sqlx::query("update casegen_requests set progress_at = now() - interval '151 minutes' where id = $1").bind(request_id).execute(world.state.pool()).await.unwrap();
    assert_eq!(node_put(&world, world.node, "/api/node/casegen-requests/claim".into(), json!({})).await.0, StatusCode::NO_CONTENT);
    let detail = json_body(&request(&world.app, Method::GET, &format!("/api/casegen-requests/{request_id}"), &[], "").await.2);
    assert_eq!((detail["status"].clone(), detail["done"].clone(), detail["total"].clone()), (json!("partial"), json!(1), json!(2)));
}

#[tokio::test]
async fn 评审员的意见只是意见_要人确认才能执行() {
    let world = World::new().await;
    let (module, request_id, codes) = generated_module(&world, "语聊房").await;
    let review_path = format!("/api/casegen-requests/{request_id}/review");
    // 别的节点不能代报
    let other = Uuid::new_v4();
    sqlx::query("insert into nodes (id, caps, online) values ($1,'{}',true)").bind(other).execute(world.state.pool()).await.unwrap();
    assert_eq!(node_put(&world, other, review_path.clone(), json!({"ok": true, "detail": "", "reviews": []})).await.0, StatusCode::CONFLICT);
    // 评审员：第一条没问题，第二条有疑问；结论不认识的和没给结论的都转待人工确认
    let (status, _, bytes) = node_put(&world, world.node, review_path.clone(), json!({
        "ok": true, "detail": "评审员 Claude 复核完成",
        "reviews": [{"code": codes[0], "verdict": "ok", "reason": "文档第 2 段能对上"}, {"code": codes[1], "verdict": "needs_human", "reason": "文档没写退出后回哪个页面"}],
    })).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    assert_eq!(status_of_case(&world, &codes[0]).await, ("reviewed_ok".into(), "文档第 2 段能对上".into()));
    assert_eq!(status_of_case(&world, &codes[1]).await.0, "needs_human");
    // 评审员说没问题也不能直接执行：还不是 approved
    let (status, _, bytes) = browser_post(&world.app, "/api/tasks", payload(world.node, &[&codes[0]])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("reviewed_ok"), "{}", text(&bytes));
    // 再报一次不会改已经复核过的（只更新仍是草稿的）
    node_put(&world, world.node, review_path, json!({"ok": false, "detail": "x", "reviews": []})).await;
    assert_eq!(status_of_case(&world, &codes[0]).await.0, "reviewed_ok");
    // 人的决定：个人令牌必须是发起这个模块生成请求的人
    sqlx::query("insert into users (name) values ('unrelated')").execute(world.state.pool()).await.unwrap();
    let decide = |code: &str, token: &'static str, body: Value| {
        let mut h = review_headers(REVIEW_TOKEN);
        h.push(("x-user-name", token));
        let (app, path) = (world.app.clone(), format!("/api/modules/{module}/cases/{code}/decision"));
        async move { request(&app, Method::POST, &path, &h, body.to_string()).await }
    };
    assert_eq!(decide(&codes[0], "unrelated", json!({"decision": "approve"})).await.0, StatusCode::FORBIDDEN);
    assert_eq!(decide(&codes[0], "nobody", json!({"decision": "approve"})).await.0, StatusCode::FORBIDDEN);
    assert_eq!(decide(&codes[0], USER_NAME, json!({"decision": "maybe"})).await.0, StatusCode::BAD_REQUEST);
    // 评审员有疑问的用例，批准要写备注
    let (status, _, bytes) = decide(&codes[1], USER_NAME, json!({"decision": "approve"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("备注"));
    assert_eq!(decide(&codes[1], USER_NAME, json!({"decision": "approve", "note": "退出后回首页是产品口头确认的"})).await.0, StatusCode::NO_CONTENT);
    let (status, note) = status_of_case(&world, &codes[1]).await;
    assert_eq!(status, "approved");
    assert!(note.contains("文档没写退出后回哪个页面") && note.contains("产品口头确认"), "评审员的疑问和人的备注都要留痕：{note}");
    // 一键批准只批「评审员认为没问题」的
    let mut h = review_headers(REVIEW_TOKEN);
    h.push(("x-user-name", USER_NAME));
    let (status, _, bytes) = request(&world.app, Method::POST, &format!("/api/modules/{module}/approve-reviewed"), &h, "{}").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&bytes)["approved"], 1);
    assert_eq!(status_of_case(&world, &codes[0]).await.0, "approved");
    // 批准后才能执行；拒绝的不能
    let (status, _, bytes) = browser_post(&world.app, "/api/tasks", payload(world.node, &[&codes[0], &codes[1]])).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    assert_eq!(decide(&codes[1], USER_NAME, json!({"decision": "reject", "note": "不要了"})).await.0, StatusCode::NO_CONTENT);
    let (status, _, _) = browser_post(&world.app, "/api/tasks", payload(world.node, &[&codes[1]])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // 模块的用例列表带复核状态和备注
    let (_, _, bytes) = request(&world.app, Method::GET, &format!("/api/modules/{module}/cases"), &[], "").await;
    let list = json_body(&bytes);
    assert_eq!((list[0]["review_status"].as_str(), list[1]["review_status"].as_str()), (Some("approved"), Some("rejected")));
    // 执行过的用例带最近一次执行；没执行过的是 null。有排队中的 run 时模块就是「测试中」
    assert_eq!(list[0]["latest_run"]["status"], "queued");
    assert!(list[1]["latest_run"]["run_id"].is_string(), "被拒绝前执行过一次，仍能看到最近一次执行");
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/projects/hafa/modules", &[], "").await;
    assert_eq!(json_body(&bytes)[0]["active_runs"], 2);
}

#[tokio::test]
async fn 评审员没跑成时用例全部转待人工确认() {
    let world = World::new().await;
    let (_, request_id, codes) = generated_module(&world, "个人主页").await;
    let (status, _, _) = node_put(&world, world.node, format!("/api/casegen-requests/{request_id}/review"), json!({"ok": false, "detail": "这个节点没有配置判定员角色", "reviews": []})).await;
    assert_eq!(status, StatusCode::OK);
    for code in &codes {
        let (status, note) = status_of_case(&world, code).await;
        assert_eq!(status, "needs_human", "评审员没跑成不能当通过");
        assert!(note.contains("没有跑成") && note.contains("没有配置判定员角色"), "{note}");
    }
}

#[tokio::test]
async fn 应用环境检查接口_查看公开_检查只能是节点主人_离线不返回结果() {
    let world = World::new().await;
    let apps = format!("/api/nodes/{}/apps", world.node);
    // 查看是公开的：不填名字也能看（只是 mine 为空）
    let (status, _, bytes) = request(&world.app, Method::GET, &apps, &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&bytes)["mine"].is_null());
    // 放一条检查结果：节点没有 WebSocket 连接（离线），不返回上一次的（可能过期的）结果，但四个应用都在
    world.state.set_app_scan_for_test(world.node, protocol::AppScan {
        source: ModelSource::Agy, installed: true, version: Some("1.0".into()), login: protocol::AppLogin::Ok,
        login_detail: "已用个人账号登录".into(),
        models: vec![protocol::AppModel { id: "gemini-x".into(), display: "Gemini X".into(), efforts: vec![], default_effort: None }],
        models_note: "来自 agy models".into(), scanned_at: "2026-11-23T00:00:00Z".into(),
    });
    let (status, headers, bytes) = request(&world.app, Method::GET, &apps, &user_headers(USER_NAME), "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let view = json_body(&bytes);
    assert_eq!(view["online"], false);
    let sources: Vec<&str> = view["apps"].as_array().unwrap().iter().map(|a| a["source"].as_str().unwrap()).collect();
    assert_eq!(sources, ["claude_cli", "codex_exec", "agy", "deepseek"]);
    assert!(view["apps"].as_array().unwrap().iter().all(|a| a["scanned"] == false), "离线时不返回上一次的结果");
    // 触发检查：不认识的应用 404；离线 409；别人的节点 403
    let scan = |source: &str, token: &'static str| {
        let mut h = review_headers(REVIEW_TOKEN);
        h.push(("x-user-name", token));
        let (app, path) = (world.app.clone(), format!("{apps}/{source}/scan"));
        async move { request(&app, Method::POST, &path, &h, "{}").await.0 }
    };
    assert_eq!(scan("不存在的应用", USER_NAME).await, StatusCode::NOT_FOUND);
    assert_eq!(scan("agy", USER_NAME).await, StatusCode::CONFLICT);
    sqlx::query("insert into users (name) values ('apps-other')").execute(world.state.pool()).await.unwrap();
    assert_eq!(scan("agy", "apps-other").await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn 数据大家共用_我可以用自己的节点和额度跑别人的用例_但不能用别人的节点() {
    let world = World::new().await;
    // 测试用户生成并批准了一批用例；另一个人（runner）有自己的节点
    let (module, _, codes) = generated_module(&world, "共用的模块").await;
    sqlx::query("update test_cases set review_status = 'approved' where module_id = $1").bind(module).execute(world.state.pool()).await.unwrap();
    let runner: Uuid = sqlx::query_scalar("insert into users (name) values ('runner') returning id").fetch_one(world.state.pool()).await.unwrap();
    let runner_node = Uuid::new_v4();
    sqlx::query("insert into nodes (id, caps, online, owner_user_id) values ($1, $2, true, $3)")
        .bind(runner_node)
        .bind(json!({"model_sources": [{"source": "claude_cli"}, {"source": "codex_exec"}]}))
        .bind(runner)
        .execute(world.state.pool())
        .await
        .unwrap();
    sqlx::query("insert into devices (node_id, serial, platform, status) values ($1,'runner设备','android','idle')").bind(runner_node).execute(world.state.pool()).await.unwrap();
    let run_as = |name: &'static str, node: Uuid| {
        let mut h = review_headers(REVIEW_TOKEN);
        h.push(("x-user-name", name));
        let (app, body) = (world.app.clone(), payload(node, &[&codes[0]]).to_string());
        async move { request(&app, Method::POST, "/api/tasks", &h, body).await }
    };
    // 数据是公开的：不填名字也能看到别人的模块和用例
    let (status, _, bytes) = request(&world.app, Method::GET, &format!("/api/modules/{module}/cases"), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&bytes)[0]["review_status"], "approved");
    // runner 用自己的节点跑测试用户的用例：可以，任务落在 runner 自己的节点上（花的是 runner 的额度）
    let (status, _, bytes) = run_as("runner", runner_node).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let node_of_run: Uuid = sqlx::query_scalar("select node_id from tasks order by created_at desc limit 1").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(node_of_run, runner_node);
    // 但 runner 不能把任务派到测试用户的节点（那是用别人的额度）
    let (status, _, bytes) = run_as("runner", world.node).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{}", text(&bytes));
    assert!(text(&bytes).contains("各人自己的额度"), "{}", text(&bytes));
}

// ---------------------------------------------------------------- 管理员：只提议，人点确认才执行

fn planner_roles_report() -> protocol::RolesReport {
    protocol::RolesReport {
        roles: vec![
            report_role("planner", protocol::RoleSlot::Planner, ModelSource::ClaudeCli, "m", &[], None, protocol::CheckStatus::Ok),
            report_role("exec", protocol::RoleSlot::Executor, ModelSource::CodexExec, "执行模型", &["high"], Some("high"), protocol::CheckStatus::Ok),
            report_role("judge", protocol::RoleSlot::Judge, ModelSource::ClaudeCli, "判定模型", &[], None, protocol::CheckStatus::Ok),
        ],
    }
}

fn admin_post(world: &World, name: &'static str, path: String, body: Value) -> impl std::future::Future<Output = (StatusCode, Bytes)> {
    let mut h = review_headers(REVIEW_TOKEN);
    h.push(("x-user-name", name));
    let app = world.app.clone();
    async move {
        let (status, _, bytes) = request(&app, Method::POST, &path, &h, body.to_string()).await;
        (status, bytes)
    }
}

async fn admin_chat(world: &World, name: &'static str) -> Value {
    json_body(&request(&world.app, Method::GET, "/api/admin/chat", &user_headers(name), "").await.2)
}

fn answer(ask_id: Uuid, reply: &str, proposals: Vec<protocol::AdminProposal>) -> protocol::AdminAnswer {
    protocol::AdminAnswer { ask_id, ok: true, reply: reply.into(), proposals, error: String::new() }
}

fn proposal(kind: &str, args: Value) -> protocol::AdminProposal {
    protocol::AdminProposal { kind: kind.into(), args, why: "测试".into() }
}

#[tokio::test]
async fn 管理员_发消息要有名字_有能回答的节点_同时只问一句() {
    let world = World::new().await;
    // 没填名字 401；查看对话也要先说是谁（对话是各人自己的）
    assert_eq!(request(&world.app, Method::GET, "/api/admin/chat", &[], "").await.0, StatusCode::UNAUTHORIZED);
    let mut h = review_headers(REVIEW_TOKEN);
    assert_eq!(request(&world.app, Method::POST, "/api/admin/messages", &h, json!({"message": "你好"}).to_string()).await.0, StatusCode::UNAUTHORIZED);
    h.push(("x-user-name", USER_NAME));
    // 节点不在线 / 没有检测通过的管理员角色：400 并说明
    let (status, bytes) = admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "你好"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("没有能回答的节点") && text(&bytes).contains("不在线"), "{}", text(&bytes));
    let mut node_rx = world.state.connect_fake_node(world.node).await;
    let (status, bytes) = admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "你好"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("管理员"), "{}", text(&bytes));
    world.state.set_roles_report_for_test(world.node, planner_roles_report());
    // 空消息 400
    assert_eq!(admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "  "})).await.0, StatusCode::BAD_REQUEST);
    // 正常发出去：节点收到提问，带着项目现状；同时只能问一句
    let (status, bytes) = admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "新增了充值需求"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{}", text(&bytes));
    let Some(protocol::ServerMsg::AdminAsk(ask)) = node_rx.recv().await else { panic!("节点应当收到管理员提问") };
    assert_eq!((ask.message.as_str(), ask.role_id.as_deref()), ("新增了充值需求", Some("planner")));
    assert!(ask.context.contains("需求文档") && ask.context.contains("模块"), "{}", ask.context);
    assert_eq!(admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "再问一句"})).await.0, StatusCode::CONFLICT);
    assert!(admin_chat(&world, USER_NAME).await["pending"]["ask_id"].is_string());
}

#[tokio::test]
async fn 管理员_每个模块各有一条对话_只围绕当前模块提议() {
    let world = World::new().await;
    let (module_a, _, codes) = generated_module(&world, "语聊房").await;
    sqlx::query("update test_cases set review_status = 'approved' where module_id = $1 and code = $2").bind(module_a).bind(&codes[0]).execute(world.state.pool()).await.unwrap();
    sqlx::query("insert into modules (project_id, name) select project_id, '充值' from modules where id = $1").bind(module_a).execute(world.state.pool()).await.unwrap();
    let module_b: Uuid = sqlx::query_scalar("select id from modules where name = '充值'").fetch_one(world.state.pool()).await.unwrap();
    let mut node_rx = world.state.connect_fake_node(world.node).await;
    world.state.set_roles_report_for_test(world.node, planner_roles_report());

    // 在「语聊房」的对话里说话：管理员收到的现状只有这个模块，看不到别的模块
    let (status, bytes) = admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "语聊房现在能测吗", "module_id": module_a})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{}", text(&bytes));
    let Some(protocol::ServerMsg::AdminAsk(ask_a)) = node_rx.recv().await else { panic!("节点应当收到提问") };
    assert!(ask_a.context.contains("当前模块") && ask_a.context.contains("语聊房") && ask_a.context.contains(&codes[0]), "{}", ask_a.context);
    assert!(!ask_a.context.contains("充值"), "模块对话里不能带出别的模块：{}", ask_a.context);

    // 对话各管各的：同一个模块里同时只问一句，但项目级对话（不带模块）不受影响
    assert_eq!(admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "再问一句", "module_id": module_a})).await.0, StatusCode::CONFLICT);
    let (status, _) = admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "新增一个提现模块"})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let Some(protocol::ServerMsg::AdminAsk(ask_global)) = node_rx.recv().await else { panic!("节点应当收到项目级提问") };
    assert!(ask_global.context.contains("语聊房") && ask_global.context.contains("充值"), "项目级对话要看到所有模块");
    // 不存在的模块 404
    assert_eq!(admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "你好", "module_id": Uuid::new_v4()})).await.0, StatusCode::NOT_FOUND);

    // 管理员在模块对话里回答：新建模块、动别的模块的提议被丢掉，只留下对本模块的
    let reply = answer(ask_a.ask_id, "可以测", vec![
        proposal("create_module", json!({"name": "提现"})),
        proposal("run_tests", json!({"module": "充值", "case_codes": [codes[0]]})),
        proposal("run_tests", json!({"module": "语聊房", "case_codes": [codes[0]]})),
    ]);
    crate::admin::on_answer(world.state.pool(), world.state.admin_asks(), world.node, reply).await.unwrap();
    let chat_a = json_body(&request(&world.app, Method::GET, &format!("/api/admin/chat?module={module_a}"), &user_headers(USER_NAME), "").await.2);
    let messages = chat_a["messages"].as_array().unwrap();
    assert_eq!(messages.iter().map(|m| m["author"].as_str().unwrap()).collect::<Vec<_>>(), ["user", "admin"]);
    let admin_text = messages[1]["text"].as_str().unwrap();
    assert!(admin_text.contains("不能新建模块") && admin_text.contains("只围绕模块「语聊房」"), "{admin_text}");
    assert_eq!(messages[1]["proposals"].as_array().unwrap().len(), 1);
    assert!(chat_a["pending"].is_null());

    // 别的对话看不到这些：充值模块的对话是空的；项目级对话只有它自己的那句，且还在等回答
    let chat_b = json_body(&request(&world.app, Method::GET, &format!("/api/admin/chat?module={module_b}"), &user_headers(USER_NAME), "").await.2);
    assert!(chat_b["messages"].as_array().unwrap().is_empty() && chat_b["pending"].is_null());
    let chat_global = admin_chat(&world, USER_NAME).await;
    let global_texts: Vec<&str> = chat_global["messages"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap()).collect();
    assert_eq!(global_texts, ["新增一个提现模块"]);
    assert!(chat_global["pending"]["ask_id"].is_string());
}

#[tokio::test]
async fn 管理员_提议先核对_确认才执行_管理员自己什么也不做() {
    let world = World::new().await;
    // 先有一批已批准的用例（测试用户自己生成并批准）
    let (module, _, codes) = generated_module(&world, "语聊房").await;
    sqlx::query("update test_cases set review_status = 'approved' where module_id = $1 and code = $2").bind(module).bind(&codes[0]).execute(world.state.pool()).await.unwrap();
    let mut node_rx = world.state.connect_fake_node(world.node).await;
    world.state.set_roles_report_for_test(world.node, planner_roles_report());
    let (status, _) = admin_post(&world, USER_NAME, "/api/admin/messages".into(), json!({"message": "新增了充值需求，帮我安排"})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let Some(protocol::ServerMsg::AdminAsk(ask)) = node_rx.recv().await else { panic!("节点应当收到提问") };
    // 现状里有已批准的用例，管理员能看到
    assert!(ask.context.contains(&codes[0]), "{}", ask.context);
    // 管理员回答：两条好的提议，加几条有问题的（不存在的模块、没批准的用例、已有的模块、自己批准用例）
    let reply = answer(ask.ask_id, "建议新建充值模块，并测一下语聊房", vec![
        proposal("create_module", json!({"name": "充值"})),
        proposal("run_tests", json!({"module": "语聊房", "case_codes": [codes[0], codes[1], "GEN-不存在"]})),
        proposal("run_tests", json!({"module": "不存在的模块", "case_codes": [codes[0]]})),
        proposal("run_tests", json!({"module": "语聊房", "case_codes": [codes[1]]})),
        proposal("create_module", json!({"name": "语聊房"})),
        proposal("approve_case", json!({"code": codes[1]})),
    ]);
    crate::admin::on_answer(world.state.pool(), world.state.admin_asks(), world.node, reply).await.unwrap();
    let chat = admin_chat(&world, USER_NAME).await;
    assert!(chat["pending"].is_null());
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.iter().map(|m| m["author"].as_str().unwrap()).collect::<Vec<_>>(), ["user", "admin"]);
    let admin = &messages[1];
    let text_of_admin = admin["text"].as_str().unwrap();
    assert!(text_of_admin.contains("核对不通过") && text_of_admin.contains("不存在的模块") && text_of_admin.contains("已经存在"), "{text_of_admin}");
    let proposals = admin["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 2, "只有通过核对的两条变成卡片：{proposals:?}");
    assert!(proposals.iter().all(|p| p["status"] == "pending"));
    // 还没点确认：什么都没发生（没建模块、没建任务）
    let modules: i64 = sqlx::query_scalar("select count(*) from modules where name = '充值'").fetch_one(world.state.pool()).await.unwrap();
    let tasks: i64 = sqlx::query_scalar("select count(*) from tasks").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!((modules, tasks), (0, 0), "管理员只提议，不动手");
    let create_id = proposals.iter().find(|p| p["kind"] == "create_module").unwrap()["id"].as_str().unwrap().to_string();
    let run_id = proposals.iter().find(|p| p["kind"] == "run_tests").unwrap()["id"].as_str().unwrap().to_string();
    // run_tests 里只留下真的存在且已批准的那一条用例
    assert_eq!(proposals.iter().find(|p| p["kind"] == "run_tests").unwrap()["args"]["case_codes"], json!([codes[0]]));
    // 别人（没填名字 / 另一个人）不能确认你的提议
    sqlx::query("insert into users (name) values ('admin-other')").execute(world.state.pool()).await.unwrap();
    assert_eq!(admin_post(&world, "admin-other", format!("/api/admin/proposals/{create_id}/confirm"), json!({})).await.0, StatusCode::NOT_FOUND);
    assert_eq!(request(&world.app, Method::POST, &format!("/api/admin/proposals/{create_id}/confirm"), &review_headers(REVIEW_TOKEN), "{}").await.0, StatusCode::UNAUTHORIZED);
    // 确认新建模块：真的建了；再点一次不会再建（已经处理过）
    let (status, bytes) = admin_post(&world, USER_NAME, format!("/api/admin/proposals/{create_id}/confirm"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    let modules: i64 = sqlx::query_scalar("select count(*) from modules where name = '充值'").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(modules, 1);
    assert_eq!(admin_post(&world, USER_NAME, format!("/api/admin/proposals/{create_id}/confirm"), json!({})).await.0, StatusCode::NOT_FOUND);
    // 确认发起测试：用你的节点建任务，用节点上检测通过的执行员和判定员角色
    let (status, bytes) = admin_post(&world, USER_NAME, format!("/api/admin/proposals/{run_id}/confirm"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    let task = json_body(&bytes)["next"]["task_id"].as_str().unwrap().to_string();
    let (node, executor, judge): (Uuid, Value, Value) = sqlx::query_as("select node_id, executor, judge from tasks where id = $1::uuid").bind(&task).fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(node, world.node);
    assert_eq!((executor["source"].as_str(), executor["model"].as_str()), (Some("codex_exec"), Some("执行模型")));
    assert_eq!((judge["source"].as_str(), judge["model"].as_str()), (Some("claude_cli"), Some("判定模型")));
    let after = admin_chat(&world, USER_NAME).await;
    let statuses: Vec<&str> = after["messages"][1]["proposals"].as_array().unwrap().iter().map(|p| p["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["confirmed", "confirmed"]);
}

#[tokio::test]
async fn 管理员_忽略提议_确认时已经过期或节点不在线都如实失败() {
    let world = World::new().await;
    let (module, _, codes) = generated_module(&world, "语聊房").await;
    sqlx::query("update test_cases set review_status = 'approved' where module_id = $1").bind(module).execute(world.state.pool()).await.unwrap();
    let mut node_rx = world.state.connect_fake_node(world.node).await;
    world.state.set_roles_report_for_test(world.node, planner_roles_report());
    let ask_for = |text: &'static str| {
        let (app, mut h) = (world.app.clone(), review_headers(REVIEW_TOKEN));
        h.push(("x-user-name", USER_NAME));
        async move { request(&app, Method::POST, "/api/admin/messages", &h, json!({"message": text}).to_string()).await.0 }
    };
    // 第一轮：一条发起测试，一条新建模块
    assert_eq!(ask_for("第一句").await, StatusCode::ACCEPTED);
    let Some(protocol::ServerMsg::AdminAsk(first)) = node_rx.recv().await else { panic!() };
    crate::admin::on_answer(world.state.pool(), world.state.admin_asks(), world.node, answer(first.ask_id, "好", vec![
        proposal("run_tests", json!({"module": "语聊房", "case_codes": [codes[0]]})),
        proposal("create_module", json!({"name": "支付"})),
    ])).await.unwrap();
    let chat = admin_chat(&world, USER_NAME).await;
    let props = chat["messages"][1]["proposals"].as_array().unwrap().clone();
    let id_of = |kind: &str| props.iter().find(|p| p["kind"] == kind).unwrap()["id"].as_str().unwrap().to_string();
    // 忽略：不执行，状态是 dismissed，之后再确认不行
    let dismiss = id_of("create_module");
    let mut dismiss_headers = WRITE_HEADERS.to_vec();
    dismiss_headers.push(("x-user-name", USER_NAME));
    let (status, _, _) = request(&world.app, Method::POST, &format!("/api/admin/proposals/{dismiss}/dismiss"), &dismiss_headers, "{}").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(admin_post(&world, USER_NAME, format!("/api/admin/proposals/{dismiss}/confirm"), json!({})).await.0, StatusCode::NOT_FOUND);
    let n: i64 = sqlx::query_scalar("select count(*) from modules where name = '支付'").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(n, 0);
    // 确认前用例被人拒绝了：提议过期，如实失败，不建任务
    sqlx::query("update test_cases set review_status = 'rejected' where module_id = $1").bind(module).execute(world.state.pool()).await.unwrap();
    let (status, bytes) = admin_post(&world, USER_NAME, format!("/api/admin/proposals/{}/confirm", id_of("run_tests")), json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(text(&bytes).contains("过期"), "{}", text(&bytes));
    let tasks: i64 = sqlx::query_scalar("select count(*) from tasks").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(tasks, 0);
    let st: String = sqlx::query_scalar("select status from admin_proposals where id = $1::uuid").bind(id_of("run_tests")).fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(st, "failed");
    // 第二轮：用例恢复批准，但确认时节点已经断线：如实说节点不在线，不建任务
    sqlx::query("update test_cases set review_status = 'approved' where module_id = $1").bind(module).execute(world.state.pool()).await.unwrap();
    assert_eq!(ask_for("第二句").await, StatusCode::ACCEPTED);
    let Some(protocol::ServerMsg::AdminAsk(second)) = node_rx.recv().await else { panic!() };
    crate::admin::on_answer(world.state.pool(), world.state.admin_asks(), world.node, answer(second.ask_id, "再来", vec![proposal("run_tests", json!({"module": "语聊房", "case_codes": [codes[0]]}))])).await.unwrap();
    let chat = admin_chat(&world, USER_NAME).await;
    let id = chat["messages"].as_array().unwrap().last().unwrap()["proposals"][0]["id"].as_str().unwrap().to_string();
    world.state.disconnect_fake_node_for_test(world.node).await;
    let (status, bytes) = admin_post(&world, USER_NAME, format!("/api/admin/proposals/{id}/confirm"), json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(text(&bytes).contains("不在线"), "{}", text(&bytes));
}

#[tokio::test]
async fn 管理员_回答失败如实显示_别的节点冒送的回答被忽略() {
    let world = World::new().await;
    let mut node_rx = world.state.connect_fake_node(world.node).await;
    world.state.set_roles_report_for_test(world.node, planner_roles_report());
    let mut h = review_headers(REVIEW_TOKEN);
    h.push(("x-user-name", USER_NAME));
    assert_eq!(request(&world.app, Method::POST, "/api/admin/messages", &h, json!({"message": "你好"}).to_string()).await.0, StatusCode::ACCEPTED);
    let Some(protocol::ServerMsg::AdminAsk(ask)) = node_rx.recv().await else { panic!() };
    // 别的节点送来对应这个提问的回答：忽略（提问还在等）
    let intruder = Uuid::new_v4();
    crate::admin::on_answer(world.state.pool(), world.state.admin_asks(), intruder, answer(ask.ask_id, "冒充", vec![])).await.unwrap();
    assert!(admin_chat(&world, USER_NAME).await["pending"]["ask_id"].is_string(), "冒送的回答不能结束这次提问");
    // 自己的节点回报失败（额度用完等）：原样显示原因，标成错误
    let failed = protocol::AdminAnswer { ask_id: ask.ask_id, ok: false, reply: String::new(), proposals: vec![], error: "Claude 会员额度用完或被限流".into() };
    crate::admin::on_answer(world.state.pool(), world.state.admin_asks(), world.node, failed).await.unwrap();
    let chat = admin_chat(&world, USER_NAME).await;
    let last = chat["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["is_error"], true);
    assert!(last["text"].as_str().unwrap().contains("额度用完"));
    assert!(chat["pending"].is_null());
    // 同一个回答再送一次：已经处理过，忽略
    crate::admin::on_answer(world.state.pool(), world.state.admin_asks(), world.node, answer(ask.ask_id, "重复", vec![])).await.unwrap();
    assert_eq!(admin_chat(&world, USER_NAME).await["messages"].as_array().unwrap().len(), 2);
    // 别人看不到你的对话
    sqlx::query("insert into users (name) values ('admin-peek')").execute(world.state.pool()).await.unwrap();
    assert_eq!(admin_chat(&world, "admin-peek").await["messages"].as_array().unwrap().len(), 0);
}

struct World {
    temp: TempPaths,
    app: Router,
    state: AppState,
    node: Uuid,
}

impl World {
    async fn new() -> Self {
        Self::with_state(with_token(test_state(config()).await, Some(REVIEW_TOKEN))).await
    }

    async fn with_state(state: AppState) -> Self {
        let temp = TempPaths::with_config();
        let app = temp.app(state.clone());
        let node = Uuid::new_v4();
        let caps = json!({"model_sources": [{"source": "claude_cli"}, {"source": "codex_exec"}]});
        // 测试用户（只记名字）；节点属于该用户
        let user: Uuid = sqlx::query_scalar("insert into users (name) values ('测试用户') returning id")
            .fetch_one(state.pool())
            .await
            .unwrap();
        sqlx::query("insert into nodes (id, caps, online, owner_user_id) values ($1,$2,true,$3)")
            .bind(node)
            .bind(caps)
            .bind(user)
            .execute(state.pool())
            .await
            .unwrap();
        sqlx::query("insert into devices (node_id, serial, platform, status) values ($1,'测试设备','android','idle')")
            .bind(node).execute(state.pool()).await.unwrap();
        let case = NewCase {
            code: "TC-04".into(),
            title: "切换选中状态".into(),
            level: "简单流程".into(),
            platforms: vec!["android".into()],
            preconditions: vec![],
            steps: vec!["点击选择框".into()],
            expected: vec![CaseExpected {
                idx: 1,
                text: "出现选中标记".into(),
            }],
            data: json!({"用途": "仅供节点"}),
            refs: vec![],
            note: String::new(),
            should_fail: false,
        };
        let another = NewCase {
            code: "TC-05".into(),
            ..case.clone()
        };
        let blocked = NewCase {
            code: "TC-07".into(),
            ..case.clone()
        };
        cases::import(
            state.pool(),
            "hafa",
            &[case, another, blocked],
            &BTreeMap::from([("TC-07".into(), "设备不支持该操作".into())]),
        )
        .await
        .unwrap();
        Self {
            temp,
            app,
            state,
            node,
        }
    }

    async fn create(&self, codes: &[&str]) -> (Uuid, Vec<Uuid>) {
        let (status, _, body) =
            browser_post(&self.app, "/api/tasks", payload(self.node, codes)).await;
        assert_eq!(status, StatusCode::CREATED, "{}", text(&body));
        let body = json_body(&body);
        (
            serde_json::from_value(body["task_id"].clone()).unwrap(),
            serde_json::from_value(body["run_ids"].clone()).unwrap(),
        )
    }

    async fn run(&self) -> Uuid {
        self.create(&["TC-04"]).await.1[0]
    }

    fn disk_file(&self, run_id: Uuid, name: &str) -> PathBuf {
        self.temp
            .paths
            .data
            .join("files")
            .join(run_id.to_string())
            .join(name)
    }
}

#[path = "reviews_api_tests.rs"]
mod reviews_api_tests;

#[path = "scripts_api_tests.rs"]
mod scripts_api_tests;

#[tokio::test]
async fn 创建任务业务校验失败返回400及原因() {
    let world = World::new().await;
    let body = payload(world.node, &["TC-04", "TC-07"]);
    let (status, _, bytes) = browser_post(&world.app, "/api/tasks", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("设备不支持该操作"));
    sqlx::query("update nodes set caps = '{\"model_sources\":[{\"source\":\"codex_exec\"}]}'::jsonb where id = $1")
        .bind(world.node).execute(world.state.pool()).await.unwrap();
    let (status, _, bytes) =
        browser_post(&world.app, "/api/tasks", payload(world.node, &["TC-04"])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("没有可用的 claude_cli"));
    let count: i64 = sqlx::query_scalar("select count(*) from tasks")
        .fetch_one(world.state.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn 创建任务只能用自己的节点() {
    let world = World::new().await;
    let post_as = |token: Option<&'static str>, node: Uuid| {
        let app = world.app.clone();
        async move {
            let mut headers = review_headers(REVIEW_TOKEN);
            if let Some(token) = token {
                headers.push(("x-user-name", token));
            }
            request(&app, Method::POST, "/api/tasks", &headers, payload(node, &["TC-04"]).to_string()).await.0
        }
    };
    assert_eq!(post_as(None, world.node).await, StatusCode::UNAUTHORIZED, "没带个人令牌");
    assert_eq!(post_as(Some("nobody"), world.node).await, StatusCode::UNAUTHORIZED, "令牌无效");
    // 另一个用户拿自己的有效令牌，不能用别人的节点
    let other_token = "other-name";
    sqlx::query("insert into users (name) values ('other-name')")
        .execute(world.state.pool())
        .await
        .unwrap();
    assert_eq!(post_as(Some(other_token), world.node).await, StatusCode::FORBIDDEN, "不是自己的节点");
    // 还没有属主的节点谁都不能用
    sqlx::query("update nodes set owner_user_id = null where id = $1").bind(world.node).execute(world.state.pool()).await.unwrap();
    assert_eq!(post_as(Some(USER_NAME), world.node).await, StatusCode::FORBIDDEN, "无属主节点");
    let count: i64 = sqlx::query_scalar("select count(*) from tasks").fetch_one(world.state.pool()).await.unwrap();
    assert_eq!(count, 0, "被拒绝的请求不能留下任务");
}

#[tokio::test]
async fn 创建任务成功固定模型来源并可查询任务与run时间() {
    let world = World::new().await;
    let (task, runs) = world.create(&["TC-04", "TC-05"]).await;
    assert_eq!(runs.len(), 2);
    let pool = world.state.pool();
    let claimed = runs::claim_next(pool, world.node).await.unwrap().unwrap();
    assert_eq!(claimed.run_id, runs[0]);
    runs::mark_started(pool, world.node, runs[0]).await.unwrap();
    runs::cancel(pool, runs[0]).await.unwrap();
    let (status, _, bytes) = request(
        &world.app,
        Method::GET,
        &format!("/api/tasks/{task}"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let detail = json_body(&bytes);
    assert_eq!(detail["task_id"], json!(task));
    assert_eq!(
        detail["executor"],
        json!({"source": "codex_exec", "model": "测试执行模型", "effort": "max"})
    );
    assert_eq!(
        detail["judge"],
        json!({"source": "claude_cli", "model": "测试判定模型", "effort": null})
    );
    let first = &detail["runs"][0];
    assert_eq!(first["device_serial"], "测试设备");
    for key in ["queued_at", "started_at", "finished_at"] {
        assert!(first[key].is_string());
    }
    assert!(detail["runs"][1]["device_serial"].is_null());

    let (status, _, bytes) = request(&world.app, Method::GET, "/api/tasks?limit=1", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let list = json_body(&bytes);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["task_id"], json!(task));
    assert_eq!(list[0]["node_id"], json!(world.node));
    assert_eq!(list[0]["project"], "hafa");
    assert_eq!(list[0]["run_count"], 2);
    assert_eq!(list[0]["status_counts"]["cancelled"], 1);
    assert_eq!(list[0]["status_counts"]["queued"], 1);
    assert_eq!(list[0]["status_counts"]["blocked"], 0);
    assert!(list[0]["created_at"].is_string());
    assert_eq!(list[0]["result_summary"], "已取消 1、进行中 1");
}

#[test]
fn 任务列表判定计数序列化保留零值() {
    let verdict_counts = VerdictCounts {
        passed: 2,
        failed: 0,
        uncertain: 3,
        blocked: 0,
        cancelled: 0,
        running: 4,
    };
    assert_eq!(
        serde_json::to_value(&verdict_counts).unwrap(),
        json!({"passed": 2, "failed": 0, "uncertain": 3, "blocked": 0, "cancelled": 0, "running": 4})
    );
    assert_eq!(
        verdict_counts.result_summary(),
        "通过 2、待人工确认 3、进行中 4"
    );
}

#[tokio::test]
async fn 任务列表判定计数与现有摘要同源() {
    let world = World::new().await;
    let pool = world.state.pool();
    let task_id: Uuid = sqlx::query_scalar(
        "insert into tasks (project_id, node_id, executor, judge)
         select id, $1, '{\"source\":\"codex_exec\",\"model\":null}', '{\"source\":\"claude_cli\",\"model\":null}'
         from projects where name = 'hafa' returning id",
    )
    .bind(world.node)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "with test_devices as (
             insert into devices (node_id, serial, platform, status)
             select t.node_id, active.status, 'android', 'busy'
             from tasks t cross join (values ('assigned'), ('running'), ('judging'), ('node_lost')) active(status)
             where t.id = $1 returning id, serial
         )
         insert into runs (task_id, case_id, case_version, case_spec, node_id, device_id, status, final_result, blocked_reason)
         select t.id, c.id, c.version, '{}', t.node_id, d.id, fixture.status, fixture.final_result, fixture.blocked_reason
         from tasks t join test_cases c on c.project_id = t.project_id and c.code = 'TC-04'
         cross join (values ('finished', 'passed', null), ('finished', 'passed', null),
                            ('finished', 'failed', null), ('finished', 'uncertain', null),
                            ('blocked', 'blocked', 'other'), ('cancelled', null, null), ('queued', null, null),
                            ('assigned', null, null), ('running', null, null),
                            ('judging', null, null), ('node_lost', null, null)) fixture(status, final_result, blocked_reason)
         left join test_devices d on d.serial = fixture.status
         where t.id = $1",
    )
    .bind(task_id)
    .execute(pool)
    .await
    .unwrap();

    let (status, _, bytes) = request(&world.app, Method::GET, "/api/tasks", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let list = json_body(&bytes);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["task_id"], json!(task_id));
    assert_eq!(list[0]["run_count"], 11);
    assert_eq!(list[0]["status_counts"]["running"], 1);
    assert_eq!(
        list[0]["verdict_counts"],
        json!({"passed": 2, "failed": 1, "uncertain": 1, "blocked": 1, "cancelled": 1, "running": 5})
    );
    assert_eq!(
        list[0]["result_summary"],
        "通过 2、失败 1、待人工确认 1、受阻 1、已取消 1、进行中 5"
    );
}

#[tokio::test]
async fn 任务列表默认30条且按创建时间倒序() {
    let world = World::new().await;
    sqlx::query(
        "insert into tasks (project_id, node_id, executor, judge, created_at)
         select p.id, $1, '{\"source\":\"codex_exec\",\"model\":null}', '{\"source\":\"claude_cli\",\"model\":null}',
                now() - make_interval(secs => g.n)
         from projects p cross join generate_series(1, 31) g(n) where p.name = 'hafa'",
    )
    .bind(world.node).execute(world.state.pool()).await.unwrap();
    let (status, _, bytes) = request(&world.app, Method::GET, "/api/tasks", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let list = json_body(&bytes);
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 30);
    assert!(
        list.windows(2)
            .all(|pair| pair[0]["created_at"].as_str() > pair[1]["created_at"].as_str())
    );
}

#[tokio::test]
async fn 重复取消终态run返回409() {
    let world = World::new().await;
    let run = world.run().await;
    let path = format!("/api/runs/{run}/cancel");
    assert_eq!(
        browser_post(&world.app, &path, json!({})).await.0,
        StatusCode::NO_CONTENT
    );
    let (status, _, bytes) = browser_post(&world.app, &path, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(text(&bytes).contains("不能取消"));
}

#[tokio::test]
async fn 正确口令可创建并取消执行且无口令可查看详情() {
    let world = World::new().await;
    let (task, runs) = world.create(&["TC-04"]).await;
    assert_eq!(runs.len(), 1);
    let run = runs[0];
    let (status, _, body) =
        browser_post(&world.app, &format!("/api/runs/{run}/cancel"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_empty());

    let (status, _, body) =
        request(&world.app, Method::GET, &format!("/api/runs/{run}"), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let detail = json_body(&body);
    assert_eq!(detail["task_id"], json!(task));
    assert_eq!(detail["status"], "cancelled");
}

/// 不带签名的文件路径，用于节点上传（上传走节点令牌，不走签名）。
fn bare_file_route(run: Uuid, name: &str) -> String {
    format!("/api/runs/{run}/files/{name}")
}

/// 带有效签名的读取地址：读文件必须验签，测试用进程内同一把签名密钥生成。
fn file_route(run: Uuid, name: &str) -> String {
    let exp = chrono::Utc::now().timestamp() + crate::evidence_sign::TTL_SECS;
    crate::evidence_sign::process_signer().url(run, name, exp)
}

/// 名字含百分号编码时：服务端对解码后的名字验签，所以对解码名签名，路径里放编码名。
fn file_route_encoded(run: Uuid, decoded: &str, encoded: &str) -> String {
    let signed = file_route(run, decoded);
    let query = signed.split_once('?').expect("签名地址带查询串").1;
    format!("{}?{query}", bare_file_route(run, encoded))
}

#[tokio::test]
async fn 文件读取没有有效签名一律拒绝() {
    let world = World::new().await;
    let run = world.run().await;
    assert_eq!(
        upload(&world.app, run, world.node, "sig.png", PNG.to_vec()).await.0,
        StatusCode::NO_CONTENT
    );
    // 签名正确时可读，作为对照。
    assert_eq!(
        request(&world.app, Method::GET, &file_route(run, "sig.png"), &[], "").await.0,
        StatusCode::OK
    );
    let signed = file_route(run, "sig.png");
    let bare = bare_file_route(run, "sig.png");
    let tampered = signed.replacen("sig=", "sig=00", 1);
    for url in [bare, tampered] {
        assert_eq!(
            request(&world.app, Method::GET, &url, &[], "").await.0,
            StatusCode::FORBIDDEN,
            "没有有效签名必须拒绝：{url}"
        );
    }
}

async fn upload(
    app: &Router,
    run: Uuid,
    node: Uuid,
    name: &str,
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Bytes) {
    request(
        app,
        Method::PUT,
        &bare_file_route(run, name),
        &[
            ("authorization", &format!("Bearer {TOKEN}")),
            ("x-node-id", &node.to_string()),
        ],
        body,
    )
    .await
}

#[tokio::test]
async fn 文件读取拒绝路径穿越() {
    let temp = TempPaths::new();
    let app = temp.app(lazy_state());
    // (解码后的名字, 路径里的编码写法)：签名有效但文件名非法，仍必须返回 404。
    for (decoded, encoded) in [
        ("../other.png", "%2e%2e%2fother.png"),
        ("shot\\other.png", "shot%5Cother.png"),
        ("shot..png", "shot..png"),
        ("sub/file.png", "sub/file.png"),
        ("终态.txt", "%E7%BB%88%E6%80%81.txt"),
    ] {
        let path = file_route_encoded(Uuid::new_v4(), decoded, encoded);
        assert_eq!(
            request(&app, Method::GET, &path, &[], "").await.0,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn 文件读取必须先在数据库登记() {
    let world = World::new().await;
    let run = world.run().await;
    let path = world.disk_file(run, "local.png");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, PNG).unwrap();
    assert_eq!(
        request(
            &world.app,
            Method::GET,
            &file_route(run, "local.png"),
            &[],
            ""
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[cfg(unix)]
#[tokio::test]
async fn 文件读取拒绝符号链接逃逸() {
    use std::os::unix::fs::symlink;
    let world = World::new().await;
    let run = world.run().await;
    let name = "escape.png";
    assert_eq!(
        upload(&world.app, run, world.node, name, PNG.to_vec())
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let disk = world.disk_file(run, name);
    std::fs::remove_file(&disk).unwrap();
    let outside = world.temp.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join(name), PNG).unwrap();
    symlink(outside.join(name), &disk).unwrap();
    let url = file_route(run, name);
    assert_eq!(
        request(&world.app, Method::GET, &url, &[], "").await.0,
        StatusCode::NOT_FOUND
    );
    std::fs::remove_dir_all(disk.parent().unwrap()).unwrap();
    symlink(&outside, disk.parent().unwrap()).unwrap();
    assert_eq!(
        request(&world.app, Method::GET, &url, &[], "").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn 文件上传令牌错误返回401() {
    let temp = TempPaths::new();
    let app = temp.app(lazy_state());
    let path = file_route(Uuid::new_v4(), "shot.png");
    let (status, _, bytes) = request(
        &app,
        Method::PUT,
        &path,
        &[("authorization", "Bearer invalid")],
        PNG.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn 文件上传节点不符返回403() {
    let world = World::new().await;
    let run = world.run().await;
    let (status, _, bytes) =
        upload(&world.app, run, Uuid::new_v4(), "shot.png", PNG.to_vec()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(bytes.is_empty());
    assert!(!world.disk_file(run, "shot.png").exists());
}

#[tokio::test]
async fn 文件上传拒绝错误魔数无效_utf8_和非法名称() {
    let world = World::new().await;
    let run = world.run().await;
    for (name, bytes) in [
        ("shot.png", "不是图片".as_bytes().to_vec()),
        ("final_page.txt", vec![0xff]),
        ("bad..png", PNG.to_vec()),
        ("file.html", vec![]),
    ] {
        assert_eq!(
            upload(&world.app, run, world.node, name, bytes).await.0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[tokio::test]
async fn 文件上传拒绝超过十兆字节() {
    let world = World::new().await;
    let run = world.run().await;
    let bytes = vec![b'a'; files::MAX_SIZE + 1];
    assert_eq!(
        upload(&world.app, run, world.node, "final_page.txt", bytes)
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn 文件上传原子覆盖幂等且可读回() {
    let world = World::new().await;
    let run = world.run().await;
    let name = "01_after.png";
    let old = [PNG, b"first"].concat();
    let new = [PNG, b"second"].concat();
    assert_eq!(
        upload(&world.app, run, world.node, name, old.clone())
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let disk = world.disk_file(run, name);
    let mut opened_before_overwrite = std::fs::File::open(&disk).unwrap();
    let mut results = Vec::new();
    for bytes in [&new, &new] {
        results.push(upload(&world.app, run, world.node, name, bytes.clone()));
    }
    for (status, _, _) in futures_util::future::join_all(results).await {
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let mut previous = Vec::new();
    opened_before_overwrite.read_to_end(&mut previous).unwrap();
    assert_eq!(previous, old, "已打开的文件仍应读到完整旧内容");
    assert_eq!(
        std::fs::read_dir(disk.parent().unwrap()).unwrap().count(),
        1
    );
    let (status, headers, body) =
        request(&world.app, Method::GET, &file_route(run, name), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), new);
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let records: Vec<(String, i64, String)> =
        sqlx::query_as("select kind, size, sha256 from files where run_id = $1")
            .bind(run)
            .fetch_all(world.state.pool())
            .await
            .unwrap();
    assert_eq!(
        records,
        [(
            "shot".into(),
            new.len() as i64,
            hex::encode(Sha256::digest(&new))
        )]
    );
    assert_eq!(
        upload(&world.app, run, world.node, "01_AFTER.png", PNG.to_vec())
            .await
            .0,
        StatusCode::CONFLICT
    );

    let page = "终态文字";
    assert_eq!(
        upload(
            &world.app,
            run,
            world.node,
            "final_page.txt",
            page.as_bytes().to_vec()
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (status, headers, body) = request(
        &world.app,
        Method::GET,
        &file_route(run, "final_page.txt"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    assert_eq!(text(&body), page);
}

async fn put_index(world: &World, run: Uuid, node: Uuid, segments: Value) -> StatusCode {
    request(
        &world.app, Method::PUT, &format!("/api/runs/{run}/recording-index"),
        &[("authorization", &format!("Bearer {TOKEN}")), ("x-node-id", &node.to_string()), ("content-type", "application/json")],
        json!({"segments": segments}).to_string(),
    ).await.0
}

#[tokio::test]
async fn 录屏验证文件名魔数且有独立的一百五十兆上限() {
    let world = World::new().await;
    let run = world.run().await;
    for (name, body) in [("rec_01.mp4", b"ftypnot-mp4".to_vec()), ("rec_1.mp4", MP4.to_vec()), ("rec_00.mp4", MP4.to_vec())] {
        assert_eq!(upload(&world.app, run, world.node, name, body).await.0, StatusCode::BAD_REQUEST);
    }
    let mut large = MP4.to_vec();
    large.resize(files::MAX_SIZE + 1, 0);
    assert_eq!(upload(&world.app, run, world.node, "rec_01.mp4", large).await.0, StatusCode::NO_CONTENT);
    let path = file_route(run, "rec_02.mp4");
    let (status, _, _) = request(&world.app, Method::PUT, &path, &[
        ("authorization", &format!("Bearer {TOKEN}")),
        ("x-node-id", &world.node.to_string()),
        ("content-length", &(protocol::recording::MAX_RECORDING_SIZE + 1).to_string()),
    ], MP4.to_vec()).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!world.disk_file(run, "rec_02.mp4").exists());
}

#[tokio::test]
async fn 录屏上传和索引拒绝跨节点且不能引用其他run文件() {
    let world = World::new().await;
    let run = world.run().await;
    let other_run = world.run().await;
    let other_node = Uuid::new_v4();
    let segments = json!([{"seq": 1, "file": "rec_01.mp4", "start_epoch_ms": 1700000000000_i64, "duration_ms": 4000}]);
    let index_url = format!("/api/runs/{run}/recording-index");
    assert_eq!(request(&world.app, Method::PUT, &index_url, &[], "{}").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(upload(&world.app, run, other_node, "rec_01.mp4", MP4.to_vec()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(put_index(&world, run, other_node, segments.clone()).await, StatusCode::FORBIDDEN);
    assert_eq!(upload(&world.app, run, world.node, "rec_01.mp4", MP4.to_vec()).await.0, StatusCode::NO_CONTENT);
    assert_eq!(put_index(&world, other_run, world.node, segments).await, StatusCode::CONFLICT);
    let disk = world.disk_file(other_run, "rec_01.mp4");
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    std::fs::write(disk, MP4).unwrap();
    assert_eq!(request(&world.app, Method::GET, &file_route(other_run, "rec_01.mp4"), &[("range", "bytes=0-3")], "").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn 录屏播放支持完整和单区间读取并拒绝非法区间与路径穿越() {
    let world = World::new().await;
    let run = world.run().await;
    let name = "rec_01.mp4";
    let url = file_route(run, name);
    assert_eq!(upload(&world.app, run, world.node, name, MP4.to_vec()).await.0, StatusCode::NO_CONTENT);
    let (status, headers, body) = request(&world.app, Method::GET, &url, &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(headers[header::CONTENT_LENGTH], "16");
    assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(&body[..], MP4);
    for (range, content_range, expected) in [
        ("bytes=4-7", "bytes 4-7/16", &MP4[4..8]),
        ("bytes=10-", "bytes 10-15/16", &MP4[10..]),
        ("bytes=-3", "bytes 13-15/16", &MP4[13..]),
        ("bytes=4-9999999999999999999999999", "bytes 4-15/16", &MP4[4..]),
    ] {
        let (status, headers, body) = request(&world.app, Method::GET, &url, &[("range", range)], "").await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(headers[header::CONTENT_RANGE], content_range);
        assert_eq!(headers[header::CONTENT_LENGTH], expected.len().to_string());
        assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
        assert_eq!(headers[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(&body[..], expected);
    }
    for range in ["bytes=16-", "bytes=8-3", "bytes=1-2,4-5", "bytes=-0", "bytes=x-", "items=0-1"] {
        let (status, headers, body) = request(&world.app, Method::GET, &url, &[("range", range)], "").await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(headers[header::CONTENT_RANGE], "bytes */16");
        assert!(body.is_empty());
    }
    let bad_url = file_route_encoded(run, "../rec_01.mp4", "%2e%2e%2frec_01.mp4");
    assert_eq!(request(&world.app, Method::GET, &bad_url, &[("range", "bytes=0-3")], "").await.0, StatusCode::NOT_FOUND);
    #[cfg(unix)]
    {
        let recording = world.disk_file(run, name);
        let outside = world.temp.root.join("outside.mp4");
        std::fs::rename(&recording, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, recording).unwrap();
        assert_eq!(request(&world.app, Method::GET, &url, &[("range", "bytes=0-3")], "").await.0, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn run详情按段返回录屏索引和步骤开始时间() {
    let world = World::new().await;
    let run_id = world.run().await;
    let pool = world.state.pool();
    runs::claim_next(pool, world.node).await.unwrap().unwrap();
    runs::mark_started(pool, world.node, run_id).await.unwrap();
    let epoch = 1_700_000_000_000_i64;
    for (idx, at_ms) in [(1, epoch + 500), (2, 0)] {
        let step = Step { run_id, idx, at_ms, tool: "tap".into(), args: json!({}), result: json!({}), file_ref: None };
        assert!(runs::record_step(pool, world.node, &step).await.unwrap());
        assert!(!runs::record_step(pool, world.node, &step).await.unwrap());
    }
    for name in ["rec_02.mp4", "rec_01.mp4", "rec_01.mp4"] {
        assert_eq!(upload(&world.app, run_id, world.node, name, MP4.to_vec()).await.0, StatusCode::NO_CONTENT);
    }
    let segments = json!([
        {"seq": 2, "file": "rec_02.mp4", "start_epoch_ms": epoch + 5000, "duration_ms": 500},
        {"seq": 1, "file": "rec_01.mp4", "start_epoch_ms": epoch, "duration_ms": 4999}
    ]);
    for _ in 0..2 {
        assert_eq!(put_index(&world, run_id, world.node, segments.clone()).await, StatusCode::NO_CONTENT);
    }
    let invalid = json!([{"seq": 1, "file": "rec_02.mp4", "start_epoch_ms": epoch, "duration_ms": 9000}]);
    assert_eq!(put_index(&world, run_id, world.node, invalid).await, StatusCode::BAD_REQUEST);
    let (status, _, body) = request(&world.app, Method::GET, &format!("/api/runs/{run_id}"), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let detail = json_body(&body);
    assert_eq!(detail["run_steps"][0]["at_ms"], epoch + 500);
    assert!(detail["run_steps"][1]["at_ms"].is_null());
    assert_eq!(detail["files"], json!([]));
    // 详情返回的录屏地址必须是带 exp 和 sig 的签名地址；签名含过期时间不能整串比较，
    // 先逐条确认前缀和签名参数，再去掉签名部分比较其余字段。
    let mut recordings = detail["recordings"].clone();
    for (item, name) in recordings.as_array_mut().unwrap().iter_mut().zip(["rec_01.mp4", "rec_02.mp4"]) {
        let bare = bare_file_route(run_id, name);
        let url = item["url"].as_str().unwrap().to_string();
        assert!(url.starts_with(&format!("{bare}?exp=")) && url.contains("&sig="), "录屏地址缺少签名：{url}");
        item["url"] = json!(bare);
    }
    assert_eq!(recordings, json!([
        {"seq": 1, "url": bare_file_route(run_id, "rec_01.mp4"), "size": MP4.len(), "start_epoch_ms": epoch, "duration_ms": 4999},
        {"seq": 2, "url": bare_file_route(run_id, "rec_02.mp4"), "size": MP4.len(), "start_epoch_ms": epoch + 5000, "duration_ms": 500}
    ]));
}

#[tokio::test]
async fn 录屏留存按时限和容量预览再清理整次执行且保留其他证据() {
    use crate::recording_retention::prune;

    let world = World::new().await;
    let pool = world.state.pool();
    let data = &world.temp.paths.data;
    let expired = world.run().await;
    let older = world.run().await;
    let newer = world.run().await;
    let active = world.run().await;
    let recent = world.run().await;
    for run in [expired, older, newer, active, recent] {
        assert_eq!(upload(&world.app, run, world.node, "rec_01.mp4", MP4.to_vec()).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(upload(&world.app, expired, world.node, "rec_02.mp4", MP4.to_vec()).await.0, StatusCode::NO_CONTENT);
    assert_eq!(upload(&world.app, expired, world.node, "final_page.txt", b"evidence".to_vec()).await.0, StatusCode::NO_CONTENT);
    for (run, days) in [(expired, 15), (older, 2), (newer, 1), (recent, 0)] {
        runs::cancel(pool, run).await.unwrap();
        sqlx::query("update runs set finished_at = now() - make_interval(days => $2) where id = $1")
            .bind(run).bind(days).execute(pool).await.unwrap();
    }

    let limit = MP4.len() as u64 * 3;
    let preview = prune(pool, data, 14, limit, false).await.unwrap();
    assert_eq!((preview.runs, preview.segments, preview.remaining_bytes), (2, 3, limit));
    assert!(world.disk_file(expired, "rec_02.mp4").exists());
    let actual = prune(pool, data, 14, limit, true).await.unwrap();
    assert_eq!((actual.runs, actual.segments, actual.removed_bytes, actual.remaining_bytes), (2, 3, limit, limit));
    for (run, name) in [(expired, "rec_01.mp4"), (expired, "rec_02.mp4"), (older, "rec_01.mp4")] {
        assert!(!world.disk_file(run, name).exists());
        assert_eq!(request(&world.app, Method::GET, &file_route(run, name), &[], Body::empty()).await.0, StatusCode::NOT_FOUND);
    }
    let detail = request(&world.app, Method::GET, &format!("/api/runs/{expired}"), &[], Body::empty()).await;
    assert_eq!(json_body(&detail.2)["recordings"], json!([]));
    assert_eq!(tokio::fs::read(world.disk_file(expired, "final_page.txt")).await.unwrap(), b"evidence");
    let protected = prune(pool, data, 14, 1, true).await.unwrap();
    assert_eq!(protected.remaining_bytes, MP4.len() as u64 * 2);
    assert!(world.disk_file(active, "rec_01.mp4").exists());
    assert!(world.disk_file(recent, "rec_01.mp4").exists());
    assert_eq!(prune(pool, data, 14, 1, true).await.unwrap().runs, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn 录屏清理拒绝链接和错误数据目录并保留原登记() {
    use crate::recording_retention::prune;

    let world = World::new().await;
    let pool = world.state.pool();
    let data = &world.temp.paths.data;
    let run = world.run().await;
    assert_eq!(upload(&world.app, run, world.node, "rec_01.mp4", MP4.to_vec()).await.0, StatusCode::NO_CONTENT);
    runs::cancel(pool, run).await.unwrap();
    sqlx::query("update runs set finished_at = now() - interval '2 days' where id = $1").bind(run).execute(pool).await.unwrap();
    assert!(prune(pool, &data.join("missing"), 1, 1, true).await.is_err());

    let path = world.disk_file(run, "rec_01.mp4");
    let outside = world.temp.root.join("outside.mp4");
    std::fs::rename(&path, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    assert!(prune(pool, data, 1, 1, true).await.is_err());
    assert_eq!(std::fs::read(outside).unwrap(), MP4);
    assert!(std::fs::symlink_metadata(path).unwrap().is_symlink());
    assert_eq!(prune(pool, data, 1, 1, false).await.unwrap().segments, 1);
}

#[tokio::test]
async fn 文件上传允许终态十分钟内补传() {
    let world = World::new().await;
    let run = world.run().await;
    runs::cancel(world.state.pool(), run).await.unwrap();
    assert_eq!(
        upload(&world.app, run, world.node, "final_page.txt", Vec::new())
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    sqlx::query("update runs set finished_at = now() - interval '11 minutes' where id = $1")
        .bind(run)
        .execute(world.state.pool())
        .await
        .unwrap();
    let (status, _, body) = upload(&world.app, run, world.node, "01_final.png", PNG.to_vec()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.is_empty());
}

#[tokio::test]
async fn 文件上传落盘失败会回滚登记() {
    let world = World::new().await;
    let run = world.run().await;
    let name = "01_after.png";
    let destination = world.disk_file(run, name);
    std::fs::create_dir_all(&destination).unwrap();
    assert_eq!(
        upload(&world.app, run, world.node, name, PNG.to_vec())
            .await
            .0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let count: i64 = sqlx::query_scalar("select count(*) from files where run_id = $1")
        .bind(run)
        .fetch_one(world.state.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        std::fs::read_dir(destination.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn run序列化递归脱敏并保留公开字段() {
    let mut value = json!({
        "nested": [{"LeaseId": "测试数据", "PASSWORD": "测试数据", "target": "选择框"}],
        "value": "描述 {{account.password}} 的操作"
    });
    scrub_fields(&mut value);
    assert_eq!(
        value,
        json!({"nested": [{"target": "选择框"}], "value": "描述 （已脱敏） 的操作"})
    );
}

#[tokio::test]
async fn run详情返回有序步骤与逐条证据并过滤凭证字段() {
    let world = World::new().await;
    let run_id = world.run().await;
    let pool = world.state.pool();
    runs::claim_next(pool, world.node).await.unwrap().unwrap();
    runs::mark_started(pool, world.node, run_id).await.unwrap();
    sqlx::query("update runs set case_spec = jsonb_set(case_spec, '{data}', $2) where id = $1")
        .bind(run_id)
        .bind(json!({"password": "{{account.password}}"}))
        .execute(pool)
        .await
        .unwrap();
    for idx in [2, 1] {
        runs::record_step(pool, world.node, &Step {
            run_id, idx, at_ms: 0, tool: "tap".into(),
            args: json!({"password": "模拟旧数据", "target": "选中", "nested": [{"Lease_ID": "模拟旧数据", "value": "{{account.password}}"}]}),
            result: json!({"new_labels": ["已选中"]}), file_ref: Some("shots/01_after.png".into()),
        }).await.unwrap();
    }
    runs::executor_done(
        pool,
        world.node,
        &ExecutorDone {
            run_id,
            result: Verdict::Uncertain,
            reason: "执行员未看到选中".into(),
            cost: Some(json!({"model": "测试执行模型", "effort": "max", "wall_s": 3.0})),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        upload(&world.app, run_id, world.node, "01_after.png", PNG.to_vec())
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    runs::judge_done(
        pool,
        world.node,
        &JudgeDone {
            cleanup_failed: false,
            run_id,
            final_result: FinalResult::Passed,
            judge_status: JudgeStatus::Completed,
            items: vec![JudgeItem {
                idx: 1,
                verdict: Verdict::Passed,
                evidence: "截图可见选中标记".into(),
                file_refs: ["01_after.png", "step:2", "step:", "step:abc", "step:../x", "step:12345"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            }],
        },
    )
    .await
    .unwrap();
    let (status, _, bytes) = request(
        &world.app,
        Method::GET,
        &format!("/api/runs/{run_id}"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = text(&bytes).to_ascii_lowercase();
    for forbidden in ["password", "lease", "模拟旧数据"] {
        assert!(!body.contains(forbidden));
    }
    let run = json_body(&bytes);
    assert_eq!(run["case_spec"]["steps"], json!(["点击选择框"]));
    assert_eq!(run["case_spec"]["expected"][0]["text"], "出现选中标记");
    assert!(run["case_spec"].get("data").is_none());
    assert_eq!(run["executor_result"], "uncertain");
    assert_eq!(run["executor_reason"], "执行员未看到选中");
    assert_eq!(run["judge_status"], "completed");
    assert_eq!(run["final_result"], "passed");
    assert_eq!(run["judge_items"][0]["file_refs"], json!(["01_after.png", "step:2"]));
    assert_eq!(run["files"], json!(["01_after.png"]));
    assert_eq!(run["cost"]["effort"], "max");
    assert_eq!(run["run_steps"][0]["idx"], 1);
    assert_eq!(run["run_steps"][1]["idx"], 2);
    assert_eq!(
        run["run_steps"][0]["args"]["nested"][0]["value"],
        "（已脱敏）"
    );
    assert_eq!(run["run_steps"][0]["args"]["target"], "选中");
    assert!(run["run_steps"][0]["ts"].is_string());
}

// ---------------------------------------------------------------- 局域网模式的 Host / Origin 规则（纯函数，不需要数据库）

#[test]
fn 默认模式下私有网段ip也被拒绝() {
    for h in ["192.168.1.5:5173", "10.0.0.2", "172.16.3.4:8080"] {
        assert!(!authority_allowed(h, false), "没开局域网模式，{h} 不该通过");
    }
    assert!(authority_allowed("127.0.0.1:5173", false) && authority_allowed("localhost:5173", false) && authority_allowed("[::1]:5173", false));
}

#[test]
fn 局域网模式只放行私有网段ip字面量() {
    for h in ["192.168.1.5", "192.168.1.5:5173", "10.1.2.3:8080", "172.16.0.1", "172.31.255.254:80", "127.0.0.1:1", "localhost"] {
        assert!(authority_allowed(h, true), "{h} 应通过");
    }
    for h in [
        "8.8.8.8:80", "172.15.0.1", "172.32.0.1", "192.169.1.1", "11.0.0.1", // 非私有网段
        "evil.example.com", "evil.example.com:8080", "mac.local", "192.168.1.5.evil.com", // 域名，含「前缀像内网 IP」的域名
        "0xc0.168.1.5", "192.168.01.5", "192.168.1", "192.168.1.5.", "3232235781", // 会被别的解析器当成内网地址的怪写法
        "192.168.1.5:", "192.168.1.5:80x", "user@192.168.1.5", "192.168.1.256", "",
    ] {
        assert!(!authority_allowed(h, true), "{h:?} 不该通过（DNS 重绑定 / 怪写法）");
    }
}

#[test]
fn 局域网模式下origin同样只认私有网段ip() {
    assert!(allowed_origin("http://192.168.1.5:5173", true));
    assert!(allowed_origin("https://10.0.0.2", true));
    assert!(!allowed_origin("http://192.168.1.5:5173", false));
    assert!(!allowed_origin("http://evil.example.com", true), "域名 Origin 任何时候都不行");
    assert!(!allowed_origin("http://8.8.8.8", true));
    assert!(!allowed_origin("ftp://192.168.1.5", true));
}


#[tokio::test]
async fn 页面创建名字_要密码_重名拒绝_库里只存哈希() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let create = |name: &str, password: &str| json!({"name": name, "password": password}).to_string();

    // 创建不需要复核口令
    let (status, _, _) = request(&app, Method::POST, "/api/users", &WRITE_HEADERS, create("小明", "secret-123")).await;
    assert_eq!(status, StatusCode::CREATED);
    let stored: String = sqlx::query_scalar("select password_hash from users where name = '小明'").fetch_one(state.pool()).await.unwrap();
    assert!(stored.starts_with("$argon2") && !stored.contains("secret-123"));

    // 重名 409；名字或密码不合格 400；GET 能列出名字
    let (status, _, _) = request(&app, Method::POST, "/api/users", &WRITE_HEADERS, create("小明", "another-123")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    for (n, p) in [("", "secret-123"), ("带\n换行", "secret-123"), ("小红", "123")] {
        let (status, _, _) = request(&app, Method::POST, "/api/users", &WRITE_HEADERS, create(n, p)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{n:?}/{p:?}");
    }
    let (status, _, body) = request(&app, Method::GET, "/api/users", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("小明"));
}

#[tokio::test]
async fn 创建名字时认领节点_只能认领没主人的_认领不成名字也不创建() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let (free, owned) = (Uuid::new_v4(), Uuid::new_v4());
    let someone: Uuid = sqlx::query_scalar("insert into users (name) values ('别人') returning id").fetch_one(state.pool()).await.unwrap();
    for (id, owner) in [(free, None), (owned, Some(someone))] {
        sqlx::query("insert into nodes (id, caps, online, last_seen, secret_hash, owner_user_id) values ($1, '{}', true, now(), 'x', $2)")
            .bind(id).bind(owner).execute(state.pool()).await.unwrap();
    }
    let body = |name: &str, node: Uuid| json!({"name": name, "password": "secret-123", "claim_node": node}).to_string();

    let (status, _, _) = request(&app, Method::POST, "/api/users", &WRITE_HEADERS, body("小明", owned)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let n: i64 = sqlx::query_scalar("select count(*) from users where name = '小明'").fetch_one(state.pool()).await.unwrap();
    assert_eq!(n, 0, "认领不成，名字不能留下");

    let (status, _, _) = request(&app, Method::POST, "/api/users", &WRITE_HEADERS, body("小明", free)).await;
    assert_eq!(status, StatusCode::CREATED);
    let owner: String = sqlx::query_scalar("select u.name from nodes n join users u on u.id = n.owner_user_id where n.id = $1").bind(free).fetch_one(state.pool()).await.unwrap();
    assert_eq!(owner, "小明");
}

async fn post_credentials(app: &Router, path: &str, name: &str, password: &str) -> (StatusCode, HeaderMap, Bytes) {
    request(app, Method::POST, path, &WRITE_HEADERS, json!({ "name": name, "password": password }).to_string()).await
}

async fn login_token(app: &Router, name: &str, password: &str) -> String {
    let (status, _, body) = post_credentials(app, "/api/login", name, password).await;
    assert_eq!(status, StatusCode::OK);
    json_body(&body)["token"].as_str().unwrap().to_owned()
}

fn session_headers<'a>(name: &'a str, token: Option<&'a str>) -> Vec<(&'static str, &'a str)> {
    let mut headers = review_headers(REVIEW_TOKEN);
    headers.push(("x-user-name", name));
    if let Some(token) = token {
        headers.push(("x-user-token", token));
    }
    headers
}

#[tokio::test]
async fn 页面名字登录_失败提示一致_会话只存摘要且有效一年() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    let wrong = Uuid::new_v4().to_string();
    assert_eq!(post_credentials(&app, "/api/users", "测试用户", &password).await.0, StatusCode::CREATED);
    users::ensure_user(state.pool(), "节点用户").await.unwrap();

    for (name, attempted) in [("不存在", &password), ("节点用户", &password), ("测试用户", &wrong)] {
        let (status, _, body) = post_credentials(&app, "/api/login", name, attempted).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(text(&body) == "名字或密码不对");
    }

    let (status, headers, body) = post_credentials(&app, "/api/login", " 测试用户 ", &password).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let body = json_body(&body);
    assert!(body["name"] == "测试用户" && body.as_object().unwrap().len() == 2);
    let token = body["token"].as_str().unwrap();
    assert!(token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    let (name, stored, active, one_year): (String, String, bool, bool) = sqlx::query_as(
        "select u.name, s.token_hash, s.expires_at > now(), s.expires_at = s.created_at + interval '8760 hours'
         from user_sessions s join users u on u.id = s.user_id",
    ).fetch_one(state.pool()).await.unwrap();
    assert_eq!(name, "测试用户");
    assert!(stored != token && stored == crate::secret_hash(token));
    assert!(active && one_year);
    assert!(login_token(&app, "测试用户", &password).await != token);
}

#[tokio::test]
async fn 登录和管理员强制解除_失败按名字累计_五次后锁定_成功重置() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    let wrong = Uuid::new_v4().to_string();
    for name in ["root", "other"] {
        assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    }
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let force = format!("/api/nodes/{}/force-release", Uuid::new_v4());

    assert_eq!(post_credentials(&app, "/api/login", "root", &wrong).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post_credentials(&app, &force, "root", &password).await.0, StatusCode::NOT_FOUND, "密码验证通过后才查节点");
    for path in ["/api/login", &force, &force, "/api/login", &force] {
        assert_eq!(post_credentials(&app, path, " root ", &wrong).await.0, StatusCode::FORBIDDEN);
    }
    for path in ["/api/login", &force] {
        let (status, _, body) = post_credentials(&app, path, "root", &password).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(text(&body).contains("5 分钟"));
    }
    assert_eq!(post_credentials(&app, "/api/login", "other", &password).await.0, StatusCode::OK);
}

#[tokio::test]
async fn 浏览器发起人_有密码须带同名会话_公开查看和无密码名字照常() {
    let temp = TempPaths::with_config();
    let state = with_token(test_state(config()).await, Some(REVIEW_TOKEN));
    let app = temp.app(state.clone());
    let (node, legacy_node) = (Uuid::new_v4(), Uuid::new_v4());
    let legacy_user = users::ensure_user(state.pool(), "node-user").await.unwrap();
    for (id, owner) in [(node, None), (legacy_node, Some(legacy_user))] {
        sqlx::query("insert into nodes (id, caps, owner_user_id) values ($1, '{}', $2)")
            .bind(id).bind(owner).execute(state.pool()).await.unwrap();
    }
    let password = Uuid::new_v4().to_string();
    let signup = json!({ "name": "测试用户", "password": password, "claim_node": node });
    assert_eq!(request(&app, Method::POST, "/api/users", &WRITE_HEADERS, signup.to_string()).await.0, StatusCode::CREATED);
    assert_eq!(post_credentials(&app, "/api/users", "other", &password).await.0, StatusCode::CREATED);
    let token = login_token(&app, "测试用户", &password).await;
    let other_token = login_token(&app, "other", &password).await;
    let no_session = session_headers(USER_NAME, None);
    let owner_session = session_headers(USER_NAME, Some(&token));
    let release = format!("/api/nodes/{node}/release");

    let roles = format!("/api/nodes/{node}/roles");
    let (status, _, body) = request(&app, Method::GET, &roles, &no_session, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body), json!({ "online": false, "roles": [], "mine": false, "name_problem": users::NEED_LOGIN_MESSAGE, "unowned": false }));
    let (status, _, body) = request(&app, Method::GET, &roles, &owner_session, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["mine"], true);

    for (path, body) in [
        (release.clone(), "{}".into()),
        (CREATE_ROUTE.into(), payload(node, &["TC-04"]).to_string()),
        (format!("/api/modules/{}/approve-reviewed", Uuid::new_v4()), "{}".into()),
        (format!("/api/scripts/{}/regress", Uuid::new_v4()), json!({ "node_id": node }).to_string()),
        ("/api/admin/messages".into(), json!({ "message": "你好" }).to_string()),
    ] {
        let (status, _, body) = request(&app, Method::POST, &path, &no_session, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(text(&body) == users::NEED_LOGIN_MESSAGE);
    }
    let (status, _, body) = request(&app, Method::POST, &release, &session_headers(USER_NAME, Some(&other_token)), "{}").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(text(&body) == users::NEED_LOGIN_MESSAGE);
    assert_eq!(request(&app, Method::POST, &release, &owner_session, "{}").await.0, StatusCode::NO_CONTENT);

    let legacy_release = format!("/api/nodes/{legacy_node}/release");
    assert_eq!(request(&app, Method::POST, &legacy_release, &session_headers("node-user", None), "{}").await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn 会话注销和过期后都不能再用() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let name = "browser-user";
    let password = Uuid::new_v4().to_string();
    assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    let token = login_token(&app, name, &password).await;
    let another = login_token(&app, name, &password).await;
    let signed_in = session_headers(name, Some(&token));
    let other_session = session_headers(name, Some(&another));
    assert_eq!(request(&app, Method::GET, "/api/admin/chat", &signed_in, "").await.0, StatusCode::OK);
    for _ in 0..2 {
        assert_eq!(request(&app, Method::POST, "/api/logout", &signed_in, "{}").await.0, StatusCode::NO_CONTENT);
    }
    let (status, _, body) = request(&app, Method::GET, "/api/admin/chat", &signed_in, "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(text(&body) == users::NEED_LOGIN_MESSAGE);
    assert_eq!(request(&app, Method::GET, "/api/admin/chat", &other_session, "").await.0, StatusCode::OK);

    sqlx::query("update user_sessions set expires_at = now() - interval '1 second' where token_hash = $1")
        .bind(crate::secret_hash(&another)).execute(state.pool()).await.unwrap();
    let dismiss = format!("/api/admin/proposals/{}/dismiss", Uuid::new_v4());
    let (status, _, body) = request(&app, Method::POST, &dismiss, &other_session, "{}").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(text(&body) == users::NEED_LOGIN_MESSAGE);
}

#[tokio::test]
async fn 解除节点绑定_只有主人能解除_解除后没有主人() {
    let temp = TempPaths::with_config();
    let state = with_token(test_state(config()).await, Some(REVIEW_TOKEN));
    let app = temp.app(state.clone());
    let node = Uuid::new_v4();
    let owner: Uuid = sqlx::query_scalar("insert into users (name) values ('测试用户') returning id").fetch_one(state.pool()).await.unwrap();
    sqlx::query("insert into users (name) values ('别人')").execute(state.pool()).await.unwrap();
    sqlx::query("insert into nodes (id, caps, online, last_seen, secret_hash, owner_user_id) values ($1, '{}', true, now(), 'x', $2)")
        .bind(node).bind(owner).execute(state.pool()).await.unwrap();
    let path = format!("/api/nodes/{node}/release");
    let as_user = |name: &'static str| {
        let mut h = review_headers(REVIEW_TOKEN);
        h.push(("x-user-name", name));
        h
    };

    // 不是主人（别人 / 没填名字）：拒绝，绑定不变
    for headers in [as_user("%E5%88%AB%E4%BA%BA"), review_headers(REVIEW_TOKEN)] {
        let (status, _, _) = request(&app, Method::POST, &path, &headers, "{}").await;
        assert!(status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED, "{status}");
    }
    let still: Option<Uuid> = sqlx::query_scalar("select owner_user_id from nodes where id = $1").bind(node).fetch_one(state.pool()).await.unwrap();
    assert_eq!(still, Some(owner));

    // 主人解除成功
    let (status, _, _) = request(&app, Method::POST, &path, &as_user(USER_NAME), "{}").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let after: Option<Uuid> = sqlx::query_scalar("select owner_user_id from nodes where id = $1").bind(node).fetch_one(state.pool()).await.unwrap();
    assert_eq!(after, None);
}

#[tokio::test]
async fn 管理员强制解除节点绑定_要管理员账号和密码_不是主人也行() {
    let temp = TempPaths::with_config();
    let state = with_token(test_state(config()).await, Some(REVIEW_TOKEN));
    let app = temp.app(state.clone());
    let node = Uuid::new_v4();
    let owner: Uuid = sqlx::query_scalar("insert into users (name) values ('别人') returning id").fetch_one(state.pool()).await.unwrap();
    sqlx::query("insert into nodes (id, caps, online, last_seen, secret_hash, owner_user_id) values ($1, '{}', false, now(), 'x', $2)")
        .bind(node).bind(owner).execute(state.pool()).await.unwrap();
    // 管理员 = 页面创建的名字 + is_admin（由运行服务端的人设置）；普通名字即使密码对也不行
    let (s1, _, _) = request(&app, Method::POST, "/api/users", &WRITE_HEADERS, json!({"name": "root", "password": "right-pass1"}).to_string()).await;
    let (s2, _, _) = request(&app, Method::POST, "/api/users", &WRITE_HEADERS, json!({"name": "normal", "password": "right-pass1"}).to_string()).await;
    assert_eq!((s1, s2), (StatusCode::CREATED, StatusCode::CREATED));
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let path = format!("/api/nodes/{node}/force-release");
    let try_as = |name: &str, password: &str| json!({"name": name, "password": password}).to_string();

    for (n, p) in [("root", "wrong-pass1"), ("normal", "right-pass1"), ("nobody", "right-pass1")] {
        let (status, _, _) = request(&app, Method::POST, &path, &WRITE_HEADERS, try_as(n, p)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{n}");
    }
    let still: Option<Uuid> = sqlx::query_scalar("select owner_user_id from nodes where id = $1").bind(node).fetch_one(state.pool()).await.unwrap();
    assert_eq!(still, Some(owner));

    let (status, _, _) = request(&app, Method::POST, "/api/nodes/00000000-0000-0000-0000-000000000000/force-release", &WRITE_HEADERS, try_as("root", "right-pass1")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = request(&app, Method::POST, &path, &WRITE_HEADERS, try_as("root", "right-pass1")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let after: Option<Uuid> = sqlx::query_scalar("select owner_user_id from nodes where id = $1").bind(node).fetch_one(state.pool()).await.unwrap();
    assert_eq!(after, None);
}

#[tokio::test]
async fn 认领节点_没主人才能认领_别人的不能抢_要先说明是谁() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let (free, taken) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("insert into users (name) values ('测试用户')").execute(state.pool()).await.unwrap();
    let other: Uuid = sqlx::query_scalar("insert into users (name) values ('别人') returning id").fetch_one(state.pool()).await.unwrap();
    for (id, owner) in [(free, None), (taken, Some(other))] {
        sqlx::query("insert into nodes (id, caps, online, last_seen, secret_hash, owner_user_id) values ($1, '{}', true, now(), 'x', $2)")
            .bind(id).bind(owner).execute(state.pool()).await.unwrap();
    }
    let mut me = WRITE_HEADERS.to_vec();
    me.push(("x-user-name", USER_NAME));
    let free_path = format!("/api/nodes/{free}/claim");

    // 没说明是谁：401，节点仍没主人
    let (status, _, _) = request(&app, Method::POST, &free_path, &WRITE_HEADERS, "{}").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // 查看时告诉前端「没有主人，可认领」
    let (_, _, body) = request(&app, Method::GET, &format!("/api/nodes/{free}/roles"), &[("x-user-name", USER_NAME)], "").await;
    assert!(String::from_utf8_lossy(&body).contains("\"unowned\":true"), "{}", String::from_utf8_lossy(&body));
    // 认领成功，再认领一次也成功（已经是自己的）
    for _ in 0..2 {
        let (status, _, _) = request(&app, Method::POST, &free_path, &me, "{}").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    // 别人的节点不能抢
    let (status, _, _) = request(&app, Method::POST, &format!("/api/nodes/{taken}/claim"), &me, "{}").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let owner: Uuid = sqlx::query_scalar("select owner_user_id from nodes where id = $1").bind(taken).fetch_one(state.pool()).await.unwrap();
    assert_eq!(owner, other);
}

#[tokio::test]
async fn 每个岗位最多三个角色() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    let post = |roles: Vec<Value>| {
        let mut headers = review_headers(REVIEW_TOKEN);
        headers.push(("x-user-name", USER_NAME));
        let (app, path) = (world.app.clone(), path.clone());
        async move { request(&app, Method::POST, &path, &headers, set_roles_body(json!(roles))).await }
    };
    let judge = |id: &str| role_json(id, "judge", "agy", "m");
    // 3 个判定员：校验通过（节点离线所以 409）；4 个：直接 400
    let (status, _, bytes) = post(vec![role_json("e", "executor", "codex_exec", "m"), judge("j1"), judge("j2"), judge("j3")]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{}", text(&bytes));
    let (status, _, bytes) = post(vec![role_json("e", "executor", "codex_exec", "m"), judge("j1"), judge("j2"), judge("j3"), judge("j4")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{}", text(&bytes));
}

#[tokio::test]
async fn 参数配置_一级列表能搜索分页_二级详情带配置项() {
    let world = World::new().await;
    // 所有人都能看，不需要身份
    let (status, headers, bytes) = request(&world.app, Method::GET, "/api/configs", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let all = json_body(&bytes);
    assert_eq!(all["total"], 10);
    let codes: Vec<_> = all["rows"].as_array().unwrap().iter().map(|r| r["code"].as_str().unwrap().to_string()).collect();
    assert_eq!(codes, ["role_limit", "device_retry", "stuck_detect", "account_identity", "casegen", "account_source", "group_roster", "feishu", "roles", "openai"]);
    assert_eq!(all["rows"][0]["item_count"], 5);
    // 用户类型只建类型、不预置任何选项：全由管理员在配置里添加；用户来源预置自然用户、投流用户
    assert_eq!(all["rows"][3]["item_count"], 0);
    assert_eq!(all["rows"][5]["item_count"], 2);

    // 按编码、名称搜索；% 和 _ 当普通字符，不当通配符
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/configs?code=retry", &[], "").await;
    assert_eq!(json_body(&bytes)["total"], 1);
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/configs?name=%E5%8D%A1%E4%BD%8F", &[], "").await;
    assert_eq!(json_body(&bytes)["rows"][0]["code"], "stuck_detect");
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/configs?code=%25", &[], "").await;
    assert_eq!(json_body(&bytes)["total"], 0, "% 不是通配符");

    // 分页：每页 2 条，共 10 条，第 2 页有 2 条；每页条数超上限会被收到 100
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/configs?page=2&page_size=2", &[], "").await;
    let page = json_body(&bytes);
    assert_eq!((page["total"].clone(), page["rows"].as_array().unwrap().len()), (json!(10), 2));
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/configs?page_size=100000", &[], "").await;
    assert_eq!(json_body(&bytes)["page_size"], 100);

    // 二级详情：类型 + 配置项（按排序），配置项分页
    let (status, _, bytes) = request(&world.app, Method::GET, "/api/configs/role_limit", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let detail = json_body(&bytes);
    assert_eq!(detail["type"]["name"], "岗位角色上限");
    assert_eq!(detail["items"]["total"], 5);
    let first = &detail["items"]["rows"][0];
    assert_eq!((first["code"].clone(), first["value"].clone()), (json!("executor"), json!("3")));
    let (_, _, bytes) = request(&world.app, Method::GET, "/api/configs/role_limit?page=2&page_size=3", &[], "").await;
    assert_eq!(json_body(&bytes)["items"]["rows"].as_array().unwrap().len(), 2);

    // 不存在的类型：404
    let (status, _, _) = request(&world.app, Method::GET, "/api/configs/nope", &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn 参数配置_只有登录的管理员能改_值里不能有密码或密钥() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    for name in ["root", "other"] {
        assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    }
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let (admin_token, other_token) = (login_token(&app, "root", &password).await, login_token(&app, "other", &password).await);
    let post = |path: &'static str, body: Value, name: &'static str, token: Option<String>| {
        let app = app.clone();
        async move {
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", name));
            if let Some(token) = token.as_deref() {
                headers.push(("x-user-token", token));
            }
            let (status, _, bytes) = request(&app, Method::POST, path, &headers, body.to_string()).await;
            (status, bytes)
        }
    };
    let admin = |path, body| post(path, body, "root", Some(admin_token.clone()));
    let new_type = json!({"name": "测试类型", "code": "demo_type", "remark": "给测试用"});

    // 没身份、普通名字、管理员名字没带会话：一律 403，什么都没写进去
    for (name, token) in [("", None), ("other", Some(other_token.clone())), ("root", None)] {
        let (status, _) = post("/api/configs", new_type.clone(), if name.is_empty() { "nobody" } else { name }, token).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}");
    }
    // 列表告诉页面能不能写
    let get_can_write = |name: &'static str, token: Option<String>| {
        let app = app.clone();
        async move {
            let mut headers = vec![("x-user-name", name)];
            if let Some(t) = token.as_deref() { headers.push(("x-user-token", t)); }
            let (_, _, bytes) = request(&app, Method::GET, "/api/configs", &headers, "").await;
            json_body(&bytes)["can_write"].as_bool().unwrap()
        }
    };
    assert!(!get_can_write("other", Some(other_token.clone())).await);
    assert!(get_can_write("root", Some(admin_token.clone())).await);

    // 管理员新增类型；编码格式不对 400、重复 409
    assert_eq!(admin("/api/configs", new_type.clone()).await.0, StatusCode::CREATED);
    assert_eq!(admin("/api/configs", new_type.clone()).await.0, StatusCode::CONFLICT);
    assert_eq!(admin("/api/configs", json!({"name": "x", "code": "Bad-Code"})).await.0, StatusCode::BAD_REQUEST);

    // 新增配置项；值或备注像密码、密钥一律拒绝
    let item = |value: &str, remark: &str| json!({"name": "上限", "code": "max_n", "value": value, "remark": remark, "sort": 1});
    for (value, remark) in [("password=abc", ""), ("5", "api_key 放这里"), ("sk-abcdefghijklmnopqrstuv", ""), ("AKIAABCDEFGHIJKLMNOP", "")] {
        let (status, body) = admin("/api/configs/demo_type/items", item(value, remark)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value} {remark}");
        assert!(text(&body).contains("不能出现密码或 API Key"));
    }
    let (status, body) = admin("/api/configs/demo_type/items", item("5", "")).await;
    assert_eq!(status, StatusCode::CREATED);
    let item_id = json_body(&body)["id"].as_i64().unwrap();
    assert_eq!(admin("/api/configs/demo_type/items", item("6", "")).await.0, StatusCode::CONFLICT, "同类型下编码唯一");

    // 修改配置项（编码不变）和停用
    let update = format!("/api/configs/demo_type/items/{item_id}/update");
    let update: &'static str = Box::leak(update.into_boxed_str());
    assert_eq!(admin(update, json!({"name": "上限", "value": "7", "status": "disabled"})).await.0, StatusCode::NO_CONTENT);
    let (_, _, bytes) = request(&app, Method::GET, "/api/configs/demo_type", &[], "").await;
    let row = json_body(&bytes)["items"]["rows"][0].clone();
    assert_eq!((row["value"].clone(), row["status"].clone(), row["code"].clone(), row["updated_by"].clone()), (json!("7"), json!("disabled"), json!("max_n"), json!("root")));

    // 类型下还有配置项不能删；清空后能删
    assert_eq!(admin("/api/configs/demo_type/delete", json!({})).await.0, StatusCode::CONFLICT);
    let delete: &'static str = Box::leak(format!("/api/configs/demo_type/items/{item_id}/delete").into_boxed_str());
    assert_eq!(admin(delete, json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(delete, json!({})).await.0, StatusCode::NOT_FOUND);
    assert_eq!(admin("/api/configs/demo_type/delete", json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin("/api/configs/demo_type/update", json!({"name": "x"})).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn 账号身份_只能用参数配置里的身份_账号列表不含凭证_被引用的身份不能删() {
    let temp = TempPaths::with_config();
    let state = crate::test_support::test_state_with_accounts(config(), Some(crate::accounts::AccountKey::from_hex(&"ab".repeat(32)).unwrap()), "debug").await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    for name in ["root", "other"] {
        assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    }
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let (admin_token, other_token) = (login_token(&app, "root", &password).await, login_token(&app, "other", &password).await);
    let post = |path: String, body: Value, name: &'static str, token: String| {
        let app = app.clone();
        async move {
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", name));
            headers.push(("x-user-token", token.as_str()));
            let (status, _, bytes) = request(&app, Method::POST, &path, &headers, body.to_string()).await;
            (status, bytes)
        }
    };
    let admin = |path: String, body: Value| post(path, body, "root", admin_token.clone());

    // 导入一个带用户名密码的账号：身份为空
    let key = crate::accounts::AccountKey::from_hex(&"ab".repeat(32)).unwrap();
    crate::accounts::import_accounts(
        state.pool(), &key, "身份项目", "debug",
        &[crate::accounts::NewAccount { username: "synthetic-user@x.invalid".into(), password: "synthetic-pass-9!".into(), nickname: "合成昵称".into(), tags: vec![], device_serial: None, identities: vec![] }],
    )
    .await
    .unwrap();

    // 账号列表：用户名明文，密码只说「已配置」，密码和密文永远不出现
    let (status, _, bytes) = request(&app, Method::GET, "/api/account-pool", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let body = text(&bytes);
    for leaked in ["synthetic-pass", "_enc", "\"password\""] {
        assert!(!body.contains(leaked), "账号列表不能带出 {leaked}");
    }
    assert_eq!(json_body(&bytes)[0]["password_set"], json!(true));
    assert_eq!(json_body(&bytes)[0]["username"], json!("synthetic-user@x.invalid"), "用户名明文展示");
    let id = json_body(&bytes)[0]["id"].as_str().unwrap().to_string();
    let path = format!("/api/account-pool/{id}/identities");

    // 配置里还没有任何身份：谁也不能把账号设成某个身份（不写死身份）
    assert_eq!(admin(path.clone(), json!({"identities": ["host"]})).await.0, StatusCode::BAD_REQUEST);

    // 管理员在参数配置里加身份后才能选；普通名字改不了
    let item = json!({"name": "主播", "code": "host", "value": "host"});
    assert_eq!(admin("/api/configs/account_identity/items".into(), item).await.0, StatusCode::CREATED);
    assert_eq!(post(path.clone(), json!({"identities": ["host"]}), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(admin(path.clone(), json!({"identities": ["host"]})).await.0, StatusCode::NO_CONTENT);
    let (_, _, bytes) = request(&app, Method::GET, "/api/account-pool", &[], "").await;
    assert_eq!(json_body(&bytes)[0]["identities"], json!(["host"]));
    // 一个账号可以有多个身份（主播兼公会长）；去重、必须都在配置里
    let guild = json!({"name": "公会长", "code": "guild", "value": "guild"});
    assert_eq!(admin("/api/configs/account_identity/items".into(), guild).await.0, StatusCode::CREATED);
    assert_eq!(admin(path.clone(), json!({"identities": ["host", "guild", "host"]})).await.0, StatusCode::NO_CONTENT);
    let (_, _, bytes) = request(&app, Method::GET, "/api/account-pool", &[], "").await;
    assert_eq!(json_body(&bytes)[0]["identities"], json!(["guild", "host"]));
    assert_eq!(admin(path.clone(), json!({"identities": ["host", "ghost"]})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(admin(path.clone(), json!({"identities": ["host"]})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(format!("/api/account-pool/{}/identities", Uuid::new_v4()), json!({"identities": []})).await.0, StatusCode::NOT_FOUND);

    // 身份还被账号用着：不能删、不能停用
    let (_, _, bytes) = request(&app, Method::GET, "/api/configs/account_identity", &[], "").await;
    let item_id = json_body(&bytes)["items"]["rows"].as_array().unwrap().iter().find(|r| r["code"] == "host").unwrap()["id"].as_i64().unwrap();
    let delete = format!("/api/configs/account_identity/items/{item_id}/delete");
    let update = format!("/api/configs/account_identity/items/{item_id}/update");
    assert_eq!(admin(delete.clone(), json!({})).await.0, StatusCode::CONFLICT);
    assert_eq!(admin(update, json!({"name": "主播", "value": "host", "status": "disabled"})).await.0, StatusCode::CONFLICT);

    // 清掉账号上的身份后就能删
    assert_eq!(admin(path, json!({"identities": []})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(delete, json!({})).await.0, StatusCode::NO_CONTENT);

    // 账号类型（自然用户 / 投流用户）：来自参数配置，迁移已预置 natural / ad；只有管理员能改
    let source_path = format!("/api/account-pool/{id}/source");
    assert_eq!(json_body(&request(&app, Method::GET, "/api/account-pool", &[], "").await.2)[0]["source"], json!(null), "默认没标类型");
    assert_eq!(post(source_path.clone(), json!({"source": "ad"}), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(admin(source_path.clone(), json!({"source": "没有的类型"})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(admin(source_path.clone(), json!({"source": "ad"})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(json_body(&request(&app, Method::GET, "/api/account-pool", &[], "").await.2)[0]["source"], json!("ad"));
    assert_eq!(admin(format!("/api/account-pool/{}/source", Uuid::new_v4()), json!({"source": null})).await.0, StatusCode::NOT_FOUND);
    // 类型还被账号用着：不能删
    let (_, _, bytes) = request(&app, Method::GET, "/api/configs/account_source", &[], "").await;
    let ad_id = json_body(&bytes)["items"]["rows"].as_array().unwrap().iter().find(|r| r["code"] == "ad").unwrap()["id"].as_i64().unwrap();
    assert_eq!(admin(format!("/api/configs/account_source/items/{ad_id}/delete"), json!({})).await.0, StatusCode::CONFLICT);
    assert_eq!(admin(source_path, json!({"source": null})).await.0, StatusCode::NO_CONTENT);

    // 新增账号、改密码、删账号：只有管理员；密码只写不回显
    let create = json!({"username": "guild-1@x.invalid", "password": "pw-new-1!", "identities": [], "source": "natural"});
    assert_eq!(post("/api/account-pool".into(), create.clone(), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(admin("/api/account-pool".into(), json!({"username": " ", "password": "x"})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(admin("/api/account-pool".into(), json!({"username": "a@x.invalid", "password": "x", "identities": ["没有的身份"]})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(admin("/api/account-pool".into(), create.clone()).await.0, StatusCode::CREATED);
    // 用户名不能重复：同名（前后空格不算）直接拒绝，原账号的密码和身份保持不变
    let dup = json!({"username": " guild-1@x.invalid ", "password": "pw-other", "identities": []});
    assert_eq!(admin("/api/account-pool".into(), dup).await.0, StatusCode::CONFLICT);
    assert_eq!(admin("/api/account-pool".into(), json!({"username": "synthetic-user@x.invalid", "password": "pw-other"})).await.0, StatusCode::CONFLICT, "导入的老账号同名也不能重复");
    let (_, _, bytes) = request(&app, Method::GET, "/api/account-pool", &[], "").await;
    let rows = json_body(&bytes);
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert!(rows.as_array().unwrap().iter().any(|r| r["username"] == json!("guild-1@x.invalid") && r["source"] == json!("natural")), "新增时可以直接选类型");
    assert!(!text(&bytes).contains("pw-new-1"));
    let new_id = rows.as_array().unwrap().iter().find(|r| r["username"] == json!("guild-1@x.invalid")).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(post(format!("/api/account-pool/{new_id}/password"), json!({"password": "pw-2"}), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(admin(format!("/api/account-pool/{new_id}/password"), json!({"password": " "})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(admin(format!("/api/account-pool/{new_id}/password"), json!({"password": "pw-2"})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(format!("/api/account-pool/{}/password", Uuid::new_v4()), json!({"password": "pw-2"})).await.0, StatusCode::NOT_FOUND);
    // 取出来的密码确实换成了新的
    let (stored,): (Vec<u8>,) = sqlx::query_as("select password_enc from test_accounts where id = $1").bind(Uuid::parse_str(&new_id).unwrap()).fetch_one(state.pool()).await.unwrap();
    assert_eq!(crate::accounts::decrypt(&key, Uuid::parse_str(&new_id).unwrap(), &stored).unwrap(), "pw-2");
    assert_eq!(post(format!("/api/account-pool/{new_id}/delete"), json!({}), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(admin(format!("/api/account-pool/{new_id}/delete"), json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(format!("/api/account-pool/{new_id}/delete"), json!({})).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn 参数配置_岗位上限读配置_写坏了用默认值() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    let post = |roles: Vec<Value>| {
        let mut headers = review_headers(REVIEW_TOKEN);
        headers.push(("x-user-name", USER_NAME));
        let (app, path) = (world.app.clone(), path.clone());
        async move { request(&app, Method::POST, &path, &headers, set_roles_body(json!(roles))).await.0 }
    };
    let judge = |id: &str| role_json(id, "judge", "agy", "m");
    let base = |judges: &[&str]| {
        let mut v = vec![role_json("e", "executor", "codex_exec", "m")];
        v.extend(judges.iter().map(|id| judge(id)));
        v
    };
    let pool = world.state.pool();
    // 判定员上限改成 1：两个判定员 400，一个放行（节点离线 409）
    sqlx::query("update config_items set value = '1' where code = 'judge'").execute(pool).await.unwrap();
    assert_eq!(post(base(&["j1", "j2"])).await, StatusCode::BAD_REQUEST);
    assert_eq!(post(base(&["j1"])).await, StatusCode::CONFLICT);
    // 改成 4：四个放行
    sqlx::query("update config_items set value = '4' where code = 'judge'").execute(pool).await.unwrap();
    assert_eq!(post(base(&["j1", "j2", "j3", "j4"])).await, StatusCode::CONFLICT);
    // 值写坏了、类型停用：回到默认 3
    sqlx::query("update config_items set value = 'abc' where code = 'judge'").execute(pool).await.unwrap();
    assert_eq!(post(base(&["j1", "j2", "j3", "j4"])).await, StatusCode::BAD_REQUEST);
    assert_eq!(post(base(&["j1", "j2", "j3"])).await, StatusCode::CONFLICT);
    sqlx::query("update config_items set value = '1' where code = 'judge'").execute(pool).await.unwrap();
    sqlx::query("update config_types set status = 'disabled' where code = 'role_limit'").execute(pool).await.unwrap();
    assert_eq!(post(base(&["j1", "j2", "j3"])).await, StatusCode::CONFLICT);
}

#[tokio::test]
async fn 参数配置_导入导出_整体校验_跳过或覆盖() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    for name in ["root", "other"] {
        assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    }
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let (admin_token, other_token) = (login_token(&app, "root", &password).await, login_token(&app, "other", &password).await);
    let import = |name: &'static str, token: String, body: Value| {
        let app = app.clone();
        async move {
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", name));
            headers.push(("x-user-token", token.as_str()));
            let (status, _, bytes) = request(&app, Method::POST, "/api/configs/import", &headers, body.to_string()).await;
            (status, bytes)
        }
    };
    let doc = |value: &str| json!({"types": [{"name": "导入类型", "code": "imp_type", "items": [{"name": "项", "code": "item_a", "value": value}]}]});

    // 导出：所有人能看，带种子数据；也是导入模板
    let (status, _, bytes) = request(&app, Method::GET, "/api/configs/export", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let exported = json_body(&bytes);
    assert_eq!(exported["types"][0]["code"], "role_limit");
    assert_eq!(exported["types"][0]["items"].as_array().unwrap().len(), 5);

    // 不是管理员：403
    assert_eq!(import("other", other_token, json!({"mode": "skip", "document": doc("1")})).await.0, StatusCode::FORBIDDEN);

    // 管理员导入：新建 1 个类型和 1 个配置项
    let (status, body) = import("root", admin_token.clone(), json!({"mode": "skip", "document": doc("1")})).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&body));
    let r = json_body(&body);
    assert_eq!((r["created_types"].clone(), r["created_items"].clone()), (json!(1), json!(1)));

    // 再导入同样编码：跳过不改；覆盖才改值
    let (_, body) = import("root", admin_token.clone(), json!({"mode": "skip", "document": doc("2")})).await;
    let r = json_body(&body);
    assert_eq!((r["skipped_types"].clone(), r["skipped_items"].clone(), r["created_items"].clone()), (json!(1), json!(1), json!(0)));
    let value = |app: Router| async move {
        let (_, _, bytes) = request(&app, Method::GET, "/api/configs/imp_type", &[], "").await;
        json_body(&bytes)["items"]["rows"][0]["value"].as_str().unwrap().to_string()
    };
    assert_eq!(value(app.clone()).await, "1");
    let (_, body) = import("root", admin_token.clone(), json!({"mode": "overwrite", "document": doc("2")})).await;
    assert_eq!(json_body(&body)["updated_items"], 1);
    assert_eq!(value(app.clone()).await, "2");

    // 整体校验：一条像密钥，整个文件都不写（包括前面合格的新类型），并说明是哪一条
    let bad_doc = json!({"types": [
        {"name": "好的", "code": "good_type", "items": []},
        {"name": "坏的", "code": "bad_type", "items": [{"name": "k", "code": "key_a", "value": "sk-abcdefghijklmnopqrstuv"}]},
    ]});
    let (status, body) = import("root", admin_token.clone(), json!({"mode": "skip", "document": bad_doc})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&body).contains("bad_type") && text(&body).contains("key_a"), "{}", text(&body));
    let (status, _, _) = request(&app, Method::GET, "/api/configs/good_type", &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "校验失败不能写入任何东西");

    // 文件里编码重复、保留编码、方式不对：都是 400
    for document in [
        json!({"types": [{"name": "a", "code": "dup_type"}, {"name": "b", "code": "dup_type"}]}),
        json!({"types": [{"name": "a", "code": "export"}]}),
        json!({"types": []}),
    ] {
        assert_eq!(import("root", admin_token.clone(), json!({"mode": "skip", "document": document})).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(import("root", admin_token, json!({"mode": "merge", "document": doc("1")})).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn 参数配置_节点运行参数读配置_已知配置写入时就限制取值() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let pool = state.pool();
    let password = Uuid::new_v4().to_string();
    assert_eq!(post_credentials(&app, "/api/users", "root", &password).await.0, StatusCode::CREATED);
    sqlx::query("update users set is_admin = true where name = 'root'").execute(pool).await.unwrap();
    let token = login_token(&app, "root", &password).await;

    // 种子就是默认值
    assert_eq!(crate::configs::runtime_params(pool).await, protocol::SetParams::default());

    // 管理员改：重试 2 次、卡住 5 次、保留 12 条 → 节点参数跟着变
    let update = |item_code: &'static str, type_code: &'static str, value: &'static str| {
        let (app, token) = (app.clone(), token.clone());
        let pool = pool.clone();
        async move {
            let id: i64 = sqlx::query_scalar("select i.id from config_items i join config_types t on t.id = i.type_id where t.code = $1 and i.code = $2")
                .bind(type_code).bind(item_code).fetch_one(&pool).await.unwrap();
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", "root"));
            headers.push(("x-user-token", token.as_str()));
            let path = format!("/api/configs/{type_code}/items/{id}/update");
            let (status, _, bytes) = request(&app, Method::POST, &path, &headers, json!({"name": "x", "value": value}).to_string()).await;
            (status, text(&bytes).to_string())
        }
    };
    assert_eq!(update("max_attempts", "device_retry", "2").await.0, StatusCode::NO_CONTENT);
    assert_eq!(update("stuck_n", "stuck_detect", "5").await.0, StatusCode::NO_CONTENT);
    assert_eq!(update("keep", "stuck_detect", "12").await.0, StatusCode::NO_CONTENT);
    assert_eq!(crate::configs::runtime_params(pool).await, protocol::SetParams { device_retry: 2, stuck_n: 5, stuck_keep: 12, casegen_timeout_s: 1800 });

    // 重试次数超过项目规则的 3 次、不是整数、卡住次数太小：写入时就 400，库里不变
    for (item, ty, value) in [("max_attempts", "device_retry", "4"), ("max_attempts", "device_retry", "abc"), ("stuck_n", "stuck_detect", "1"), ("judge", "role_limit", "0")] {
        let (status, message) = update(item, ty, value).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{item}={value}");
        assert!(message.contains("整数"), "{message}");
    }
    assert_eq!(crate::configs::runtime_params(pool).await.device_retry, 2);

    // 绕过接口直接写坏数据库、或停用类型：读取时仍然收进范围 / 回到默认，重试永远不超过 3
    sqlx::query("update config_items set value = '99' where code = 'max_attempts'").execute(pool).await.unwrap();
    assert_eq!(crate::configs::runtime_params(pool).await.device_retry, 3);
    sqlx::query("update config_items set value = '1' where code = 'keep'").execute(pool).await.unwrap();
    let params = crate::configs::runtime_params(pool).await;
    assert!(params.stuck_keep >= params.stuck_n, "{params:?}");
    sqlx::query("update config_types set status = 'disabled' where code = 'stuck_detect'").execute(pool).await.unwrap();
    assert_eq!(crate::configs::runtime_params(pool).await.stuck_n, 3, "类型停用回到默认");
}

#[tokio::test]
async fn 参数配置_流程模板的值要是岗位到角色名的_json() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    assert_eq!(post_credentials(&app, "/api/users", "root", &password).await.0, StatusCode::CREATED);
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let token = login_token(&app, "root", &password).await;
    let post = |path: &'static str, body: Value| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", "root"));
            headers.push(("x-user-token", token.as_str()));
            request(&app, Method::POST, path, &headers, body.to_string()).await.0
        }
    };
    assert_eq!(post("/api/configs", json!({"name": "流程模板", "code": "flow_template"})).await, StatusCode::CREATED);
    let item = |code: &str, value: &str| json!({"name": "流程", "code": code, "value": value});
    // 合法：岗位只能是 executor / judge / case_writer / planner，角色名非空
    assert_eq!(post("/api/configs/flow_template/items", item("ok_flow", r#"{"case_writer":"用例","judge":"找茬"}"#)).await, StatusCode::CREATED);
    // 一个岗位可以配多个角色（名字列表），UI 走查岗位也一样；同一岗位里名字不能重复、不能是空列表
    assert_eq!(post("/api/configs/flow_template/items", item("multi_flow", r#"{"case_writer":["用例1","用例2","用例3"],"judge":["找茬"],"ui_review":["走查甲","走查乙"]}"#)).await, StatusCode::CREATED);
    // 不合法：不是 JSON、不是对象、空对象、未知岗位、角色名为空或不是字符串
    for (n, value) in ["不是json", "[1,2]", "{}", r#"{"boss":"x"}"#, r#"{"judge":""}"#, r#"{"judge":3}"#, r#"{"judge":[]}"#, r#"{"judge":["a","a"]}"#, r#"{"judge":["a",""]}"#, r#"{"judge":["a",3]}"#].into_iter().enumerate() {
        let code: &'static str = Box::leak(format!("bad_flow_{n}").into_boxed_str());
        assert_eq!(post("/api/configs/flow_template/items", item(code, value)).await, StatusCode::BAD_REQUEST, "{value}");
    }
}

#[tokio::test]
async fn 角色岗位_ui走查要看图_只有_claude_和_codex_能当() {
    let world = World::new().await;
    let path = format!("/api/nodes/{}/roles", world.node);
    let post = |roles: Vec<Value>| {
        let mut headers = review_headers(REVIEW_TOKEN);
        headers.push(("x-user-name", USER_NAME));
        let (app, path) = (world.app.clone(), path.clone());
        async move { request(&app, Method::POST, &path, &headers, set_roles_body(json!(roles))).await.0 }
    };
    // Claude、Codex 能当：校验通过，节点离线所以 409
    for source in ["claude_cli", "codex_exec"] {
        assert_eq!(post(vec![role_json("u", "ui_review", source, "m")]).await, StatusCode::CONFLICT, "{source}");
    }
    // agy 的图片输入还没验证、deepseek 没有运行器：400
    for source in ["agy", "deepseek"] {
        assert_eq!(post(vec![role_json("u", "ui_review", source, "m")]).await, StatusCode::BAD_REQUEST, "{source}");
    }
    // 岗位上限读参数配置里的 ui_review：改成 1 后第二个就 400
    let pool = world.state.pool();
    sqlx::query("update config_items set value = '1' where code = 'ui_review'").execute(pool).await.unwrap();
    let two = vec![role_json("u1", "ui_review", "claude_cli", "m"), role_json("u2", "ui_review", "codex_exec", "m")];
    assert_eq!(post(two).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn 模块详情_ui图增删_用例csv往返_录屏列表() {
    use base64::Engine as _;
    let world = World::new().await;
    let pool = world.state.pool();
    let module: Uuid = sqlx::query_scalar("insert into modules (project_id, name) select id, '语聊房' from projects where name = 'hafa' returning id")
        .fetch_one(pool).await.unwrap();
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let png = |tag: &str| b64(&[b"\x89PNG\r\n\x1a\n".as_slice(), tag.as_bytes()].concat());

    // ---- UI 图：不登录名字不能加；加的图能列出来、能读出来；同一张不重复存；能删
    let shots = format!("/api/modules/{module}/screenshots");
    let no_name = review_headers(REVIEW_TOKEN);
    let (status, _, _) = request(&world.app, Method::POST, &shots, &no_name, json!({"screenshots": [{"name": "a", "data_b64": png("a")}]}).to_string()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "没名字不能加图");
    let (status, _, bytes) = browser_post(&world.app, &shots, json!({"screenshots": [{"name": "首页", "data_b64": png("a")}, {"name": "充值页", "data_b64": png("b")}, {"name": "重复的首页", "data_b64": png("a")}]})).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    assert_eq!((json_body(&bytes)["added"].clone(), json_body(&bytes)["duplicates"].clone()), (json!(2), json!(1)));
    let (status, _, bytes) = request(&world.app, Method::GET, &shots, &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let list = json_body(&bytes);
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["name"], "首页");
    let first = list[0]["id"].as_str().unwrap().to_string();
    let (status, headers, body) = request(&world.app, Method::GET, &format!("{shots}/{first}"), &[], "").await;
    assert_eq!((status, headers[header::CONTENT_TYPE].to_str().unwrap(), headers[header::X_CONTENT_TYPE_OPTIONS].to_str().unwrap()), (StatusCode::OK, "image/png", "nosniff"));
    assert!(body.starts_with(b"\x89PNG"));
    // 不是图片、不是 base64：400
    for bad in [b64(b"GIF89a..."), "不是base64!!".to_string()] {
        let (status, _, _) = browser_post(&world.app, &shots, json!({"screenshots": [{"name": "x", "data_b64": bad}]})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // 模块里已有 100 张：再加新的一张 400；删掉就能加
    sqlx::query("insert into module_screenshots (module_id, name, content_type, bytes, sha256) select $1, 'f' || n, 'image/png', '\\x89504e47'::bytea, 'fill' || n from generate_series(1, 98) n")
        .bind(module).execute(pool).await.unwrap();
    let (status, _, bytes) = browser_post(&world.app, &shots, json!({"screenshots": [{"name": "多的", "data_b64": png("c")}]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{}", text(&bytes));
    assert!(text(&bytes).contains("最多 100 张"));
    let delete = format!("{shots}/{first}/delete");
    assert_eq!(browser_post(&world.app, &delete, json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(browser_post(&world.app, &delete, json!({})).await.0, StatusCode::NOT_FOUND);
    assert_eq!(browser_post(&world.app, &shots, json!({"screenshots": [{"name": "新的", "data_b64": png("c")}]})).await.0, StatusCode::OK);

    // ---- 用例 CSV：导入 → 导出 → 再导入不变 → 改标题算更新；有问题整个文件不写
    let import = format!("/api/modules/{module}/cases/import");
    let csv = "编号,标题,运行环境,级别,前置条件,步骤,预期\r\nCSV-1,充值成功,app,高,已登录,\"点充值\n选 6 元\n确认\",\"到账\n出现流水\"\r\nCSV-2,H5 活动页,h5,,,打开链接,能看到活动\r\n";
    let (status, _, bytes) = browser_post(&world.app, &import, json!({"csv": csv})).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&bytes));
    assert_eq!(json_body(&bytes), json!({"inserted": 2, "updated": 0, "unchanged": 0}));
    let (status, headers, body) = request(&world.app, Method::GET, &format!("/api/modules/{module}/cases.csv"), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/csv"));
    let exported = String::from_utf8(body.to_vec()).unwrap();
    assert!(exported.starts_with('\u{feff}'), "带 BOM，Excel 能直接打开");
    assert!(exported.contains("CSV-1,充值成功,app,高") && exported.contains("CSV-2,H5 活动页,h5"), "{exported}");
    assert!(exported.contains("\"点充值\n选 6 元\n确认\"") && exported.contains("未执行"));
    // 导出的文件直接再导入：内容没变，一条都不更新
    let (_, _, bytes) = browser_post(&world.app, &import, json!({"csv": exported})).await;
    assert_eq!(json_body(&bytes), json!({"inserted": 0, "updated": 0, "unchanged": 2}));
    let (_, _, bytes) = browser_post(&world.app, &import, json!({"csv": csv.replace("充值成功", "充值成功（改）")})).await;
    assert_eq!(json_body(&bytes), json!({"inserted": 0, "updated": 1, "unchanged": 1}));
    // 前端用的用例列表里有这两条
    let (_, _, bytes) = request(&world.app, Method::GET, &format!("/api/modules/{module}/cases"), &[], "").await;
    assert_eq!(json_body(&bytes).as_array().unwrap().len(), 2);
    // 问题：带行号、整体不写；占用别的模块或老用例的编号；明文密码
    let before: i64 = sqlx::query_scalar("select count(*) from test_cases").fetch_one(pool).await.unwrap();
    for (bad, want) in [
        ("编号,标题,步骤,预期\r\nOK-1,好,点一下,成功\r\nBAD-2,没步骤,,成功\r\n", "第 3 行：步骤不能为空"),
        ("编号,标题,运行环境,步骤,预期\r\nOK-1,好,ios,点,成功\r\n", "运行环境只能是"),
        ("编号,标题,步骤,预期\r\nTC-04,占别人的编号,点,成功\r\n", "已经被别的模块"),
        ("编号,标题,步骤,预期\r\nPW-1,有密码,输入密码：hunter2,成功\r\n", "明文密码"),
        ("标题,步骤\r\n缺列,点\r\n", "缺少这些列"),
    ] {
        let (status, _, bytes) = browser_post(&world.app, &import, json!({"csv": bad})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(text(&bytes).contains(want), "{want} 不在 {}", text(&bytes));
        assert!(!text(&bytes).contains("hunter2"), "错误里不能回显密码");
    }
    let after: i64 = sqlx::query_scalar("select count(*) from test_cases").fetch_one(pool).await.unwrap();
    assert_eq!(before, after, "有问题的文件一条都不能写入");

    // ---- 录屏：没跑过的用例不出现；模块不存在 404
    let (status, _, bytes) = request(&world.app, Method::GET, &format!("/api/modules/{module}/recordings"), &[], "").await;
    assert_eq!((status, json_body(&bytes)), (StatusCode::OK, json!([])));
    let (status, _, _) = request(&world.app, Method::GET, &format!("/api/modules/{}/recordings", Uuid::new_v4()), &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}


#[tokio::test]
async fn 生成用例_ui图链接不是必填_不带链接也能创建() {
    let world = World::new().await;
    let mut body = casegen_body(world.node, "无链接模块");
    body["ui_links"] = json!([]);
    let (status, _, bytes) = browser_post(&world.app, "/api/projects/hafa/casegen-requests", body).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    let id = json_body(&bytes)["request_id"].as_str().unwrap().to_string();
    let (_, _, bytes) = request(&world.app, Method::GET, &format!("/api/casegen-requests/{id}"), &[], "").await;
    assert_eq!(json_body(&bytes)["ui_links"], json!([]));
    assert_eq!(json_body(&bytes)["screenshot_count"], 1, "截图仍然必填，这里带了一张");
}

#[tokio::test]
async fn 模块用例_单条新增编辑删除_有历史执行时归档保留证据() {
    let world = World::new().await;
    let pool = world.state.pool();
    let module: Uuid = sqlx::query_scalar("insert into modules (project_id, name) select id, '个人资料' from projects where name = 'hafa' returning id")
        .fetch_one(pool).await.unwrap();
    let other_module: Uuid = sqlx::query_scalar("insert into modules (project_id, name) select id, '其他模块' from projects where name = 'hafa' returning id")
        .fetch_one(pool).await.unwrap();
    let base = format!("/api/modules/{module}/cases");

    // 1. 新增单条用例（合法，自动已批准）
    let body = json!({
        "code": "PROF-01",
        "title": "修改昵称",
        "run_env": "app",
        "level": "高",
        "preconditions": ["已登录"],
        "steps": ["进入编辑页", "输入新昵称"],
        "expected": ["昵称更新成功"]
    });
    let (status, _, bytes) = browser_post(&world.app, &base, body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{}", text(&bytes));
    assert_eq!(json_body(&bytes)["code"], "PROF-01");

    // 2. 重复编号 409；明文密码 400 且不回显密码
    assert_eq!(browser_post(&world.app, &base, body.clone()).await.0, StatusCode::CONFLICT);
    let mut bad_pw = body.clone();
    bad_pw["code"] = json!("PROF-PW");
    bad_pw["steps"] = json!(["输入密码：hunter2pass"]);
    let (status, _, bytes) = browser_post(&world.app, &base, bad_pw).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(text(&bytes).contains("明文密码") && !text(&bytes).contains("hunter2pass"));

    // 3. 在线编辑：内容不变不升版本；内容变了版本 +1；跨模块编辑 404
    let update_path = format!("{base}/PROF-01/update");
    let update_body = json!({
        "title": "修改昵称",
        "run_env": "app",
        "level": "高",
        "preconditions": ["已登录"],
        "steps": ["进入编辑页", "输入新昵称"],
        "expected": ["昵称更新成功"]
    });
    let (status, _, bytes) = browser_post(&world.app, &update_path, update_body.clone()).await;
    assert_eq!((status, json_body(&bytes)), (StatusCode::OK, json!({"updated": false, "version": 1})));
    let mut changed = update_body.clone();
    changed["title"] = json!("修改昵称与签名");
    changed["run_env"] = json!("h5");
    let (status, _, bytes) = browser_post(&world.app, &update_path, changed).await;
    assert_eq!((status, json_body(&bytes)), (StatusCode::OK, json!({"updated": true, "version": 2})));
    let other_update = format!("/api/modules/{other_module}/cases/PROF-01/update");
    assert_eq!(browser_post(&world.app, &other_update, update_body).await.0, StatusCode::NOT_FOUND);

    // 4. 删除无历史执行的用例 → 物理删除
    let (status, _, bytes) = browser_post(&world.app, &format!("{base}/PROF-01/delete"), json!({})).await;
    assert_eq!((status, json_body(&bytes)), (StatusCode::OK, json!({"deleted": true, "archived": false})));
    let (_, _, list_bytes) = request(&world.app, Method::GET, &base, &[], "").await;
    assert_eq!(json_body(&list_bytes).as_array().unwrap().len(), 0);

    // 5. 新增一条并产生执行记录，再删除 → 自动归档隐藏，历史 run 保留不损坏
    let mut with_run = body.clone();
    with_run["code"] = json!("PROF-02");
    assert_eq!(browser_post(&world.app, &base, with_run).await.0, StatusCode::CREATED);
    let (_task_id, run_ids) = world.create(&["PROF-02"]).await;
    assert_eq!(run_ids.len(), 1);
    let (status, _, bytes) = browser_post(&world.app, &format!("{base}/PROF-02/delete"), json!({})).await;
    assert_eq!((status, json_body(&bytes)), (StatusCode::OK, json!({"deleted": false, "archived": true})));
    // 模块列表、项目用例列表、CSV 导出都隐藏已归档用例，但历史 run 仍可查
    let (_, _, list_bytes) = request(&world.app, Method::GET, &base, &[], "").await;
    assert_eq!(json_body(&list_bytes).as_array().unwrap().len(), 0);
    let (_, _, proj_bytes) = request(&world.app, Method::GET, "/api/projects/hafa/cases", &[], "").await;
    assert!(!text(&proj_bytes).contains("PROF-02"));
    let (run_status, _, _) = request(&world.app, Method::GET, &format!("/api/runs/{}", run_ids[0]), &[], "").await;
    assert_eq!(run_status, StatusCode::OK, "归档用例不能损坏历史执行记录");
}

/// 假的 OpenAI 接口：按顺序返回给定的状态码和正文，并记下收到的次数。
async fn fake_openai(replies: Vec<(u16, Value)>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let router = Router::new().route(
        "/v1/responses",
        axum::routing::post(move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let (status, body) = replies[n.min(replies.len() - 1)].clone();
            async move { (StatusCode::from_u16(status).unwrap(), axum::Json(body)) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, hits)
}

#[tokio::test]
async fn openai角色_只有管理员能改_到上限不调用_按人记账_任何地方不出现密钥() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering;
    const KEY: &str = "sk-test-synthetic0000000000";
    let temp = TempPaths::with_config();
    let state = crate::test_support::test_state(config()).await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    for name in ["root", "other"] {
        assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    }
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let (admin_token, other_token) = (login_token(&app, "root", &password).await, login_token(&app, "other", &password).await);
    let post = |path: String, body: Value, name: &'static str, token: String| {
        let app = app.clone();
        async move {
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", name));
            headers.push(("x-user-token", token.as_str()));
            let (status, _, bytes) = request(&app, Method::POST, &path, &headers, body.to_string()).await;
            (status, text(&bytes).to_string())
        }
    };
    let admin = |path: String, body: Value| post(path, body, "root", admin_token.clone());
    let overview = || async {
        let (status, _, bytes) = request(&app, Method::GET, "/api/openai", &[], "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!text(&bytes).contains("sk-"), "总览不能带出 Key");
        json_body(&bytes)
    };

    let usage = json!({"input_tokens": 1000, "output_tokens": 500});
    let ok = json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "output_text", "text": "OK"}]}], "usage": usage});
    let quota = json!({"error": {"code": "insufficient_quota", "message": format!("quota exceeded for {KEY}")}});
    let (url, hits) = fake_openai(vec![(200, ok), (429, quota)]).await;
    let key_file = temp.root.join("openai.key");
    state.set_openai_settings(crate::openai::OpenAiSettings { base_url: url, key_file: key_file.clone(), base_url_file: None });

    let role = json!({"name": "组长", "slot": "planner", "model": "test-model", "input_usd_per_m": 2.0, "output_usd_per_m": 10.0, "max_output_tokens": 1000});
    assert_eq!(post("/api/openai/roles".into(), role.clone(), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post("/api/openai/cap".into(), json!({"monthly_cap_usd": 5}), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);
    let mut pasted = role.clone();
    pasted["model"] = json!(KEY);
    assert_eq!(admin("/api/openai/roles".into(), pasted).await.0, StatusCode::BAD_REQUEST, "Key 不能贴进模型名");
    let (status, body) = admin("/api/openai/roles".into(), role).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"].as_str().unwrap().to_string();
    let check = format!("/api/openai/roles/{id}/check");

    // 没有 Key 文件、权限太宽、没设上限：都不发请求
    assert_eq!(overview().await["key_configured"], json!(false));
    assert_eq!(admin(check.clone(), json!({})).await.0, StatusCode::CONFLICT);
    std::fs::write(&key_file, format!("{KEY}\n")).unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (status, body) = admin(check.clone(), json!({})).await;
    assert!(status == StatusCode::CONFLICT && body.contains("chmod 600"), "{body}");
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(overview().await["key_configured"], json!(true));
    let (status, body) = admin(check.clone(), json!({})).await;
    assert!(status == StatusCode::CONFLICT && body.contains("上限"), "{body}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 设了上限后真的调用一次，费用记在发起人名下：1000×2/百万 + 500×10/百万 = 0.007
    assert_eq!(admin("/api/openai/cap".into(), json!({"monthly_cap_usd": 1})).await.0, StatusCode::NO_CONTENT);
    let (status, body) = admin(check.clone(), json!({})).await;
    assert!(status == StatusCode::OK && body.contains("\"ok\""), "{body}");
    let view = overview().await;
    assert_eq!(view["month_spent_usd"], json!(0.007));
    assert_eq!(view["by_user"][0]["name"], json!("root"));
    assert_eq!(view["roles"][0]["check_status"], json!("ok"));

    // 额度用完：如实记下，不重试、不扣费，错误里没有 Key
    let (status, body) = admin(check.clone(), json!({})).await;
    assert!(status == StatusCode::OK && body.contains("quota_exhausted") && !body.contains("sk-"), "{body}");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(overview().await["month_spent_usd"], json!(0.007));
    let stored: String = sqlx::query_scalar("select coalesce(string_agg(error, ''), '') || (select check_detail from server_roles) from api_usage").fetch_one(state.pool()).await.unwrap();
    assert!(stored.contains("quota") && !stored.contains("sk-"), "{stored}");

    // 上限快到了：这次最多要花的超过剩余，就不发请求
    assert_eq!(admin("/api/openai/cap".into(), json!({"monthly_cap_usd": 0.008})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(check.clone(), json!({})).await.0, StatusCode::CONFLICT);
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 群上限单独卡
    assert_eq!(admin("/api/openai/cap".into(), json!({"monthly_cap_usd": 100})).await.0, StatusCode::NO_CONTENT);
    let role = crate::openai::load_role(state.pool(), id.parse().unwrap()).await.unwrap().unwrap();
    let user_id = crate::users::user_by_name(state.pool(), "other").await.unwrap().unwrap();
    let call = crate::openai::Call { user_id, role: &role, group: Some(crate::openai::GroupCap { group_id: Uuid::new_v4(), cap_micro: 1 }), instructions: "a", input: "b", max_output_tokens: 256 };
    let settings = state.openai_settings();
    assert!(matches!(crate::openai::call(state.pool(), &settings, call).await, Err(crate::openai::CallError::Refused(m)) if m.contains("本群")));
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 删除后不能再检测
    assert_eq!(admin(format!("/api/openai/roles/{id}/delete"), json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(check, json!({})).await.0, StatusCode::NOT_FOUND);
}

/// 迁移 0038 末尾「老对话迁进群表」那一段：库已经跑完全部迁移（群表是空的），
/// 这里塞进老数据，再把那一段 SQL 单独执行一遍，看迁得对不对。
#[tokio::test]
async fn 老模块对话迁进群表_id不变_多人合并() {
    let state = test_state(config()).await;
    let pool = state.pool();
    let project: Uuid = sqlx::query_scalar("insert into projects (name) values ('mig') returning id").fetch_one(pool).await.unwrap();
    let module: Uuid = sqlx::query_scalar("insert into modules (project_id, name) values ($1, '语聊房') returning id").bind(project).fetch_one(pool).await.unwrap();
    let a: Uuid = sqlx::query_scalar("insert into users (name) values ('甲') returning id").fetch_one(pool).await.unwrap();
    let b: Uuid = sqlx::query_scalar("insert into users (name) values ('乙') returning id").fetch_one(pool).await.unwrap();
    let node = Uuid::new_v4();
    sqlx::query("insert into nodes (id, caps, online, owner_user_id) values ($1,'{}',true,$2)").bind(node).bind(a).execute(pool).await.unwrap();

    // 模块里：甲先说、管理员答（带一条提议）、乙再说；项目级：只有乙
    let m1: Uuid = sqlx::query_scalar("insert into admin_messages (user_id, author, text, module_id) values ($1,'user','甲的问题',$2) returning id").bind(a).bind(module).fetch_one(pool).await.unwrap();
    let m2: Uuid = sqlx::query_scalar("insert into admin_messages (user_id, author, text, module_id) values ($1,'admin','管理员回答',$2) returning id").bind(a).bind(module).fetch_one(pool).await.unwrap();
    let m3: Uuid = sqlx::query_scalar("insert into admin_messages (user_id, author, text, module_id) values ($1,'user','乙插话',$2) returning id").bind(b).bind(module).fetch_one(pool).await.unwrap();
    let p1: Uuid = sqlx::query_scalar("insert into admin_proposals (message_id, user_id, node_id, kind, args, status) values ($1,$2,$3,'run_tests','{}','confirmed') returning id").bind(m2).bind(a).bind(node).fetch_one(pool).await.unwrap();
    sqlx::query("insert into admin_messages (user_id, author, text) values ($1,'user','项目级的话')").bind(b).execute(pool).await.unwrap();

    let sql = include_str!("../../../migrations/0038_groups.sql");
    let tail = sql.split("-- ========== 老模块对话迁进群表 ==========").nth(1).expect("找不到迁移段");
    sqlx::raw_sql(sqlx::AssertSqlSafe(tail.to_string())).execute(pool).await.unwrap();

    // 两个群：模块群 + 项目群；建群人 = 最早发言的人
    let groups: i64 = sqlx::query_scalar("select count(*) from groups").fetch_one(pool).await.unwrap();
    assert_eq!(groups, 2);
    let (gid, creator): (Uuid, Uuid) = sqlx::query_as("select id, creator_user_id from groups where module_id = $1").bind(module).fetch_one(pool).await.unwrap();
    assert_eq!(creator, a);
    // 模块群：3 条消息 id 原样沿用，按时间排；作者类型对；两个人类成员 + 一个 AI
    let rows: Vec<(Uuid, String)> = sqlx::query_as("select id, author_kind from group_messages where group_id = $1 order by created_at").bind(gid).fetch_all(pool).await.unwrap();
    assert_eq!(rows, vec![(m1, "human".into()), (m2, "ai".into()), (m3, "human".into())]);
    let humans: i64 = sqlx::query_scalar("select count(*) from group_members where group_id = $1 and kind = 'human'").bind(gid).fetch_one(pool).await.unwrap();
    assert_eq!(humans, 2);
    // 提议迁成动作：id、状态、节点都在；已确认的记下是谁确认的
    let (status, node_id, by): (String, Option<Uuid>, Option<Uuid>) = sqlx::query_as("select status, node_id, decided_by from group_actions where id = $1").bind(p1).fetch_one(pool).await.unwrap();
    assert_eq!((status.as_str(), node_id, by), ("confirmed", Some(node), Some(a)));
    // 项目群只有一条
    let pm: i64 = sqlx::query_scalar("select count(*) from group_messages gm join groups g on g.id = gm.group_id where g.module_id is null").fetch_one(pool).await.unwrap();
    assert_eq!(pm, 1);
}

#[tokio::test]
async fn 群成员必须是人或ai_且不能同时绑两种角色() {
    let state = test_state(config()).await;
    let pool = state.pool();
    let project: Uuid = sqlx::query_scalar("insert into projects (name) values ('chk') returning id").fetch_one(pool).await.unwrap();
    let user: Uuid = sqlx::query_scalar("insert into users (name) values ('丙') returning id").fetch_one(pool).await.unwrap();
    let group: Uuid = sqlx::query_scalar("insert into groups (project_id, creator_user_id) values ($1,$2) returning id").bind(project).bind(user).fetch_one(pool).await.unwrap();
    // 人没有 user_id → 拒绝
    assert!(sqlx::query("insert into group_members (group_id, kind, name, post) values ($1,'human','x','chair')").bind(group).execute(pool).await.is_err());
    // AI 绑了节点角色，再绑服务端角色 → 拒绝
    let role: Uuid = sqlx::query_scalar("insert into server_roles (name, slot, model, input_price_micro, output_price_micro, max_output_tokens) values ('r','planner','m',1,1,1000) returning id").fetch_one(pool).await.unwrap();
    assert!(sqlx::query("insert into group_members (group_id, kind, name, post, node_role_id, server_role_id) values ($1,'ai','x','lead','r1',$2)").bind(group).bind(role).execute(pool).await.is_err());
    // 只绑一种 → 通过
    sqlx::query("insert into group_members (group_id, kind, name, post, server_role_id) values ($1,'ai','组长','lead',$2)").bind(group).bind(role).execute(pool).await.unwrap();
    // 同一模块不能有两个群
    let module: Uuid = sqlx::query_scalar("insert into modules (project_id, name) values ($1,'m') returning id").bind(project).fetch_one(pool).await.unwrap();
    sqlx::query("insert into groups (project_id, module_id, creator_user_id) values ($1,$2,$3)").bind(project).bind(module).bind(user).execute(pool).await.unwrap();
    assert!(sqlx::query("insert into groups (project_id, module_id, creator_user_id) values ($1,$2,$3)").bind(project).bind(module).bind(user).execute(pool).await.is_err());
}

#[tokio::test]
async fn 模块群接口_只有建群人能操作_消息带密钥不保存_查看公开() {
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    for name in ["owner", "other"] {
        assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    }
    let (owner, other) = (login_token(&app, "owner", &password).await, login_token(&app, "other", &password).await);
    let project: Uuid = sqlx::query_scalar("insert into projects (name) values ('g') returning id").fetch_one(state.pool()).await.unwrap();
    let module: Uuid = sqlx::query_scalar("insert into modules (project_id, name) values ($1,'登录') returning id").bind(project).fetch_one(state.pool()).await.unwrap();
    let post = |path: String, body: Value, name: &'static str, token: String| {
        let app = app.clone();
        async move {
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", name));
            headers.push(("x-user-token", token.as_str()));
            let (status, _, bytes) = request(&app, Method::POST, &path, &headers, body.to_string()).await;
            (status, text(&bytes).to_string())
        }
    };

    let (status, body) = post("/api/groups".into(), json!({"module_id": module}), "owner", owner.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"].as_str().unwrap().to_string();
    // 再组一次不重复建人；别人不能接管
    assert_eq!(post("/api/groups".into(), json!({"module_id": module}), "owner", owner.clone()).await.0, StatusCode::CREATED);
    assert_eq!(post("/api/groups".into(), json!({"module_id": module}), "other", other.clone()).await.0, StatusCode::CONFLICT);
    let (status, _, bytes) = request(&app, Method::GET, &format!("/api/groups/{id}"), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let view = json_body(&bytes);
    assert_eq!(view["members"].as_array().unwrap().len(), 5);

    let say = format!("/api/groups/{id}/messages");
    let control = format!("/api/groups/{id}/control");
    assert_eq!(post(say.clone(), json!({"text": "开始"}), "other", other.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post(control.clone(), json!({"run": true, "budget_turns": 5}), "other", other.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post(say.clone(), json!({"text": "用 sk-abcdefghijklmnopqrstuvwx 调一下"}), "owner", owner.clone()).await.0, StatusCode::BAD_REQUEST);
    let (status, body) = post(say, json!({"text": "账号用 {{account.password}}，先摸清登录密码流程"}), "owner", owner.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // 还没设预算：不自动推进
    assert!(body.contains("还没设"), "{body}");
    // 成员都没绑模型：如实说没人能说话
    let (status, body) = post(control, json!({"run": true, "budget_turns": 5}), "owner", owner).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("没有绑好模型"), "{body}");
}

#[tokio::test]
async fn 飞书机器人_只有管理员能配_只写进本机文件_任何响应都不带地址和密钥() {
    use std::os::unix::fs::PermissionsExt;
    let temp = TempPaths::with_config();
    let state = test_state(config()).await;
    let file = temp.root.join("feishu/feishu.json");
    state.set_feishu_file(file.clone());
    let app = temp.app(state.clone());
    let password = Uuid::new_v4().to_string();
    for name in ["root", "other"] {
        assert_eq!(post_credentials(&app, "/api/users", name, &password).await.0, StatusCode::CREATED);
    }
    sqlx::query("update users set is_admin = true where name = 'root'").execute(state.pool()).await.unwrap();
    let (admin_token, other_token) = (login_token(&app, "root", &password).await, login_token(&app, "other", &password).await);

    // 本机假飞书：路径末段是 bad 时拒收
    let fake = Router::new().route(
        "/{robot}",
        axum::routing::post(|axum::extract::Path(robot): axum::extract::Path<String>| async move {
            let code = if robot == "bad" { 19021 } else { 0 };
            axum::Json(json!({ "code": code, "msg": if code == 0 { "success" } else { "sign match fail" } }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });
    let secret = format!("SEC{}", Uuid::new_v4().simple());

    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let call = |method: Method, path: &'static str, body: Value, name: &'static str, token: String| {
        let (app, seen) = (app.clone(), seen.clone());
        async move {
            let mut headers = WRITE_HEADERS.to_vec();
            headers.push(("x-user-name", name));
            headers.push(("x-user-token", token.as_str()));
            let sent = if method == Method::GET { String::new() } else { body.to_string() };
            let (status, _, bytes) = request(&app, method, path, &headers, sent).await;
            let body = text(&bytes).to_string();
            seen.lock().unwrap().push_str(&body);
            (status, body)
        }
    };
    let admin = |path: &'static str, body: Value| call(Method::POST, path, body, "root", admin_token.clone());
    let status = || call(Method::GET, "/api/feishu", Value::Null, "root", admin_token.clone());
    let robot = |path: &str| json!({ "webhook": format!("{url}/{path}"), "secret": secret });

    let (code, _) = call(Method::POST, "/api/feishu/robots/default", robot("default"), "other", other_token.clone()).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    assert!(!file.exists());
    // 参数配置里的内置入口：不能改、不能删、不能加配置项
    for (path, body) in [
        ("/api/configs/openai/delete", json!({})),
        ("/api/configs/roles/delete", json!({})),
        ("/api/configs/roles/items", json!({ "name": "x", "code": "default", "value": "x" })),
        ("/api/configs/feishu/delete", json!({})),
        ("/api/configs/feishu/update", json!({ "name": "x", "remark": "", "status": "disabled" })),
        ("/api/configs/feishu/items", json!({ "name": "x", "code": "default", "value": "x" })),
    ] {
        assert_eq!(call(Method::POST, path, body, "root", admin_token.clone()).await.0, StatusCode::CONFLICT, "{path}");
    }
    let (_, body) = call(Method::GET, "/api/feishu", Value::Null, "other", other_token.clone()).await;
    assert!(body.contains(r#""can_write":false"#) && body.contains(r#""configured":false"#), "{body}");

    assert_eq!(admin("/api/feishu/robots/lead", robot("lead")).await.0, StatusCode::CONFLICT, "要先配默认机器人");
    assert_eq!(admin("/api/feishu/mirror", json!({ "mirror_all": true })).await.0, StatusCode::CONFLICT);
    assert_eq!(admin("/api/feishu/robots/boss", robot("boss")).await.0, StatusCode::BAD_REQUEST);
    let (code, why) = admin("/api/feishu/robots/default", json!({ "webhook": "https://evil.example/hook?access_token=abc", "secret": secret })).await;
    assert!(code == StatusCode::BAD_REQUEST && !why.contains("abc") && !why.contains(&secret), "{why}");
    assert_eq!(admin("/api/feishu/robots/default", json!({ "webhook": format!("{url}/default"), "secret": " " })).await.0, StatusCode::BAD_REQUEST);

    assert_eq!(admin("/api/feishu/robots/default", robot("default")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin("/api/feishu/robots/lead", robot("bad")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin("/api/feishu/mirror", json!({ "mirror_all": true })).await.0, StatusCode::NO_CONTENT);
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(std::fs::read_to_string(&file).unwrap().contains(&secret));
    assert!(crate::feishu::load(&file).unwrap().is_some());
    assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "不留临时文件");
    let (_, body) = status().await;
    assert!(body.contains(r#""robots":["default","lead"]"#) && body.contains(r#""mirror_all":true"#) && body.contains(r#""can_write":true"#), "{body}");

    let (_, body) = call(Method::GET, "/api/configs?code=feishu", Value::Null, "root", admin_token.clone()).await;
    assert!(body.contains(r#""item_count":2"#), "{body}");

    let (code, body) = admin("/api/feishu/robots/default/test", json!({})).await;
    assert!(code == StatusCode::OK && body.contains(r#""ok":true"#), "{body}");
    let (code, body) = admin("/api/feishu/robots/lead/test", json!({})).await;
    assert!(code == StatusCode::OK && body.contains(r#""ok":false"#) && body.contains("sign match fail"), "{body}");
    assert_eq!(admin("/api/feishu/robots/reviewer/test", json!({})).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(Method::POST, "/api/feishu/robots/default/test", json!({}), "other", other_token.clone()).await.0, StatusCode::FORBIDDEN);

    assert_eq!(admin("/api/feishu/robots/default/delete", json!({})).await.0, StatusCode::CONFLICT);
    assert!(std::fs::read_to_string(&file).unwrap().contains("/default"), "拒绝时不能改文件");
    assert_eq!(admin("/api/feishu/robots/lead/delete", json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin("/api/feishu/robots/default/delete", json!({})).await.0, StatusCode::NO_CONTENT);
    assert!(!file.exists());

    // 按模块单独配：公用默认要先有；模块要存在；总监不能按模块配
    let module: Uuid = sqlx::query_scalar("with p as (insert into projects (name) values ('飞书项目') returning id) insert into modules (project_id, name) select id, '语聊房' from p returning id").fetch_one(state.pool()).await.unwrap();
    let scoped = |key: &str, tail: &str, id: Uuid| -> &'static str { Box::leak(format!("/api/feishu/robots/{key}{tail}?module={id}").into_boxed_str()) };
    assert_eq!(admin(scoped("lead", "", module), robot("m-lead")).await.0, StatusCode::CONFLICT);
    assert_eq!(admin("/api/feishu/robots/default", robot("default")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(admin(scoped("lead", "", Uuid::new_v4()), robot("m-lead")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(admin(scoped("director", "", module), robot("m-dir")).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(admin(scoped("lead", "", module), robot("m-lead")).await.0, StatusCode::NO_CONTENT);
    let (_, body) = status().await;
    assert!(body.contains(&format!(r#""module_robots":{{"{module}":["lead"]}}"#)) && body.contains(r#""robots":["default"]"#) && body.contains("语聊房"), "{body}");
    let (code, body) = admin(scoped("lead", "/test", module), json!({})).await;
    assert!(code == StatusCode::OK && body.contains(r#""ok":true"#), "{body}");
    assert_eq!(admin("/api/feishu/robots/lead/test", json!({})).await.0, StatusCode::NOT_FOUND, "模块的机器人不算公用的");
    assert_eq!(admin("/api/feishu/robots/default/delete", json!({})).await.0, StatusCode::CONFLICT, "模块还配着，公用默认不能删");
    assert_eq!(admin(scoped("lead", "/delete", module), json!({})).await.0, StatusCode::NO_CONTENT);
    assert!(!std::fs::read_to_string(&file).unwrap().contains("modules"));
    assert_eq!(admin("/api/feishu/robots/default/delete", json!({})).await.0, StatusCode::NO_CONTENT);
    assert!(!file.exists());

    // 手写坏了的文件不覆盖
    std::fs::write(&file, "{坏的").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(admin("/api/feishu/robots/default", robot("default")).await.0, StatusCode::CONFLICT);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{坏的");

    let all = seen.lock().unwrap().clone();
    assert!(!all.contains(&secret) && !all.contains(&url), "{all}");
}
