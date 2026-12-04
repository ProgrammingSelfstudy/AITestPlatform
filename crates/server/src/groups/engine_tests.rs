//! 一轮发言的端到端（假节点、假 OpenAI 接口，不花任何额度）。

use std::time::Duration;

use protocol::{CheckStatus, GroupAction, GroupTurn, GroupTurnDone, ModelSource, RoleSlot, ServerMsg};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use tokio::sync::mpsc::UnboundedReceiver;
use uuid::Uuid;

use super::engine::{self, advance};
use super::scheduler::Decision;
use super::tests::{World, say, world};

fn report(roles: &[&str], status: CheckStatus) -> protocol::RolesReport {
    let roles: Vec<Value> = roles
        .iter()
        .map(|id| json!({ "id": id, "name": id, "slot": RoleSlot::Planner, "source": ModelSource::ClaudeCli, "default": { "model": "test-model" }, "models": [], "key_configured": false, "check": { "status": status } }))
        .collect();
    serde_json::from_value(json!({ "roles": roles })).expect("角色摘要的测试数据要和协议一致")
}

/// 给建群人接一个假节点，三个 AI 成员的角色都检测通过。
async fn node(w: &World) -> (Uuid, UnboundedReceiver<ServerMsg>) {
    let id: Uuid = sqlx::query_scalar("insert into nodes (id, caps, online, owner_user_id, last_seen) values (gen_random_uuid(), '{}', true, $1, now()) returning id").bind(w.user).fetch_one(w.state.pool()).await.unwrap();
    let rx = w.state.connect_fake_node(id).await;
    w.state.set_roles_report_for_test(id, report(&["role-老张", "role-小王", "role-小李"], CheckStatus::Ok));
    (id, rx)
}

fn turn(rx: &mut UnboundedReceiver<ServerMsg>) -> GroupTurn {
    match rx.try_recv() {
        Ok(ServerMsg::GroupTurn(t)) => t,
        other => panic!("应该下发一轮发言：{other:?}"),
    }
}

fn reply(t: &GroupTurn, text: &str, mentions: &[&str], actions: Vec<(&str, Value)>) -> GroupTurnDone {
    GroupTurnDone {
        turn_id: t.turn_id,
        ok: true,
        text: text.into(),
        mentions: mentions.iter().map(|s| s.to_string()).collect(),
        actions: actions.into_iter().map(|(kind, args)| GroupAction { kind: kind.into(), args, why: String::new() }).collect(),
        error: String::new(),
    }
}

async fn group_row(pool: &PgPool, group: Uuid) -> (String, String, i32) {
    let r = sqlx::query("select status, pause_reason, used_turns from groups where id = $1").bind(group).fetch_one(pool).await.unwrap();
    (r.get("status"), r.get("pause_reason"), r.get("used_turns"))
}

async fn statuses(pool: &PgPool, group: Uuid) -> Vec<(String, String)> {
    sqlx::query("select kind, status from group_actions where group_id = $1 order by created_at, kind")
        .bind(group)
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("kind"), r.get("status")))
        .collect()
}

#[tokio::test]
async fn 同时只有一人发言_回完按点名排下一个_别的节点冒送被忽略() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    assert_eq!(advance(w.state.clone(), w.group).await.unwrap(), Decision::Speak(w.lead));
    let t = turn(&mut rx);
    assert_eq!((t.member_id, t.role_id.as_str()), (w.lead, "role-老张"));
    // 还在发言：再推进也不会发第二轮
    advance(w.state.clone(), w.group).await.unwrap();
    assert!(rx.try_recv().is_err());
    engine::on_node_done(&w.state, Uuid::new_v4(), reply(&t, "冒充的", &[], vec![])).await.unwrap();
    assert_eq!(group_row(pool, w.group).await.2, 1);

    engine::on_node_done(&w.state, n, reply(&t, "小王看一下登录", &["小王"], vec![])).await.unwrap();
    assert_eq!(turn(&mut rx).member_id, w.login);
    let fake: i64 = sqlx::query_scalar("select count(*) from group_messages where text = '冒充的'").fetch_one(pool).await.unwrap();
    assert_eq!(fake, 0);
}

#[tokio::test]
async fn 思考期间别人发来的点名_不会被自己随后的回复盖掉() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    say(pool, w.group, w.chair, "human", "补充一句", &[w.lead]).await;
    engine::on_node_done(&w.state, n, reply(&t, "收到", &[], vec![])).await.unwrap();
    let again = turn(&mut rx);
    assert_eq!(again.member_id, w.lead);
    assert!(again.packet.contains("补充一句"));
}

#[tokio::test]
async fn 轮数到上限停住并在群里写明原因() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    sqlx::query("update groups set budget_turns = 1 where id = $1").bind(w.group).execute(pool).await.unwrap();
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "小王看一下", &["小王"], vec![])).await.unwrap();
    assert!(rx.try_recv().is_err());
    let (status, reason, used) = group_row(pool, w.group).await;
    assert_eq!((status.as_str(), used), ("paused", 1));
    assert!(reason.contains("1/1"), "{reason}");
    let note: bool = sqlx::query_scalar("select exists(select 1 from group_messages where group_id = $1 and author_kind = 'system' and text like '已停住：%')").bind(w.group).fetch_one(pool).await.unwrap();
    assert!(note);
}

#[tokio::test]
async fn 动作要过岗位和证据核对_只有组长能改档案_反驳让字段进争议_裁决解除() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "记进档案，请评审", &["小李"], vec![("update_dossier", json!({"field": "登录流程", "value": "邮箱登录 {{account.password}}"}))])).await.unwrap();

    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.reviewer);
    engine::on_node_done(
        &w.state,
        n,
        reply(&t, "不对", &[], vec![
            ("rebut", json!({"target": "dossier:登录流程", "reason": "没依据"})),
            ("update_dossier", json!({"field": "登录流程", "value": "手机号登录"})),
            ("rule", json!({"target": "x", "decision": "y"})),
            ("rebut", json!({"target": "dossier:登录流程", "reason": "需求写的是手机号", "evidence": ["REQ-01"]})),
        ]),
    )
    .await
    .unwrap();
    let got = statuses(pool, w.group).await;
    assert_eq!(got.iter().filter(|(_, s)| s == "rejected").count(), 3, "{got:?}");
    let d = sqlx::query("select version, content, disputed from dossier_versions where group_id = $1 order by version desc limit 1").bind(w.group).fetch_one(pool).await.unwrap();
    assert_eq!(d.get::<i32, _>("version"), 2);
    // 占位符原样保留，评审员的越权改动没有生效
    assert_eq!(d.get::<Value, _>("content")["登录流程"], json!("邮箱登录 {{account.password}}"));
    let objection: String = d.get::<Value, _>("disputed")["登录流程"].as_str().unwrap().to_string();

    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.lead, "有新消息，阶段负责人接着说");
    engine::on_node_done(&w.state, n, reply(&t, "裁决", &[], vec![("rule", json!({"target": objection, "decision": "按 REQ-01"}))])).await.unwrap();
    let disputed: Value = sqlx::query_scalar("select disputed from dossier_versions where group_id = $1 order by version desc limit 1").bind(w.group).fetch_one(pool).await.unwrap();
    assert_eq!(disputed, json!({}));
}

#[tokio::test]
async fn 阻塞问题让推进暂停_回答之后接着走() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "缺 UI 图", &["小王"], vec![("ask_chairman", json!({"question": "有 UI 图吗？", "blocking": true}))])).await.unwrap();
    assert!(rx.try_recv().is_err());
    let to_chair: bool = sqlx::query_scalar("select exists(select 1 from group_messages where group_id = $1 and $2 = any(mentions) and author_kind = 'ai')").bind(w.group).bind(w.chair).fetch_one(pool).await.unwrap();
    assert!(to_chair, "提问要 @主席");
    assert_eq!(group_row(pool, w.group).await.0, "active");
    sqlx::query("update group_actions set status = 'confirmed' where group_id = $1").bind(w.group).execute(pool).await.unwrap();
    advance(w.state.clone(), w.group).await.unwrap();
    assert_eq!(turn(&mut rx).member_id, w.login);
}

#[tokio::test]
async fn 节点不在线_角色没检测通过_额度用完_断线_超时都如实停住() {
    let w = world().await;
    let pool = w.state.pool();
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    assert!(matches!(advance(w.state.clone(), w.group).await.unwrap(), Decision::Stop(r) if r.contains("没有在线的节点")));
    assert_eq!(group_row(pool, w.group).await.2, 0, "没发出去不扣轮数");

    let (n, mut rx) = node(&w).await;
    let resume = || async {
        sqlx::query("update groups set status = 'active', pause_reason = '' where id = $1").bind(w.group).execute(pool).await.unwrap();
        advance(w.state.clone(), w.group).await.unwrap()
    };
    w.state.set_roles_report_for_test(n, report(&["role-老张"], CheckStatus::Unchecked));
    assert!(matches!(resume().await, Decision::Stop(r) if r.contains("没有检测通过的角色")));
    w.state.set_roles_report_for_test(n, report(&["role-老张"], CheckStatus::Ok));

    resume().await;
    let t = turn(&mut rx);
    let failed = GroupTurnDone { turn_id: t.turn_id, ok: false, text: String::new(), mentions: vec![], actions: vec![], error: "额度用完".into() };
    engine::on_node_done(&w.state, n, failed).await.unwrap();
    assert!(rx.try_recv().is_err(), "不自动重试");
    assert!(group_row(pool, w.group).await.1.contains("额度用完"));

    // 失败没有把点名当成已回应
    resume().await;
    assert_eq!(turn(&mut rx).member_id, w.lead);
    engine::node_gone(&w.state, n).await.unwrap();
    assert!(group_row(pool, w.group).await.1.contains("节点断线"));

    resume().await;
    let t = turn(&mut rx);
    engine::expire_stale(&w.state, Duration::ZERO).await.unwrap();
    assert!(group_row(pool, w.group).await.1.contains("超过时限"));
    // 过期之后才到的结果不收
    engine::on_node_done(&w.state, n, reply(&t, "迟到", &[], vec![])).await.unwrap();
    let late: i64 = sqlx::query_scalar("select count(*) from group_messages where text = '迟到'").fetch_one(pool).await.unwrap();
    assert_eq!(late, 0);
}

#[tokio::test]
async fn 群消息和档案里不落明文凭证() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "密码是 password = \"hunter2\"", &[], vec![("update_dossier", json!({"field": "备注", "value": ["sk-abcdefghijklmnopqrstuvwx"]}))])).await.unwrap();
    let all: String = sqlx::query_scalar(
        "select concat((select string_agg(text, ' ') from group_messages), (select string_agg(args::text, ' ') from group_actions), (select string_agg(content::text, ' ') from dossier_versions))",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!all.contains("hunter2") && !all.contains("sk-abc"), "{all}");
}

#[tokio::test]
async fn 服务端角色没设上限不调用_如实停住() {
    let w = world().await;
    let pool = w.state.pool();
    let role: Uuid = sqlx::query_scalar("insert into server_roles (name, slot, model, input_price_micro, output_price_micro, max_output_tokens) values ('组长','planner','test-model',1,1,1000) returning id").fetch_one(pool).await.unwrap();
    sqlx::query("update group_members set node_role_id = null, server_role_id = $2 where id = $1").bind(w.lead).bind(role).execute(pool).await.unwrap();
    let dir = std::env::temp_dir().join(format!("group-openai-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    w.state.set_openai_settings(crate::openai::OpenAiSettings { base_url: "http://127.0.0.1:1".into(), key_file: dir.join("none"), base_url_file: None });
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    for _ in 0..200 {
        if group_row(pool, w.group).await.0 == "paused" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (status, reason, _) = group_row(pool, w.group).await;
    assert_eq!(status, "paused");
    assert!(reason.contains("OpenAI"), "{reason}");
    std::fs::remove_dir_all(dir).unwrap();
}
