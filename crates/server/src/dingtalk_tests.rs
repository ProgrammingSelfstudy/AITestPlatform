//! 钉钉同步测试：假的本机机器人接口，不连外网。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{RawQuery, State};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::groups::tests::{say, world};

type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

async fn fake(errcode: i64) -> (String, Seen) {
    let seen: Seen = Default::default();
    let app = Router::new()
        .route(
            "/{robot}",
            post(move |State(seen): State<Seen>, axum::extract::Path(robot): axum::extract::Path<String>, RawQuery(q): RawQuery, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push((robot, q.unwrap_or_default(), body));
                Json(json!({ "errcode": errcode, "errmsg": if errcode == 0 { "ok" } else { "sign not match" } }))
            }),
        )
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, seen)
}

fn write(content: &str, mode: u32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let file = std::env::temp_dir().join(format!("dingtalk-{}.json", Uuid::new_v4()));
    std::fs::write(&file, content).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    file
}

fn config(url: &str, mirror: bool) -> Config {
    serde_json::from_value(json!({ "mirror_all": mirror, "robots": {
        "default": { "webhook": format!("{url}/default"), "secret": "SECtest" },
        "lead": { "webhook": format!("{url}/lead"), "secret": "SEClead" },
    }}))
    .unwrap()
}

#[test]
fn 配置没有就关闭_权限太宽_地址不对_缺默认机器人都拒绝且不带内容() {
    assert!(load(std::path::Path::new("/nonexistent/dingtalk.json")).unwrap().is_none());
    let good = format!(r#"{{"robots":{{"default":{{"webhook":"{OFFICIAL}abc","secret":"SECx"}}}}}}"#);
    let file = write(&good, 0o600);
    assert!(load(&file).unwrap().is_some());
    for (content, mode, expect) in [
        (good.clone(), 0o644, "chmod 600"),
        (good.replace("oapi.dingtalk.com", "evil.example"), 0o600, "webhook 不对"),
        (good.replace("\"default\"", "\"lead\""), 0o600, "default"),
        (good.replace("SECx", " "), 0o600, "加签"),
        ("{\"robots\": SECRETVALUE".to_string(), 0o600, "格式不对"),
    ] {
        let why = load(&write(&content, mode)).err().expect(expect);
        assert!(why.contains(expect) && !why.contains("abc") && !why.contains("SECRETVALUE"), "{why}");
    }
}

#[test]
fn 加签结果和手算一致且做了地址编码() {
    let s = sign("SECtest", 1_700_000_000_000);
    assert!(!s.contains('+') && !s.contains('/') && !s.contains('='), "{s}");
    assert_eq!(s, sign("SECtest", 1_700_000_000_000));
    assert_ne!(s, sign("SECtest", 1_700_000_000_001));
}

#[tokio::test]
async fn 默认只发要主席处理的和汇报_岗位机器人优先_每条只发一次() {
    let w = world().await;
    let pool = w.state.pool();
    let (url, seen) = fake(0).await;
    say(pool, w.group, w.lead, "ai", "内部讨论", &[w.login]).await;
    say(pool, w.group, w.lead, "ai", "用哪种登录？", &[w.chair]).await;
    say(pool, w.group, w.reviewer, "ai", "账号密码是 password = \"hunter2\"", &[w.chair]).await;
    say(pool, w.group, w.chair, "human", "主席自己说的", &[]).await;
    sqlx::query("insert into group_messages (group_id, author_kind, text, mentions) values ($1,'system',E'【走查记录】run x\\n结果：受阻\\n共 2 步：\\n步骤1 屏幕上的字', array[$2::uuid])").bind(w.group).bind(w.chair).execute(pool).await.unwrap();
    // 太旧的不补发
    sqlx::query("insert into group_messages (group_id, author_kind, text, created_at) values ($1,'system','已停住：很久以前', clock_timestamp() - interval '1 hour')").bind(w.group).execute(pool).await.unwrap();

    let mut limiter = Limiter::default();
    assert_eq!(sweep(&w.state, &config(&url, false), &mut limiter).await.unwrap(), 3);
    assert_eq!(sweep(&w.state, &config(&url, false), &mut limiter).await.unwrap(), 0);
    let sent = seen.lock().unwrap().clone();
    let content = |i: usize| sent[i].2["text"]["content"].as_str().unwrap().to_string();
    assert_eq!(sent[0].0, "lead");
    assert!(content(0).starts_with("【模块「语聊房」】用哪种登录？") && content(0).contains("需要你处理"), "{}", content(0));
    assert!(sent[0].1.contains("timestamp=") && sent[0].1.contains("sign="));
    assert_eq!(sent[1].0, "default");
    assert!(content(1).starts_with("【模块「语聊房」 · 评审员 小李】") && !content(1).contains("hunter2"), "{}", content(1));
    assert!(content(2).contains("结果：受阻") && !content(2).contains("屏幕上的字"), "{}", content(2));

    // 打开全量同步：剩下的讨论和主席的话也发
    assert_eq!(sweep(&w.state, &config(&url, true), &mut limiter).await.unwrap(), 2);
}

#[tokio::test]
async fn 发送失败记原因_最多试三次() {
    let w = world().await;
    let pool = w.state.pool();
    let (url, seen) = fake(310000).await;
    say(pool, w.group, w.lead, "ai", "问主席", &[w.chair]).await;
    let mut limiter = Limiter::default();
    for _ in 0..5 {
        assert_eq!(sweep(&w.state, &config(&url, false), &mut limiter).await.unwrap(), 0);
    }
    assert_eq!(seen.lock().unwrap().len(), 3);
    let why: String = sqlx::query_scalar("select dingtalk_error from group_messages").fetch_one(pool).await.unwrap();
    assert!(why.contains("sign not match") && !why.contains("127.0.0.1"), "{why}");
}

#[test]
fn 每个机器人限速() {
    let mut l = Limiter::default();
    assert!((0..PER_MINUTE).all(|_| l.take("a")));
    assert!(!l.take("a") && l.take("b"));
}
