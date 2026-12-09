//! 需求文档入库：标题、归模块、版本、编号不串。

use super::*;
use crate::groups::requirements::module_doc;
use crate::groups::tests::world;

#[test]
fn 标题和文件名() {
    assert_eq!(title_of("前言\n# 房间激励政策\n正文"), "房间激励政策");
    assert_eq!(title_of("\n\n第一行\n第二行"), "第一行");
    assert_eq!(stem("需求/国庆活动.md"), "国庆活动");
    assert_eq!(stem("a.TXT"), "a");
    assert_eq!(stem("v1.2版"), "v1.2版");
}

async fn codes(pool: &PgPool, doc: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("select code, title from requirement_items where doc_id = $1 order by seq").bind(doc).fetch_all(pool).await.unwrap()
}

#[tokio::test]
async fn 两个模块同名标题不串号_同模块新版本沿用编号() {
    let w = world().await;
    let pool = w.state.pool();
    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    let a = ingest(pool, project, w.user, "", "# 背景\n活动 A\n# 规则\n每天一次", Target::Named("活动A".into()), None).await.unwrap();
    let b = ingest(pool, project, w.user, "活动 B 需求", "# 背景\n活动 B\n# 奖励\n金币", Target::Named("活动B".into()), None).await.unwrap();
    assert_eq!((a.items, a.title.as_str(), b.title.as_str()), (2, "背景", "活动 B 需求"));
    let (ca, cb) = (codes(pool, a.doc_id).await, codes(pool, b.doc_id).await);
    assert_ne!(ca[0].0, cb[0].0, "两个模块的「背景」不能是同一个编号");
    // 活动A 传新版：背景、规则沿用，新增的接着编
    let a2 = ingest(pool, project, w.user, "", "# 背景\n活动 A 改\n# 规则\n每天两次\n# 新增\n排行榜", Target::Module(a.module_id), None).await.unwrap();
    let ca2 = codes(pool, a2.doc_id).await;
    assert_eq!(ca2[0].0, ca[0].0);
    assert_eq!(ca2[1].0, ca[1].0);
    assert!(![&ca[0].0, &ca[1].0, &cb[0].0, &cb[1].0].contains(&&ca2[2].0));
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(module_doc(&mut conn, a.module_id).await.unwrap(), Some(a2.doc_id));
    // 内容一样：不新建；放到别的模块：拒绝
    let same = ingest(pool, project, w.user, "", "# 背景\n活动 B\n# 奖励\n金币", Target::Module(b.module_id), None).await.unwrap();
    assert!(same.duplicate && same.doc_id == b.doc_id);
    let err = ingest(pool, project, w.user, "", "# 背景\n活动 B\n# 奖励\n金币", Target::Module(a.module_id), None).await.unwrap_err();
    assert!(err.contains("活动B"), "{err}");
    // 新传的排队写摘要
    let status: String = sqlx::query_scalar("select summary_status from project_docs where id = $1").bind(a2.doc_id).fetch_one(pool).await.unwrap();
    assert_eq!(status, "pending");
}

#[tokio::test]
async fn 空文档_明文密码_别的项目的模块都拒绝() {
    let w = world().await;
    let pool = w.state.pool();
    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    assert!(ingest(pool, project, w.user, "", "  ", Target::Named("x".into()), None).await.is_err());
    assert!(ingest(pool, project, w.user, "", "# 登录\n密码: abc123", Target::Named("x".into()), None).await.unwrap_err().contains("密码"));
    let other: Uuid = sqlx::query_scalar("insert into projects (name) values ('other') returning id").fetch_one(pool).await.unwrap();
    let m: Uuid = sqlx::query_scalar("insert into modules (project_id, name) values ($1, 'm') returning id").bind(other).fetch_one(pool).await.unwrap();
    assert!(ingest(pool, project, w.user, "", "# a\nb", Target::Module(m), None).await.unwrap_err().contains("没有这个模块"));
}

async fn packet(pool: &PgPool, group: Uuid, member: Uuid) -> String {
    let members = crate::groups::context::members(pool, group).await.unwrap();
    let me = members.iter().find(|m| m.id == member).unwrap();
    crate::groups::context::build(pool, group, me).await.unwrap().text
}

async fn ask_lookup(pool: &PgPool, group: Uuid, member: Uuid, args: serde_json::Value) {
    let message: Uuid = sqlx::query_scalar("insert into group_messages (group_id, author_kind, author_id, text) values ($1, 'ai', $2, '查一下') returning id").bind(group).bind(member).fetch_one(pool).await.unwrap();
    sqlx::query("insert into group_actions (group_id, message_id, member_id, kind, args) values ($1, $2, $3, 'read_req', $4)").bind(group).bind(message).bind(member).bind(args).execute(pool).await.unwrap();
}

#[tokio::test]
async fn 模块群只搜本模块的需求() {
    let w = world().await;
    let pool = w.state.pool();
    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    ingest(pool, project, w.user, "国庆签到", "# 签到规则\n每天签到送金币奖励\n# 补签\n花钻石补签", Target::Named("签到活动".into()), None).await.unwrap();
    let room = ingest(pool, project, w.user, "语聊房需求", "# 开房\n等级 5 才能开房\n# 奖励\n房主每天领金币", Target::Named("语聊房".into()), None).await.unwrap();
    let rc: Vec<String> = sqlx::query_scalar("select code from requirement_items where doc_id = $1 order by seq").bind(room.doc_id).fetch_all(pool).await.unwrap();
    ask_lookup(pool, w.group, w.lead, serde_json::json!({ "query": "金币" })).await;
    let t = packet(pool, w.group, w.lead).await;
    assert!(t.contains("【需求文档】《语聊房需求》") && t.contains(&format!("{} 奖励", rc[1])) && !t.contains("签到规则"), "{t}");
}

#[tokio::test]
async fn 一批摘要都写完才通知一次_组长被at() {
    let w = world().await;
    let pool = w.state.pool();
    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    let batch = Some(Uuid::new_v4());
    let a = ingest(pool, project, w.user, "签到", "# 签到\n每天", Target::Named("签到活动".into()), batch).await.unwrap();
    let b = ingest(pool, project, w.user, "语聊房 v2", "# 开房\n等级 5", Target::Named("语聊房".into()), batch).await.unwrap();
    sqlx::query("update project_docs set summary = '签到领奖。', summary_status = 'done' where id = $1").bind(a.doc_id).execute(pool).await.unwrap();
    assert_eq!(notify(&w.state).await.unwrap(), 0, "同一批还有在排队的");
    sqlx::query("update project_docs set summary_status = 'failed' where id = $1").bind(b.doc_id).execute(pool).await.unwrap();
    // 只有语聊房模块群 1 条（签到活动没有群）
    assert_eq!(notify(&w.state).await.unwrap(), 1);
    assert_eq!(notify(&w.state).await.unwrap(), 0, "只通知一次");
    let (text, mentions): (String, Vec<Uuid>) = sqlx::query_as("select text, mentions from group_messages where group_id = $1 and author_kind = 'system' and text like '【新需求】%'").bind(w.group).fetch_one(pool).await.unwrap();
    assert!(text.contains("模块「语聊房」的需求文档更新为《语聊房 v2》"), "{text}");
    assert_eq!(mentions, vec![w.lead]);
}

#[tokio::test]
async fn 改版通知只列变化_要先做需求分析() {
    let w = world().await;
    let pool = w.state.pool();
    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    let old = ingest(pool, project, w.user, "语聊房", "# 开房\n等级 5\n# 奖励\n金币\n# 排行\n日榜", Target::Named("语聊房".into()), None).await.unwrap();
    sqlx::query("update project_docs set summary_status = 'done', notified_at = now() where id = $1").bind(old.doc_id).execute(pool).await.unwrap();
    let new = ingest(pool, project, w.user, "语聊房 v2", "# 开房\n等级 5\n# 奖励\n钻石\n# 主播认证\n要实名", Target::Named("语聊房".into()), None).await.unwrap();
    let c = codes(pool, new.doc_id).await;
    let o = codes(pool, old.doc_id).await;
    let mut conn = pool.acquire().await.unwrap();
    let (added, changed, removed) = crate::groups::requirements::changes(&mut conn, new.doc_id).await.unwrap().unwrap();
    assert_eq!((added, changed, removed), (vec![c[2].0.clone()], vec![c[1].0.clone()], vec![o[2].0.clone()]));
    assert!(crate::groups::requirements::changes(&mut conn, old.doc_id).await.unwrap().is_none(), "第一版没有可比的");
    drop(conn);
    sqlx::query("update project_docs set summary_status = 'done' where id = $1").bind(new.doc_id).execute(pool).await.unwrap();
    notify(&w.state).await.unwrap();
    let text: String = sqlx::query_scalar("select text from group_messages where group_id = $1 and text like '【新需求】%'").bind(w.group).fetch_one(pool).await.unwrap();
    assert!(text.contains(&format!("改版：新增 {}；改动 {}；删除 {}；其余 1 条没变", c[2].0, c[1].0, o[2].0)) && text.contains("先做需求分析"), "{text}");
}

#[tokio::test]
async fn 按关键词搜全项目用例_看有没有现成的前置步骤() {
    let w = world().await;
    let pool = w.state.pool();
    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(w.group).fetch_one(pool).await.unwrap();
    for (code, title, identity, status) in [("TC-1", "主播开房", Some("anchor"), "active"), ("TC-2", "普通用户进房", None, "active"), ("TC-3", "主播开房旧版", Some("anchor"), "archived")] {
        sqlx::query("insert into test_cases (project_id, code, title, steps, expected, account_identity, status, preconditions) values ($1, $2, $3, '[\"点开房\"]', '[\"房间打开\"]', $4, $5, '[\"已登录\"]')")
            .bind(project)
            .bind(code)
            .bind(title)
            .bind(identity)
            .bind(status)
            .execute(pool)
            .await
            .unwrap();
    }
    let hits = crate::groups::context::search_cases(pool, w.group, "主播 开房").await.unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!(hits[0].starts_with("TC-1 [未归模块] 主播开房（") && hits[0].contains("账号类型 anchor") && hits[0].contains("前置：已登录"), "{hits:?}");
    assert!(crate::groups::context::search_cases(pool, w.group, "实名认证").await.unwrap().is_empty());
}
