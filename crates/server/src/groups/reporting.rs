//! 汇报链：组长 → 总监群 → 主席；拿不准的裁决逐级上交，结论原路带回。
//!
//! - 汇报里的数字由平台从库里算，不用模型自己报。
//! - 总监群用它建群人的节点和额度。只有它和模块群是**同一个人**建的，模块群的汇报和上交才会叫总监开口；
//!   否则内容照样可以发过去，但要决定的事回到本群主席（规则 9）。

use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// 总监群里「各模块现状」的总字数上限
const OVERVIEW_CHARS: usize = 4000;
const QUOTE_CHARS: usize = 800;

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

/// 项目里各模块群的现状（给总监群）。
pub async fn overview(conn: &mut PgConnection, project: Uuid) -> Result<String, sqlx::Error> {
    let groups: Vec<(Uuid, String)> = sqlx::query_as("select g.id, m.name from groups g join modules m on m.id = g.module_id where g.project_id = $1 order by m.name")
        .bind(project)
        .fetch_all(&mut *conn)
        .await?;
    if groups.is_empty() {
        return Ok("（还没有模块群）".into());
    }
    let total = groups.len();
    let mut out = String::new();
    for (i, (id, name)) in groups.into_iter().enumerate() {
        let line = format!("- 模块「{name}」：{}\n", facts(&mut *conn, id).await?);
        if out.chars().count() + line.chars().count() > OVERVIEW_CHARS {
            out.push_str(&format!("…还有 {} 个模块群没列出\n", total - i));
            break;
        }
        out.push_str(&line);
    }
    Ok(out)
}

pub struct Director {
    pub group: Uuid,
    pub member: Uuid,
}

/// 这个模块群能叫得动的总监：同一项目的总监群、同一个建群人、总监绑好了模型、总监群开着且还有发言预算。
pub async fn director_of(conn: &mut PgConnection, group: Uuid) -> Result<Option<Director>, sqlx::Error> {
    let row: Option<(Uuid, Uuid)> = sqlx::query_as(
        "select d.id, m.id from groups g
         join groups d on d.project_id = g.project_id and d.module_id is null and d.creator_user_id = g.creator_user_id and d.status = 'active' and d.used_turns < d.budget_turns
         join group_members m on m.group_id = d.id and m.post = 'director' and m.kind = 'ai' and (m.node_role_id is not null or m.server_role_id is not null)
         where g.id = $1 and g.module_id is not null order by m.created_at limit 1",
    )
    .bind(group)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(group, member)| Director { group, member }))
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

/// 被引用的原消息（给上一级看）。
pub async fn quote(conn: &mut PgConnection, group: Uuid, message: Uuid) -> Result<String, sqlx::Error> {
    let row = sqlx::query("select coalesce(a.name, '系统') as who, m.text from group_messages m left join group_members a on a.id = m.author_id where m.id = $1 and m.group_id = $2")
        .bind(message)
        .bind(group)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(|r| format!("{}：{}", r.get::<String, _>("who"), r.get::<String, _>("text").chars().take(QUOTE_CHARS).collect::<String>())).unwrap_or_default())
}

/// `message`（`group` 里的一条消息）是下级上交来的，现在有结论了：把结论带回原来的群，叫上交人和组长。
/// 返回原来的群（要接着推进）。
pub async fn resolve(conn: &mut PgConnection, group: Uuid, message: &str, by: &str, decision: &str) -> Result<Option<Uuid>, sqlx::Error> {
    let row = sqlx::query(
        "update group_actions set status = 'confirmed', result = left($3, 2000), decided_at = clock_timestamp()
         where kind = 'escalate' and status = 'pending' and args->>'relay' = $1 and args->>'relay_group' = $2 returning group_id, member_id, args",
    )
    .bind(message)
    .bind(group.to_string())
    .bind(format!("{by}：{decision}"))
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let origin: Uuid = row.get("group_id");
    let args: Value = row.get("args");
    let mentions: Vec<Uuid> = sqlx::query_scalar("select id from group_members where group_id = $1 and (id = $2 or post = 'lead')").bind(origin).bind(row.get::<Option<Uuid>, _>("member_id")).fetch_all(&mut *conn).await?;
    let text = format!("【上交的事有结论了】{}\n{by}：{decision}", args.get("reason").and_then(Value::as_str).unwrap_or_default());
    let id = post(&mut *conn, origin, &text, &mentions).await?;
    sqlx::query("update group_messages set evidence = $2 where id = $1").bind(id).bind(json!([{ "escalation_of": args.get("target") }])).execute(conn).await?;
    Ok(Some(origin))
}
