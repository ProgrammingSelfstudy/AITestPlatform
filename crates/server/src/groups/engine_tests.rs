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

/// 提交一版需求文档，挂在「语聊房」模块名下（和页面发起生成时一样）。
async fn doc(pool: &PgPool, content: &str) -> Uuid {
    let id: Uuid = sqlx::query_scalar("insert into project_docs (project_id, sha256, content, created_at) select id, md5($1), $1, clock_timestamp() from projects limit 1 returning id").bind(content).fetch_one(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    super::requirements::ensure(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    submitted(pool, "语聊房", id).await;
    id
}

async fn submitted(pool: &PgPool, module: &str, doc: Uuid) {
    let node: Uuid = sqlx::query_scalar("insert into nodes (id, caps, online, last_seen) values (gen_random_uuid(), '{}', false, now()) returning id").fetch_one(pool).await.unwrap();
    sqlx::query(
        "insert into casegen_requests (project_id, module_id, doc_id, node_id, requested_by, ui_links, status)
         select m.project_id, m.id, $2, $3, (select id from users order by created_at limit 1), '[]', 'finished' from modules m where m.name = $1",
    )
    .bind(module)
    .bind(doc)
    .bind(node)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn 模块群只看本模块提交过的需求文档_不借别的模块的() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    sqlx::query("insert into modules (project_id, name) select project_id, '签到' from groups where id = $1").bind(w.group).execute(pool).await.unwrap();
    let other: Uuid = sqlx::query_scalar("insert into project_docs (project_id, sha256, content) select project_id, 'x', $2 from groups where id = $1 returning id").bind(w.group).bind("## 签到规则\n每天一次").fetch_one(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    super::requirements::ensure(&mut tx, other).await.unwrap();
    tx.commit().await.unwrap();
    submitted(pool, "签到", other).await;

    let t = ask(&w, &mut rx, w.lead, "看需求").await;
    assert!(t.packet.contains("本模块没有需求文档") && !t.packet.contains("签到规则"), "{}", t.packet);
    engine::on_node_done(&w.state, n, reply(&t, "查一下", &[], vec![("read_req", json!({"codes": ["REQ-01"]}))])).await.unwrap();
    let accepted: i64 = sqlx::query_scalar("select count(*) from group_actions where kind = 'read_req' and status = 'pending'").fetch_one(pool).await.unwrap();
    assert_eq!(accepted, 0, "别的模块的编号读不到");

    // 本模块提交过之后只看自己的，哪怕别的模块的文档更新
    let own = doc(pool, "## 开房条件\n要等级").await;
    sqlx::query("update project_docs set created_at = clock_timestamp() + interval '1 hour' where id = $1").bind(other).execute(pool).await.unwrap();
    assert_eq!(super::requirements::group_doc(pool, sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap(), sqlx::query_scalar("select module_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap()).await.unwrap(), Some(own));
}

async fn codes(pool: &PgPool, doc: Uuid) -> Vec<(String, String)> {
    sqlx::query("select code, title from requirement_items where doc_id = $1 order by seq").bind(doc).fetch_all(pool).await.unwrap().iter().map(|r| (r.get("code"), r.get("title"))).collect()
}

#[tokio::test]
async fn 需求新版本里标题没变的沿用编号() {
    let w = world().await;
    let pool = w.state.pool();
    let v1 = doc(pool, "## 登录\n邮箱\n## 开房\n要等级").await;
    let v2 = doc(pool, "## 签到\n每天\n## 开房\n改了\n## 登录\n邮箱").await;
    assert_eq!(codes(pool, v1).await, [("REQ-01".into(), "登录".into()), ("REQ-02".into(), "开房".into())]);
    assert_eq!(codes(pool, v2).await, [("REQ-03".into(), "签到".into()), ("REQ-02".into(), "开房".into()), ("REQ-01".into(), "登录".into())]);
}

#[tokio::test]
async fn 输入包只带需求标题_读正文和搜旧消息在下一轮带进来_只带一次() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    doc(pool, "## 登录方式\n只支持邮箱验证码XYZ\n## 开房\n需要等级三").await;
    let old = say(pool, w.group, w.chair, "human", "很久以前说过：房主要实名", &[]).await;
    for i in 0..30 {
        say(pool, w.group, w.chair, "human", &format!("闲聊{i}"), &[]).await;
    }
    say(pool, w.group, w.chair, "human", "小王看登录", &[w.login]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    assert!(t.packet.contains("REQ-01 登录方式") && !t.packet.contains("验证码XYZ"));
    engine::on_node_done(&w.state, n, reply(&t, "我查一下", &["组长"], vec![("read_req", json!({"codes": ["REQ-01"]})), ("search_chat", json!({"query": "实名"})), ("read_req", json!({"codes": ["REQ-99"]}))])).await.unwrap();
    // 查东西的人先接着说，哪怕他点了别人
    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.login);
    assert!(t.packet.contains("验证码XYZ") && t.packet.contains(&format!("[{old}]")), "{}", t.packet);
    engine::on_node_done(&w.state, n, reply(&t, "看到了", &[], vec![])).await.unwrap();
    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.lead);
    assert!(!t.packet.contains("上一轮要查的内容"));
    let got = statuses(pool, w.group).await;
    assert_eq!(got.iter().filter(|(_, s)| s == "confirmed").count(), 2, "{got:?}");
    assert_eq!(got.iter().filter(|(_, s)| s == "rejected").count(), 1, "{got:?}");
}

#[tokio::test]
async fn 组长结束阶段_写纪要后停下等主席_纪要进以后的输入包() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "摸底完了", &["小王"], vec![("close_stage", json!({"summary": "确认只有邮箱登录"}))])).await.unwrap();
    assert!(rx.try_recv().is_err());
    let (status, reason, _) = group_row(pool, w.group).await;
    assert!(status == "paused" && reason.contains("摸底"), "{reason}");
    let stage: String = sqlx::query_scalar("select stage from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    assert_eq!(stage, "discover", "阶段不自动切");
    sqlx::query("update groups set status = 'active' where id = $1").bind(w.group).execute(pool).await.unwrap();
    advance(w.state.clone(), w.group).await.unwrap();
    assert!(turn(&mut rx).packet.contains("确认只有邮箱登录"));
}

#[tokio::test]
async fn 需求很多时输入包大小有上限() {
    let w = world().await;
    let pool = w.state.pool();
    let big: String = (0..800).map(|i| format!("## 第{i}条很长的需求标题凑字数凑字数\n正文\n")).collect();
    doc(pool, &big).await;
    let members = super::context::members(pool, w.group).await.unwrap();
    let packet = super::context::build(pool, w.group, &members[1]).await.unwrap();
    assert!(packet.text.contains("条没列出"));
    assert!(packet.text.chars().count() < super::context::REQ_INDEX_CHARS + 2000);
}

#[tokio::test]
async fn 同一人连着查两轮后_先让被点名的人说_没答的问题进输入包() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "开始", &[w.lead]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let search = || vec![("search_chat", json!({"query": "开始"}))];
    let t = turn(&mut rx);
    let mut actions = search();
    actions.push(("ask_chairman", json!({"question": "有测试环境吗？"})));
    engine::on_node_done(&w.state, n, reply(&t, "我查查", &["小李"], actions)).await.unwrap();
    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.lead, "第一次查完接着说");
    assert!(t.packet.contains("不要换个说法重复问") && t.packet.contains("老张（组长）问：有测试环境吗？"));
    engine::on_node_done(&w.state, n, reply(&t, "再查查", &[], search())).await.unwrap();
    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.reviewer, "连着两轮了，被点名的先说");
    engine::on_node_done(&w.state, n, reply(&t, "好", &[], vec![])).await.unwrap();
    assert_eq!(turn(&mut rx).member_id, w.lead, "然后回到查东西的人");
}

/// 建群人的节点上多一个检测通过的执行员和一台空闲手机。
async fn walk_node(w: &World) -> (Uuid, UnboundedReceiver<ServerMsg>) {
    let (n, rx) = node(w).await;
    let mut r = report(&["role-老张", "role-小王", "role-小李", "exec"], CheckStatus::Ok);
    let exec = r.roles.last_mut().unwrap();
    (exec.config.slot, exec.config.source) = (RoleSlot::Executor, ModelSource::CodexExec);
    w.state.set_roles_report_for_test(n, r);
    sqlx::query("insert into devices (node_id, serial, platform, model, status, last_seen) values ($1,'S1','android','m','idle',now())").bind(n).execute(w.state.pool()).await.unwrap();
    (n, rx)
}

fn walk(goal: &str) -> Vec<(&'static str, Value)> {
    vec![("request_walkthrough", json!({"goal": goal, "account": "none"}))]
}

/// 领走排队的走查并上报几步。
async fn run_walk(pool: &PgPool, n: Uuid, risky: bool) -> Uuid {
    let c = crate::runs::claim_next(pool, n).await.unwrap().expect("应该有排队的走查");
    assert_eq!(c.kind, protocol::RunKind::Walkthrough);
    assert!(c.case.code.starts_with("WALK-") && c.case.expected.is_empty());
    crate::runs::mark_started(pool, n, c.run_id).await.unwrap();
    let tool = if risky { "risk_blocked" } else { "tap" };
    let step = protocol::Step { run_id: c.run_id, idx: 1, at_ms: 0, tool: tool.into(), args: json!({"target": "Go live"}), result: json!({"new_labels": ["开房页"]}), file_ref: Some("shots/01_after.png".into()) };
    crate::runs::record_step(pool, n, &step).await.unwrap();
    crate::runs::executor_done(pool, n, &protocol::ExecutorDone { run_id: c.run_id, result: protocol::Verdict::Passed, reason: "首页点 Go live 进入开房页".into(), cost: None }).await.unwrap();
    crate::runs::judge_done(pool, n, &protocol::JudgeDone { cleanup_failed: false, run_id: c.run_id, judge_status: protocol::JudgeStatus::NotRun, final_result: protocol::FinalResult::Uncertain, items: vec![] }).await.unwrap();
    c.run_id
}

async fn ask_walk(w: &World, n: Uuid, rx: &mut UnboundedReceiver<ServerMsg>, budget: i32) {
    sqlx::query("update groups set budget_walkthroughs = $2 where id = $1").bind(w.group).bind(budget).execute(w.state.pool()).await.unwrap();
    say(w.state.pool(), w.group, w.chair, "human", "走查开房", &[w.login]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(rx);
    assert!(t.packet.contains(&format!("已用 0/{budget} 次")));
    engine::on_node_done(&w.state, n, reply(&t, "我走一遍", &["组长"], walk("从首页走到开房页"))).await.unwrap();
}

#[tokio::test]
async fn 走查排成任务_进行中不推进_结束后记录发回群里并接着走() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = walk_node(&w).await;
    ask_walk(&w, n, &mut rx, 1).await;
    assert!(rx.try_recv().is_err(), "走查进行中不该有人发言");
    assert!(matches!(advance(w.state.clone(), w.group).await.unwrap(), Decision::Wait(r) if r.contains("走查进行中")));

    let run = run_walk(pool, n, false).await;
    super::walkthrough::report_finished(&w.state).await.unwrap();
    super::walkthrough::report_finished(&w.state).await.unwrap();
    let records: Vec<String> = sqlx::query_scalar("select text from group_messages where group_id = $1 and text like '【走查记录】%'").bind(w.group).fetch_all(pool).await.unwrap();
    assert_eq!(records.len(), 1, "只发一次");
    assert!(records[0].contains("走到了目标") && records[0].contains("步骤1 tap「Go live」 → 新出现：开房页"), "{}", records[0]);
    let evidence: Value = sqlx::query_scalar("select evidence from group_messages where text like '【走查记录】%'").fetch_one(pool).await.unwrap();
    assert_eq!(evidence[0]["run_id"], json!(run));
    // 之前点名组长，走查记录又叫了组长和申请人
    let t = turn(&mut rx);
    assert!(t.packet.contains("【走查记录】"));
    assert!(statuses(pool, w.group).await.contains(&("request_walkthrough".to_string(), "confirmed".to_string())));

    // 次数用完：再申请就停住等主席
    engine::on_node_done(&w.state, n, reply(&t, "再走一次", &[], walk("再走"))).await.unwrap();
    let (status, reason, _) = group_row(pool, w.group).await;
    assert!(status == "paused" && reason.contains("1/1"), "{reason}");
}

#[tokio::test]
async fn 走查碰到高危页面或受阻_叫主席并停住() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = walk_node(&w).await;
    ask_walk(&w, n, &mut rx, 3).await;
    run_walk(pool, n, true).await;
    super::walkthrough::report_finished(&w.state).await.unwrap();
    let to_chair: bool = sqlx::query_scalar("select exists(select 1 from group_messages where text like '【走查记录】%' and $1 = any(mentions))").bind(w.chair).fetch_one(pool).await.unwrap();
    assert!(to_chair);
    assert!(group_row(pool, w.group).await.1.contains("人工"));
    assert!(rx.try_recv().is_err());

    sqlx::query("update groups set status = 'active' where id = $1").bind(w.group).execute(pool).await.unwrap();
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "换个目标", &[], walk("别的路"))).await.unwrap();
    let queued: Option<Uuid> = sqlx::query_scalar("select w.run_id from walkthroughs w join runs r on r.id = w.run_id where r.status = 'queued'").fetch_optional(pool).await.unwrap();
    let queued = queued.expect("第二个走查排上了");
    w.state.cancel_run(queued).await.unwrap();
    assert!(group_row(pool, w.group).await.1.contains("被取消"));
}

#[tokio::test]
async fn 走查没给预算或没有可用执行员时不建任务_评审员不能申请() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    say(pool, w.group, w.chair, "human", "看看", &[w.reviewer]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "走一下", &["小王"], walk("x"))).await.unwrap();
    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.login);
    engine::on_node_done(&w.state, n, reply(&t, "走一下", &[], walk("x"))).await.unwrap();
    assert!(group_row(pool, w.group).await.1.contains("走查次数预算"));
    sqlx::query("update groups set status = 'active', budget_walkthroughs = 2 where id = $1").bind(w.group).execute(pool).await.unwrap();
    say(pool, w.group, w.chair, "human", "再来", &[w.login]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(&mut rx);
    engine::on_node_done(&w.state, n, reply(&t, "走一下", &[], walk("x"))).await.unwrap();
    assert!(group_row(pool, w.group).await.1.contains("执行员"));
    let runs: i64 = sqlx::query_scalar("select count(*) from runs").fetch_one(pool).await.unwrap();
    assert_eq!(runs, 0);
}

/// 建群人的节点上有检测通过的「测试用例」角色。
async fn writer_node(w: &World) -> (Uuid, UnboundedReceiver<ServerMsg>) {
    let (n, rx) = node(w).await;
    let mut r = report(&["role-老张", "role-小王", "role-小李", "writer"], CheckStatus::Ok);
    let writer = r.roles.last_mut().unwrap();
    (writer.config.slot, writer.config.source) = (RoleSlot::CaseWriter, ModelSource::CodexExec);
    w.state.set_roles_report_for_test(n, r);
    (n, rx)
}

async fn screenshot(w: &World) {
    sqlx::query("insert into module_screenshots (module_id, name, content_type, bytes, sha256) select module_id, '首页', 'image/png', '\\x89504e47'::bytea, 'abc' from groups where id = $1").bind(w.group).execute(w.state.pool()).await.unwrap();
}

async fn tasks_of(pool: &PgPool, group: Uuid) -> Vec<(i32, String, String)> {
    sqlx::query_as("select no, kind, status from group_tasks where group_id = $1 order by no").bind(group).fetch_all(pool).await.unwrap()
}

/// 主席点名某人，拿到发给他的这一轮。
async fn ask(w: &World, rx: &mut UnboundedReceiver<ServerMsg>, who: Uuid, text: &str) -> GroupTurn {
    while rx.try_recv().is_ok() {}
    sqlx::query("update groups set status = 'active' where id = $1").bind(w.group).execute(w.state.pool()).await.unwrap();
    say(w.state.pool(), w.group, w.chair, "human", text, &[who]).await;
    advance(w.state.clone(), w.group).await.unwrap();
    let t = turn(rx);
    assert_eq!(t.member_id, who);
    t
}

/// 收掉还在进行的发言，让群空下来。
async fn quiet(w: &World, n: Uuid, rx: &mut UnboundedReceiver<ServerMsg>) {
    while let Ok(ServerMsg::GroupTurn(t)) = rx.try_recv() {
        engine::on_node_done(&w.state, n, reply(&t, "知道了", &[], vec![])).await.unwrap();
    }
}

const CASE_YAML: &str = "id: G1\ntitle: 邮箱登录成功\nlevel: 简单流程\nplatform: [android]\nsteps:\n  - 输入 {{account.username}} 登录\nexpected:\n  - 进入首页\n";

#[tokio::test]
async fn 分工出用例_缺预算和截图时叫主席_生成复核完发回群里_反驳让用例待人工确认() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = writer_node(&w).await;
    doc(pool, "# 登录\n支持邮箱登录").await;
    sqlx::query("update groups set budget_turns = 40 where id = $1").bind(w.group).execute(pool).await.unwrap();
    sqlx::query("insert into dossier_versions (group_id, version, content, disputed) values ($1,1,'{\"登录流程\":\"首页点邮箱登录\",\"开房流程\":\"存疑内容\"}','{\"开房流程\":\"m\"}')").bind(w.group).execute(pool).await.unwrap();

    // 评审员不能派活；出用例不能派给评审员
    let t = ask(&w, &mut rx, w.lead, "分工").await;
    engine::on_node_done(&w.state, n, reply(&t, "分一下", &[], vec![
        ("assign", json!({"to": "小李", "task": "登录", "kind": "cases"})),
        ("assign", json!({"to": "小王", "task": "邮箱登录的正常和异常", "kind": "cases", "codes": ["REQ-01"]})),
    ])).await.unwrap();
    assert_eq!(tasks_of(pool, w.group).await, vec![(1, "cases".into(), "open".into())]);
    let (status, reason, _) = group_row(pool, w.group).await;
    assert!(status == "paused" && reason.contains("出用例次数预算"), "{reason}");
    let to_chair: bool = sqlx::query_scalar("select exists(select 1 from group_messages where author_kind = 'system' and text like '已停住%' and $1 = any(mentions))").bind(w.chair).fetch_one(pool).await.unwrap();
    assert!(to_chair);

    // 给了预算，但没有 UI 图：还是叫主席
    sqlx::query("update groups set status = 'active', budget_casegen = 2 where id = $1").bind(w.group).execute(pool).await.unwrap();
    super::tasks::progress(&w.state).await.unwrap();
    assert!(group_row(pool, w.group).await.1.contains("缺 UI 图"));

    screenshot(&w).await;
    sqlx::query("update groups set status = 'active' where id = $1").bind(w.group).execute(pool).await.unwrap();
    super::tasks::progress(&w.state).await.unwrap();
    super::tasks::progress(&w.state).await.unwrap();
    assert_eq!(tasks_of(pool, w.group).await[0].2, "running");
    quiet(&w, n, &mut rx).await;
    assert!(matches!(advance(w.state.clone(), w.group).await.unwrap(), Decision::Wait(r) if r.contains("用例生成进行中")));

    let claimed = crate::modules::claim(pool, n).await.unwrap().expect("应该排了一个生成请求");
    assert_eq!((claimed.screenshots.len(), claimed.writer_role.as_deref()), (1, Some("writer")));
    assert!(claimed.focus.contains("邮箱登录的正常和异常") && claimed.focus.contains("首页点邮箱登录") && claimed.focus.contains("REQ-01 登录"), "{}", claimed.focus);
    assert!(!claimed.focus.contains("存疑内容"), "有争议的档案字段不能当依据");
    crate::modules::save_outline(pool, n, claimed.id, &crate::modules::OutlineInput { items: vec![crate::modules::OutlineItemInput { title: "邮箱登录成功".into(), scope: String::new(), shots: vec![1] }] }).await.unwrap();
    crate::modules::save_case(pool, n, claimed.id, 1, CASE_YAML).await.unwrap();
    crate::modules::finish(pool, n, claimed.id, &crate::modules::FinishInput { ok: true, detail: "逐条生成完成".into(), cases_text: None }).await.unwrap();
    super::tasks::progress(&w.state).await.unwrap();
    assert_eq!(tasks_of(pool, w.group).await[0].2, "running", "评审复核还没回报，先不发结果");
    let code: String = sqlx::query_scalar("select code from test_cases").fetch_one(pool).await.unwrap();
    crate::modules::review(pool, n, claimed.id, &crate::modules::ReviewInput { ok: true, detail: "复核完成".into(), reviews: vec![crate::modules::ReviewItem { code: code.clone(), verdict: "ok".into(), reason: String::new() }] }).await.unwrap();
    super::tasks::progress(&w.state).await.unwrap();
    assert_eq!(tasks_of(pool, w.group).await[0].2, "done");
    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.reviewer, "结果出来先叫评审员");
    assert!(t.packet.contains(&format!("{code} 邮箱登录成功 reviewed_ok")), "{}", t.packet);

    // 读全文，再带证据反驳
    engine::on_node_done(&w.state, n, reply(&t, "我看看", &[], vec![("read_case", json!({"codes": [code]}))])).await.unwrap();
    let t = turn(&mut rx);
    assert!(t.packet.contains("输入 {{account.username}} 登录") && t.packet.contains("进入首页"), "{}", t.packet);
    engine::on_node_done(&w.state, n, reply(&t, "预期太笼统", &[], vec![("rebut", json!({"target": format!("case:{code}"), "reason": "首页怎么算进入了没说", "evidence": ["REQ-01"]}))])).await.unwrap();
    let (status, note): (String, String) = sqlx::query_as("select review_status, review_note from test_cases").fetch_one(pool).await.unwrap();
    assert!(status == "needs_human" && note.contains("群评审异议（小李（评审员））"), "{status} {note}");

    // 组长裁决：记到用例上，状态仍等人
    let rebuttal: Uuid = sqlx::query_scalar("select message_id from group_actions where kind = 'rebut' and status = 'confirmed'").fetch_one(pool).await.unwrap();
    let t = turn(&mut rx);
    assert_eq!(t.member_id, w.lead);
    engine::on_node_done(&w.state, n, reply(&t, "异议成立", &[], vec![("rule", json!({"target": rebuttal.to_string(), "decision": "预期要写清楚"}))])).await.unwrap();
    let (status, note): (String, String) = sqlx::query_as("select review_status, review_note from test_cases").fetch_one(pool).await.unwrap();
    assert!(status == "needs_human" && note.contains("裁决：预期要写清楚"), "{note}");
}

#[tokio::test]
async fn 生成没做完整就停住告诉主席_一般事项由接活的人交差() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = writer_node(&w).await;
    doc(pool, "# 登录\n支持邮箱登录").await;
    screenshot(&w).await;
    sqlx::query("update groups set budget_turns = 40, budget_casegen = 1 where id = $1").bind(w.group).execute(pool).await.unwrap();
    let t = ask(&w, &mut rx, w.lead, "分工").await;
    engine::on_node_done(&w.state, n, reply(&t, "派了", &[], vec![
        ("assign", json!({"to": "小王", "task": "登录用例", "kind": "cases"})),
        ("assign", json!({"to": "小王", "task": "确认账号类型", "kind": "other"})),
    ])).await.unwrap();
    let claimed = crate::modules::claim(pool, n).await.unwrap().unwrap();
    crate::modules::finish(pool, n, claimed.id, &crate::modules::FinishInput { ok: false, detail: "测试用例角色额度用完".into(), cases_text: None }).await.unwrap();
    super::tasks::progress(&w.state).await.unwrap();
    assert_eq!(tasks_of(pool, w.group).await[0].2, "failed");
    let (status, reason, _) = group_row(pool, w.group).await;
    assert!(status == "paused" && reason.contains("额度用完"), "{reason}");
    let requests: i64 = sqlx::query_scalar("select count(*) from casegen_requests where focus <> ''").fetch_one(pool).await.unwrap();
    assert_eq!(requests, 1, "不自动重试");

    engine::node_gone(&w.state, n).await.unwrap();
    let t = ask(&w, &mut rx, w.login, "交差").await;
    assert!(t.packet.contains("【我的任务单】") && t.packet.contains("#2 事项"), "{}", t.packet);
    engine::on_node_done(&w.state, n, reply(&t, "是邮箱账号", &[], vec![("finish_task", json!({"task": 2, "result": "邮箱账号"}))])).await.unwrap();
    assert_eq!(tasks_of(pool, w.group).await[1].2, "done");
}

/// 同一个人在同一项目建的总监群，总监绑了节点角色。返回 (群, 主席, 总监)。
async fn director_group(w: &World) -> (Uuid, Uuid, Uuid) {
    let pool = w.state.pool();
    let group: Uuid = sqlx::query_scalar("insert into groups (project_id, creator_user_id, budget_turns) select project_id, creator_user_id, 20 from groups where id = $1 returning id").bind(w.group).fetch_one(pool).await.unwrap();
    let chair: Uuid = sqlx::query_scalar("insert into group_members (group_id, kind, user_id, name, post) values ($1,'human',$2,'主席甲','chair') returning id").bind(group).bind(w.user).fetch_one(pool).await.unwrap();
    let director: Uuid = sqlx::query_scalar("insert into group_members (group_id, kind, name, post, node_role_id) values ($1,'ai','老周','director','role-老张') returning id").bind(group).fetch_one(pool).await.unwrap();
    (group, chair, director)
}

fn turns(rx: &mut UnboundedReceiver<ServerMsg>) -> Vec<GroupTurn> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|m| match m {
            ServerMsg::GroupTurn(t) => Some(t),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn 汇报发到总监群_带平台统计_总监再汇报给主席() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    let (boss, boss_chair, director) = director_group(&w).await;
    let t = ask(&w, &mut rx, w.lead, "汇报一下").await;
    engine::on_node_done(&w.state, n, reply(&t, "汇报", &[], vec![("report", json!({"summary": "登录流程摸清了"}))])).await.unwrap();
    let up = turns(&mut rx).into_iter().find(|t| t.group_id == boss).expect("总监应该被叫起来");
    assert_eq!(up.member_id, director);
    assert!(up.packet.contains("【模块汇报】模块「语聊房」老张（组长）：登录流程摸清了") && up.packet.contains("平台统计：阶段「摸底」"), "{}", up.packet);
    assert!(up.packet.contains("【各模块群现状（平台统计）】") && up.packet.contains("- 模块「语聊房」："));

    engine::on_node_done(&w.state, n, reply(&up, "向主席汇报", &[], vec![("report", json!({"summary": "语聊房进展正常"}))])).await.unwrap();
    let to_chair: bool = sqlx::query_scalar("select exists(select 1 from group_messages where group_id = $1 and text like '【总监汇报】语聊房进展正常%' and $2 = any(mentions))").bind(boss).bind(boss_chair).fetch_one(pool).await.unwrap();
    assert!(to_chair);
}

#[tokio::test]
async fn 上交给总监_总监裁决带回原群() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    let (boss, _, _) = director_group(&w).await;
    let disputed = say(pool, w.group, w.lead, "ai", "按手机号登录", &[]).await;
    let t = ask(&w, &mut rx, w.reviewer, "有意见吗").await;
    // 模型塞进来的 relay 不算数
    engine::on_node_done(&w.state, n, reply(&t, "不同意", &[], vec![("escalate", json!({"target": disputed.to_string(), "reason": "需求写的是邮箱", "relay": disputed.to_string()}))])).await.unwrap();
    let up = turns(&mut rx).into_iter().find(|t| t.group_id == boss).expect("总监应该被叫起来");
    assert!(up.packet.contains("【上交裁决】") && up.packet.contains("原消息——老张：按手机号登录"), "{}", up.packet);
    let relay: Uuid = sqlx::query_scalar("select id from group_messages where group_id = $1 and text like '【上交裁决】%'").bind(boss).fetch_one(pool).await.unwrap();
    let args: Value = sqlx::query_scalar("select args from group_actions where kind = 'escalate'").fetch_one(pool).await.unwrap();
    assert_eq!(args["relay"], json!(relay));

    engine::on_node_done(&w.state, n, reply(&up, "按邮箱", &[], vec![("rule", json!({"target": relay.to_string(), "decision": "按邮箱登录"}))])).await.unwrap();
    let status: String = sqlx::query_scalar("select status from group_actions where kind = 'escalate'").fetch_one(pool).await.unwrap();
    assert_eq!(status, "confirmed");
    let back: bool = sqlx::query_scalar("select exists(select 1 from group_messages where group_id = $1 and text like '【上交的事有结论了】%按邮箱登录' and $2 = any(mentions) and $3 = any(mentions))").bind(w.group).bind(w.reviewer).bind(w.lead).fetch_one(pool).await.unwrap();
    assert!(back);
}

#[tokio::test]
async fn 总监叫不动就直接找主席_总监裁不了再交主席_都进待你决定() {
    let w = world().await;
    let pool = w.state.pool();
    let (n, mut rx) = node(&w).await;
    // 总监群还没给发言预算，叫不动
    let (boss, _, _) = director_group(&w).await;
    sqlx::query("update groups set budget_turns = 0 where id = $1").bind(boss).execute(pool).await.unwrap();
    let first = say(pool, w.group, w.lead, "ai", "按手机号登录", &[]).await;
    let t = ask(&w, &mut rx, w.reviewer, "有意见吗").await;
    engine::on_node_done(&w.state, n, reply(&t, "交主席", &[], vec![("escalate", json!({"target": first.to_string(), "reason": "没有依据"}))])).await.unwrap();
    let items = super::api::decisions(pool, w.user).await.unwrap();
    assert!(items.iter().any(|i| i["kind"] == "escalation" && i["text"] == "没有依据" && i["module"] == "语聊房"), "{items:?}");

    sqlx::query("update group_actions set status = 'dismissed'").execute(pool).await.unwrap();
    sqlx::query("update groups set budget_turns = 20 where id = $1").bind(boss).execute(pool).await.unwrap();
    quiet(&w, n, &mut rx).await;
    let t = ask(&w, &mut rx, w.reviewer, "再说一次").await;
    engine::on_node_done(&w.state, n, reply(&t, "交总监", &[], vec![("escalate", json!({"target": first.to_string(), "reason": "还是没依据"}))])).await.unwrap();
    let up = turns(&mut rx).into_iter().find(|t| t.group_id == boss).unwrap();
    let relay: Uuid = sqlx::query_scalar("select id from group_messages where group_id = $1 and text like '【上交裁决】%'").bind(boss).fetch_one(pool).await.unwrap();
    engine::on_node_done(&w.state, n, reply(&up, "我定不了", &[], vec![("escalate", json!({"target": relay.to_string(), "reason": "需要主席定登录方式"}))])).await.unwrap();
    let items = super::api::decisions(pool, w.user).await.unwrap();
    let mine = items.iter().find(|i| i["group_id"] == json!(boss) && i["kind"] == "escalation").expect("总监交上来的事在待决定里");
    assert!(!items.iter().any(|i| i["group_id"] == json!(w.group) && i["kind"] == "escalation"), "还在总监手上的不算主席的");
    let action: Uuid = serde_json::from_value(mine["action_id"].clone()).unwrap();

    // 主席在总监群里下结论：带回模块群
    let mut conn = pool.acquire().await.unwrap();
    let target: String = sqlx::query_scalar("select args->>'target' from group_actions where id = $1").bind(action).fetch_one(&mut *conn).await.unwrap();
    let origin = super::reporting::resolve(&mut conn, boss, &target, "主席裁决", "用邮箱").await.unwrap();
    assert_eq!(origin, Some(w.group));

    sqlx::query("update groups set status = 'paused', pause_reason = '发言轮数到上限' where id = $1").bind(w.group).execute(pool).await.unwrap();
    assert!(super::api::decisions(pool, w.user).await.unwrap().iter().any(|i| i["kind"] == "paused" && i["text"] == "发言轮数到上限"));
}
