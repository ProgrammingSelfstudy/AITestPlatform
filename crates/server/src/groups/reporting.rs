//! 汇报和上交：组长直接汇报给主席，拿不准的裁决交给主席，都在网页的群里和「待你决定」里处理。
//!
//! - 汇报里的数字由平台从库里算，不用模型自己报。

use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// 一个群的现状，全部来自库里。
pub async fn facts(conn: &mut PgConnection, group: Uuid) -> Result<String, sqlx::Error> {
    let g = sqlx::query(
        "select g.stage, g.status, g.pause_reason, g.used_turns, g.budget_turns,
                (select count(*) from group_tasks where group_id = g.id and status in ('open','running')) as tasks_open,
                (select count(*) from group_tasks where group_id = g.id and status = 'done') as tasks_done,
                (select count(*) from group_tasks where group_id = g.id and status = 'failed') as tasks_failed,
                (select count(*) from group_actions where group_id = g.id and kind = 'ask_chairman' and status = 'pending') as questions,
                (select count(*) from group_actions where group_id = g.id and kind = 'escalate' and status = 'pending') as escalations,
                (select version from dossier_versions where group_id = g.id order by version desc limit 1) as dossier,
                c.total, c.approved, c.waiting, c.drafts, x.passed, x.failed, x.uncertain
         from groups g
         left join lateral (
             select count(*) as total, count(*) filter (where review_status = 'approved') as approved,
                    count(*) filter (where review_status in ('reviewed_ok','needs_human')) as waiting, count(*) filter (where review_status = 'draft') as drafts
             from test_cases where module_id = g.module_id and status <> 'archived') c on true
         left join lateral (
             select count(*) filter (where final_result = 'passed') as passed, count(*) filter (where final_result = 'failed') as failed,
                    count(*) filter (where final_result = 'uncertain') as uncertain
             from (select distinct on (r.case_id) r.final_result from runs r join test_cases t on t.id = r.case_id
                   where t.module_id = g.module_id and r.status = 'finished' order by r.case_id, r.finished_at desc) latest) x on true
         where g.id = $1",
    )
    .bind(group)
    .fetch_one(conn)
    .await?;
    let n = |key: &str| g.get::<Option<i64>, _>(key).unwrap_or(0);
    let status = match g.get::<String, _>("status").as_str() {
        "active" => "进行中".to_string(),
        _ => format!("停住（{}）", g.get::<String, _>("pause_reason").chars().take(150).collect::<String>()),
    };
    Ok(format!(
        "阶段「{}」，{status}，发言 {}/{}；任务：待办 {}、完成 {}、没做成 {}；用例 {} 条：已批准 {}、等批准 {}、草稿 {}；最近一次执行：通过 {}、失败 {}、待确认 {}；没回答的问题 {}、没解决的上交 {}；档案 {}",
        super::stage_label(&g.get::<String, _>("stage")),
        g.get::<i32, _>("used_turns"),
        g.get::<i32, _>("budget_turns"),
        n("tasks_open"),
        n("tasks_done"),
        n("tasks_failed"),
        n("total"),
        n("approved"),
        n("waiting"),
        n("drafts"),
        n("passed"),
        n("failed"),
        n("uncertain"),
        n("questions"),
        n("escalations"),
        g.get::<Option<i32>, _>("dossier").map(|v| format!("v{v}")).unwrap_or_else(|| "还没有".into()),
    ))
}

/// 往某个群里放一条系统消息，返回消息 id。
pub async fn post(conn: &mut PgConnection, group: Uuid, text: &str, mentions: &[Uuid]) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("insert into group_messages (group_id, author_kind, text, mentions) values ($1,'system',left($2, 30000),$3) returning id")
        .bind(group)
        .bind(text)
        .bind(mentions)
        .fetch_one(conn)
        .await
}

pub async fn chairs(conn: &mut PgConnection, group: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar("select id from group_members where group_id = $1 and post = 'chair'").bind(group).fetch_all(conn).await
}

pub async fn module_name(conn: &mut PgConnection, group: Uuid) -> Result<Option<String>, sqlx::Error> {
    Ok(sqlx::query_scalar("select m.name from groups g join modules m on m.id = g.module_id where g.id = $1").bind(group).fetch_optional(conn).await?)
}
