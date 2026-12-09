//! 需求摘要：分段、解析、费用上限、额度用完留在排队、脱敏（假的 OpenAI 接口，不花钱）。

use std::sync::{Arc, Mutex};

use axum::Router;
use serde_json::{Value, json};

use super::*;
use crate::groups::tests::world;
use crate::project_docs::{Target, ingest};

type Seen = Arc<Mutex<Vec<Value>>>;

fn answer(text: &str) -> Value {
    json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "output_text", "text": text}]}], "usage": {"input_tokens": 1000, "output_tokens": 100}})
}

/// 假接口：按顺序回答，记下收到的正文。
async fn fake(replies: Vec<Value>) -> (String, Seen) {
    let seen: Seen = Default::default();
    let record = seen.clone();
    let router = Router::new().route(
        "/v1/responses",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let mut seen = record.lock().unwrap();
            let reply = replies[seen.len().min(replies.len() - 1)].clone();
            seen.push(body);
            async move { axum::Json(reply) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

/// 配好假接口、Key、月上限、摘要角色；返回 (群世界, 文档, 收到的请求)。
async fn setup(replies: Vec<Value>, content: &str, cap_micro: i64) -> (crate::groups::tests::World, Uuid, Seen) {
    use std::os::unix::fs::PermissionsExt;
    let w = world().await;
    let pool = w.state.pool();
    let (url, seen) = fake(replies).await;
    let key_file = std::env::temp_dir().join(format!("openai-{}.key", Uuid::new_v4()));
    std::fs::write(&key_file, "sk-test-synthetic1111111111").unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    w.state.set_openai_settings(crate::openai::OpenAiSettings { base_url: url, key_file, base_url_file: None });
    let role: Uuid = sqlx::query_scalar("insert into server_roles (name, slot, model, input_price_micro, output_price_micro, max_output_tokens) values ('整理', 'planner', '角色里配的模型', 1000000, 4000000, 1000) returning id")
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::query("update openai_settings set monthly_cap_micro = 100000000, summary_role_id = $1, summary_cap_micro = $2").bind(role).bind(cap_micro).execute(pool).await.unwrap();
    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    let doc = ingest(pool, project, w.user, "", content, Target::Named("活动".into()), None).await.unwrap().doc_id;
    (w, doc, seen)
}

async fn status(pool: &PgPool, doc: Uuid) -> (String, String, String, Vec<String>) {
    sqlx::query_as("select summary_status, summary_error, summary, keywords from project_docs where id = $1").bind(doc).fetch_one(pool).await.unwrap()
}

#[test]
fn 按条目分段_单条不切开() {
    let big = "字".repeat(PART_CHARS - 100);
    let items = vec![("REQ-1".to_string(), "a".to_string(), big.clone()), ("REQ-2".to_string(), "b".to_string(), "短".to_string()), ("REQ-3".to_string(), "c".to_string(), big)];
    let p = parts(&items);
    assert_eq!(p.len(), 2);
    assert!(p[0].starts_with("【REQ-1】a\n") && p[0].contains("【REQ-2】b"));
    assert!(p[1].starts_with("【REQ-3】c\n"));
}

#[test]
fn 解析回复() {
    let (s, k) = parse("好的：\n{\"summary\": \" 做签到 \", \"keywords\": [\"签到\", \"签到\", \"\", \"金币\"]}").unwrap();
    assert_eq!((s.as_str(), k), ("做签到", vec!["签到".to_string(), "金币".to_string()]));
    assert!(parse("没有 JSON").is_none());
    assert!(parse("{\"summary\": \"\"}").is_none());
}

#[tokio::test]
async fn 写好摘要_关键词入库_费用记在上传人名下() {
    let (w, doc, seen) = setup(vec![answer(r#"{"summary": "国庆签到活动（REQ-01）", "keywords": ["签到"]}"#)], "# 签到\n每天一次", 1_000_000).await;
    let pool = w.state.pool();
    assert!(step(&w.state).await.unwrap());
    let (s, _, summary, keywords) = status(pool, doc).await;
    assert_eq!((s.as_str(), summary.as_str(), keywords), ("done", "国庆签到活动（REQ-01）", vec!["签到".to_string()]));
    let body = &seen.lock().unwrap()[0];
    assert_eq!(body["model"], "角色里配的模型");
    assert!(body["input"].to_string().contains("【REQ-"));
    let user: Uuid = sqlx::query_scalar("select user_id from api_usage").fetch_one(pool).await.unwrap();
    assert_eq!(user, w.user);
    // 没有排队的了
    assert!(!step(&w.state).await.unwrap());
}

#[tokio::test]
async fn 预计超过每份上限_不调用_标失败() {
    let (w, doc, seen) = setup(vec![answer("{}")], "# 签到\n每天一次", 1).await;
    step(&w.state).await.unwrap();
    let (s, why, _, _) = status(w.state.pool(), doc).await;
    assert_eq!(s, "failed");
    assert!(why.contains("每份摘要上限"), "{why}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn 月上限用完_留在排队写明原因() {
    let (w, doc, seen) = setup(vec![answer("{}")], "# 签到\n每天一次", 1_000_000).await;
    sqlx::query("update openai_settings set monthly_cap_micro = 1").execute(w.state.pool()).await.unwrap();
    assert!(!step(&w.state).await.unwrap());
    let (s, why, _, _) = status(w.state.pool(), doc).await;
    assert_eq!(s, "pending");
    assert!(why.contains("上限"), "{why}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn 没选摘要角色_不处理() {
    let (w, doc, _) = setup(vec![answer("{}")], "# 签到\n每天一次", 1_000_000).await;
    sqlx::query("update openai_settings set summary_role_id = null").execute(w.state.pool()).await.unwrap();
    assert!(!step(&w.state).await.unwrap());
    assert_eq!(status(w.state.pool(), doc).await.0, "pending");
}

#[tokio::test]
async fn 长文档分段写再合成() {
    let body = "字".repeat(PART_CHARS - 1000);
    let content = format!("# 一\n{body}\n# 二\n{body}");
    let (w, doc, seen) = setup(
        vec![answer(r#"{"summary": "第一段", "keywords": ["一"]}"#), answer(r#"{"summary": "第二段", "keywords": ["二"]}"#), answer(r#"{"summary": "合成", "keywords": ["全"]}"#)],
        &content,
        50_000_000,
    )
    .await;
    step(&w.state).await.unwrap();
    assert_eq!(status(w.state.pool(), doc).await.2, "合成");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen[2]["input"].to_string().contains("第一段") && seen[2]["input"].to_string().contains("第二段"));
}
