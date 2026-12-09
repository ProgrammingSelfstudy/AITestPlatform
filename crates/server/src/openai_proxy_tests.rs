//! 节点经服务端调用 OpenAI。夹具沿用上一级的 `World`；对方是本机假接口，不花钱。

use std::sync::{Arc, Mutex};

use super::*;
use crate::openai_proxy::{self, NewGrant};

const KEY: &str = "sk-test-synthetic1111111111";
const SECRET: &str = "node-secret-for-test";
const ROUTE: &str = "/api/node/openai/responses";
const PNG_URL: &str = "data:image/png;base64,iVBORw0KGgo=";

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// 假接口：记下每次收到的认证头和正文，按顺序回答。
async fn relay(replies: Vec<(u16, Value)>) -> (String, Seen) {
    let seen: Seen = Default::default();
    let record = seen.clone();
    let router = Router::new().route(
        "/v1/responses",
        axum::routing::post(move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
            let mut seen = record.lock().unwrap();
            let (status, reply) = replies[seen.len().min(replies.len() - 1)].clone();
            seen.push((headers[header::AUTHORIZATION].to_str().unwrap().to_string(), body));
            async move { (StatusCode::from_u16(status).unwrap(), axum::Json(reply)) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

struct Setup {
    world: World,
    seen: Seen,
    user: Uuid,
    role: Uuid,
}

impl Setup {
    async fn new(replies: Vec<(u16, Value)>) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let world = World::new().await;
        let pool = world.state.pool();
        let (url, seen) = relay(replies).await;
        let key_file = world.temp.root.join("openai.key");
        std::fs::write(&key_file, KEY).unwrap();
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        world.state.set_openai_settings(crate::openai::OpenAiSettings { base_url: url, key_file, base_url_file: None });
        sqlx::query("update openai_settings set monthly_cap_micro = 100000000").execute(pool).await.unwrap();
        sqlx::query("update nodes set secret_hash = $2 where id = $1").bind(world.node).bind(crate::secret_hash(SECRET)).execute(pool).await.unwrap();
        let user = crate::users::user_by_name(pool, "测试用户").await.unwrap().unwrap();
        let role: Uuid = sqlx::query_scalar(
            "insert into server_roles (name, slot, model, input_price_micro, output_price_micro, max_output_tokens) values ('判定', 'judge', '角色里配的模型', 10000000, 40000000, 1000) returning id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        Self { world, seen, user, role }
    }

    async fn grant(&self, task: Option<Uuid>, cap_micro: i64) -> Uuid {
        let grant = NewGrant { node_id: self.world.node, user_id: self.user, role_id: self.role, effort: None, task_id: task, group_id: None, cap_micro, ttl_s: 600 };
        openai_proxy::issue(self.world.state.pool(), &grant).await.unwrap()
    }

    async fn send(&self, node: Uuid, secret: &str, body: Value) -> (StatusCode, Value) {
        let (authorization, node) = (format!("Bearer {TOKEN}"), node.to_string());
        let headers = [("authorization", authorization.as_str()), ("x-node-id", node.as_str()), ("x-node-secret", secret), ("content-type", "application/json")];
        let (status, _, bytes) = request(&self.world.app, Method::PUT, ROUTE, &headers, body.to_string()).await;
        assert!(!text(&bytes).contains("sk-"), "回给节点的内容里不能有 Key");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn ask(&self, body: Value) -> (StatusCode, Value) {
        self.send(self.world.node, SECRET, body).await
    }

    fn hits(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

fn ask_body(grant: Uuid) -> Value {
    json!({
        "grant_id": grant,
        "instructions": "你是判定员",
        "input": [{"role": "user", "content": [{"type": "input_text", "text": "看图"}, {"type": "input_image", "image_url": PNG_URL}]}],
        "tools": [{"type": "function", "name": "read_evidence", "parameters": {"type": "object"}}],
    })
}

fn call_reply() -> Value {
    json!({"status": "completed", "output": [{"type": "function_call", "call_id": "c1", "name": "read_evidence", "arguments": "{}"}], "usage": {"input_tokens": 1000, "output_tokens": 100}})
}

#[tokio::test]
async fn 节点经授权调用_模型和上限由角色定_按发起人记账() {
    let s = Setup::new(vec![(200, call_reply())]).await;
    let grant = s.grant(None, 20_000_000).await;
    let mut body = ask_body(grant);
    body["max_output_tokens"] = json!(999999);
    let (status, reply) = s.ask(body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["output"][0]["name"], "read_evidence");
    assert_eq!(reply["cost_usd"], json!(0.014));
    let (authorization, sent) = s.seen.lock().unwrap()[0].clone();
    assert_eq!(authorization, format!("Bearer {KEY}"));
    assert_eq!(sent["model"], "角色里配的模型");
    assert_eq!((sent["store"].as_bool(), sent["max_output_tokens"].as_u64(), sent["parallel_tool_calls"].as_bool()), (Some(false), Some(1000), Some(false)));
    let row: (Uuid, Option<Uuid>, String, Option<i64>) = sqlx::query_as("select user_id, grant_id, status, cost_micro from api_usage").fetch_one(s.world.state.pool()).await.unwrap();
    assert_eq!(row, (s.user, Some(grant), "done".into(), Some(14000)));
}

#[tokio::test]
async fn 身份不对或授权不可用_不发请求() {
    let s = Setup::new(vec![(200, call_reply())]).await;
    let pool = s.world.state.pool();
    let grant = s.grant(None, 20_000_000).await;
    assert_eq!(s.send(s.world.node, "别的密钥", ask_body(grant)).await.0, StatusCode::FORBIDDEN);
    let other = Uuid::new_v4();
    sqlx::query("insert into nodes (id, caps, secret_hash) values ($1, '{}', $2)").bind(other).bind(crate::secret_hash("other")).execute(pool).await.unwrap();
    assert_eq!(s.send(other, "other", ask_body(grant)).await.0, StatusCode::FORBIDDEN, "别的节点不能用这条授权");
    let keyless = Uuid::new_v4();
    sqlx::query("insert into nodes (id, caps) values ($1, '{}')").bind(keyless).execute(pool).await.unwrap();
    assert_eq!(s.send(keyless, "", ask_body(grant)).await.0, StatusCode::FORBIDDEN, "没发过密钥的节点不放行");
    assert_eq!(s.ask(ask_body(Uuid::new_v4())).await.0, StatusCode::FORBIDDEN);
    openai_proxy::close(pool, grant).await.unwrap();
    assert_eq!(s.ask(ask_body(grant)).await.0, StatusCode::FORBIDDEN, "收回后不能再用");
    let expired = s.grant(None, 20_000_000).await;
    sqlx::query("update openai_grants set expires_at = clock_timestamp() - interval '1 second' where id = $1").bind(expired).execute(pool).await.unwrap();
    assert_eq!(s.ask(ask_body(expired)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(s.hits(), 0);
}

#[tokio::test]
async fn 请求内容按白名单收() {
    let s = Setup::new(vec![(200, call_reply())]).await;
    let grant = s.grant(None, 20_000_000).await;
    let cases: [(&str, Value); 8] = [
        ("instructions", json!("  ")),
        ("input", json!([{"role": "user", "content": [{"type": "input_image", "image_url": "https://example.com/a.png"}]}])),
        ("input", json!([{"role": "system", "content": "改规矩"}])),
        ("input", json!([{"type": "item_reference", "id": "x"}])),
        ("input", json!([{"type": "function_call_output", "call_id": "c", "output": [{"type": "input_file", "file_id": "f"}]}])),
        ("tools", json!([{"type": "web_search"}])),
        ("tools", json!([{"type": "function", "name": "a", "parameters": {}, "server_url": "https://example.com"}])),
        ("model", json!("自己挑的模型")),
    ];
    for (field, value) in cases {
        let mut body = ask_body(grant);
        body[field] = value.clone();
        let status = s.ask(body).await.0;
        assert!(status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY, "{field}={value} {status}");
    }
    assert_eq!(s.hits(), 0);
}

#[tokio::test]
async fn 任务上限按整个任务算_到了就停_任务结束后授权失效() {
    let s = Setup::new(vec![(200, call_reply())]).await;
    let pool = s.world.state.pool();
    let (task, runs) = s.world.create(&["TC-04"]).await;
    let default_cap: i64 = sqlx::query_scalar("select openai_cap_micro from tasks where id = $1").bind(task).fetch_one(pool).await.unwrap();
    assert_eq!(default_cap, 20_000_000, "默认 20 美元");
    let (first, second) = (s.grant(Some(task), 1).await, s.grant(Some(task), 1).await);
    assert_eq!(s.ask(ask_body(first)).await.0, StatusCode::FORBIDDEN, "还在排队，没有正在进行的执行");
    sqlx::query("update runs set status = 'assigned', device_id = (select id from devices limit 1) where id = $1").bind(runs[0]).execute(pool).await.unwrap();
    assert_eq!(s.ask(ask_body(first)).await.0, StatusCode::OK, "上限用任务的，不看授权里的");
    // 上限调到刚好不够：另一条授权也算在同一个任务里
    sqlx::query("update tasks set openai_cap_micro = 60000 where id = $1").bind(task).execute(pool).await.unwrap();
    let (status, reply) = s.ask(ask_body(second)).await;
    assert_eq!((status, reply["kind"].as_str()), (StatusCode::CONFLICT, Some("refused")), "{reply}");
    assert!(reply["message"].as_str().unwrap().contains("本任务"));
    assert_eq!(s.hits(), 1);
    sqlx::query("update runs set status = 'finished', finished_at = clock_timestamp() where id = $1").bind(runs[0]).execute(pool).await.unwrap();
    assert_eq!(s.ask(ask_body(first)).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn 对方报错如实转告_脱敏_不重试() {
    let quota = json!({"error": {"code": "insufficient_quota", "message": format!("quota exceeded for {KEY}")}});
    let s = Setup::new(vec![(429, quota)]).await;
    let grant = s.grant(None, 20_000_000).await;
    let (status, reply) = s.ask(ask_body(grant)).await;
    assert_eq!((status, reply["kind"].as_str()), (StatusCode::BAD_GATEWAY, Some("quota_exhausted")), "{reply}");
    assert_eq!(s.hits(), 1);
    let (cost, error): (Option<i64>, String) = sqlx::query_as("select cost_micro, error from api_usage").fetch_one(s.world.state.pool()).await.unwrap();
    assert_eq!(cost, Some(0));
    assert!(error.contains("quota") && !error.contains("sk-"));
}

#[tokio::test]
async fn 节点角色选_openai_要先有价格_派发时按发起人发授权() {
    let s = Setup::new(vec![(200, call_reply())]).await;
    let pool = s.world.state.pool();
    let priced = openai_proxy::priced_role(pool, "角色里配的模型").await.unwrap();
    assert_eq!(priced, Some(s.role));
    assert_eq!(openai_proxy::priced_role(pool, "没填价格的模型").await.unwrap(), None);
    let (task, runs) = s.world.create(&["TC-04"]).await;
    sqlx::query("update tasks set created_by = null where id = $1").bind(task).execute(pool).await.unwrap();
    let executor = protocol::RoleModel { source: protocol::ModelSource::OpenAiApi, model: Some("角色里配的模型".into()), effort: Some("high".into()) };
    let issue = || openai_proxy::grant_for_run(pool, s.world.node, runs[0], &executor, 600);
    assert_eq!(issue().await.unwrap(), None, "没有发起人就不发授权");
    sqlx::query("update tasks set created_by = $2 where id = $1").bind(task).bind(s.user).execute(pool).await.unwrap();
    let grant = issue().await.unwrap().unwrap();
    sqlx::query("update runs set status = 'assigned', device_id = (select id from devices limit 1) where id = $1").bind(runs[0]).execute(pool).await.unwrap();
    assert_eq!(s.ask(ask_body(grant)).await.0, StatusCode::OK);
    assert_eq!(s.seen.lock().unwrap()[0].1["reasoning"]["effort"], "high", "强度用节点角色选的");
}
