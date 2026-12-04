//! 分工：组长把事派给成员。「出用例」接到现有的逐条生成（节点上的测试用例角色）和评审复核。
//!
//! - 出用例在**建群人自己节点**上跑、用建群人的额度（规则 9）；次数有单独预算，没设就不开始。
//! - 一个群同时只有一个生成在跑，进行中群里不自动推进。
//! - 缺需求文档、缺 UI 图、没预算、没可用节点：停住群并 @主席，任务留在待办，主席处理完继续时再开始。
//! - 生成出来的是草稿，评审员的通过只是意见；群里有人拿证据反驳的用例转「待人工确认」。批准永远是人（规则 5）。

use protocol::{CheckStatus, ModelSource, RoleSlot};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::engine::{self, advance};
use super::requirements;
use crate::AppState;
use crate::modules::{CLAIM_TIMEOUT_MINUTES, MAX_SHOTS, MAX_TOTAL_SHOT_BYTES};
use crate::reviews::Redactor;

/// 一个群里没做完的任务上限
pub const MAX_OPEN: i64 = 10;
const FOCUS_CHARS: usize = 7500;
const DOSSIER_IN_FOCUS: usize = 5000;
const REPORT_CHARS: usize = 6000;
/// 节点不在线时，排着的生成请求最多等多久
const QUEUED_WAIT_MIN: i32 = 30;
/// 生成完之后等评审复核回报多久
const REVIEW_WAIT_MIN: i32 = 30;

/// 生成请求产出的用例（编号前缀由请求 id 决定）。要求外层查询里 casegen_requests 别名是 r、test_cases 是 c。
pub const CASES_OF_REQUEST: &str = "c.project_id = r.project_id and c.module_id = r.module_id and c.origin = 'generated' and c.code like 'GEN-' || left(replace(r.id::text, '-', ''), 6) || '-%'";

/// 有生成在跑。
pub async fn generating(conn: &mut PgConnection, group: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select exists(select 1 from group_tasks where group_id = $1 and status = 'running')").bind(group).fetch_one(conn).await
}

/// 收回已经结束的生成，开始排着的生成。节点回报、发言收尾、主席继续、后台定时都会调，重复调没有副作用。
pub async fn progress(app: &AppState) -> Result<(), sqlx::Error> {
    expire(app).await?;
    let running: Vec<Uuid> = sqlx::query_scalar("select id from group_tasks where status = 'running' order by created_at").fetch_all(app.pool()).await?;
    for task in running {
        if let Some((group, stop)) = report(app, task).await? {
            match stop {
                Some(reason) => engine::pause(app, group, &reason).await?,
                None => {
                    advance(app.clone(), group).await?;
                }
            }
        }
    }
    let waiting: Vec<Uuid> = sqlx::query_scalar(
        "select distinct g.id from groups g join group_tasks t on t.group_id = g.id
         where g.status = 'active' and t.kind = 'cases' and t.status = 'open'
           and not exists (select 1 from group_tasks x where x.group_id = g.id and x.status = 'running')",
    )
    .fetch_all(app.pool())
    .await?;
    for group in waiting {
        if let Some(reason) = start(app, group).await? {
            stop_for_chair(app, group, &reason).await?;
        }
    }
    Ok(())
}

/// 停住并叫主席。
async fn stop_for_chair(app: &AppState, group: Uuid, reason: &str) -> Result<(), sqlx::Error> {
    let mut tx = app.pool().begin().await?;
    let done = sqlx::query("update groups set status = 'paused', pause_reason = left($2, 600) where id = $1 and status = 'active'").bind(group).bind(reason).execute(&mut *tx).await?;
    if done.rows_affected() > 0 {
        sqlx::query("insert into group_messages (group_id, author_kind, text, mentions) values ($1,'system',$2, array(select id from group_members where group_id = $1 and post = 'chair'))")
            .bind(group)
            .bind(format!("已停住：{reason}"))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

struct Writer {
    node: Uuid,
    role: String,
    name: String,
    reviewer: Option<String>,
}

/// 建群人在线节点上检测通过的测试用例角色；成员自己绑的就是这类角色时优先用它。
async fn find_writer(app: &AppState, creator: Uuid, preferred: Option<&str>, reviewer: Option<&str>) -> Result<Option<Writer>, sqlx::Error> {
    let owned: Vec<Uuid> = sqlx::query_scalar("select id from nodes where owner_user_id = $1 order by id").bind(creator).fetch_all(app.pool()).await?;
    for node in owned {
        if !app.node_connected(node).await {
            continue;
        }
        let Some(report) = app.roles_report(node) else { continue };
        let usable = |slot: RoleSlot| {
            report.roles.iter().filter(move |r| r.config.slot == slot && r.check.status == CheckStatus::Ok && matches!(r.config.source, ModelSource::ClaudeCli | ModelSource::CodexExec))
        };
        let writer = usable(RoleSlot::CaseWriter).find(|r| preferred == Some(r.config.id.as_str())).or_else(|| usable(RoleSlot::CaseWriter).next());
        if let Some(w) = writer {
            let reviewer = reviewer.and_then(|id| usable(RoleSlot::Judge).find(|r| r.config.id == id)).map(|r| r.config.id.clone());
            return Ok(Some(Writer { node, role: w.config.id.clone(), name: w.config.name.clone(), reviewer }));
        }
    }
    Ok(None)
}

/// 开始这个群里最早的一个出用例任务。返回 `Some(原因)` = 需要主席处理，任务留在待办。
async fn start(app: &AppState, group: Uuid) -> Result<Option<String>, sqlx::Error> {
    let pool = app.pool();
    let Some(t) = sqlx::query(
        "select t.id, t.assignee, g.creator_user_id, g.project_id, g.module_id,
                (select node_role_id from group_members where id = t.assignee) as writer_role,
                (select node_role_id from group_members where group_id = g.id and post = 'reviewer' and node_role_id is not null order by created_at limit 1) as reviewer_role
         from group_tasks t join groups g on g.id = t.group_id where t.group_id = $1 and t.kind = 'cases' and t.status = 'open' order by t.no limit 1",
    )
    .bind(group)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let Some(module) = t.get::<Option<Uuid>, _>("module_id") else { return Ok(Some("总监群没有模块，不能出用例".into())) };
    let project: Uuid = t.get("project_id");
    let creator: Uuid = t.get("creator_user_id");
    let (preferred, reviewer): (Option<String>, Option<String>) = (t.get("writer_role"), t.get("reviewer_role"));
    // 看节点在不在线要在开事务之前
    let writer = find_writer(app, creator, preferred.as_deref(), reviewer.as_deref()).await?;

    let mut tx = pool.begin().await?;
    let g = sqlx::query("select status, budget_casegen, used_casegen from groups where id = $1 for update").bind(group).fetch_one(&mut *tx).await?;
    if g.get::<String, _>("status") != "active" || generating(&mut tx, group).await? {
        return Ok(None);
    }
    let task = sqlx::query("select no, title, req_codes from group_tasks where id = $1 and status = 'open'").bind(t.get::<Uuid, _>("id")).fetch_optional(&mut *tx).await?;
    let Some(task) = task else { return Ok(None) };
    let (budget, used): (i32, i32) = (g.get("budget_casegen"), g.get("used_casegen"));
    if used >= budget {
        return Ok(Some(if budget == 0 { "有出用例的任务在等，但还没给出用例次数预算".into() } else { format!("出用例次数到上限（{used}/{budget}），需要主席决定是否追加") }));
    }
    let Some(writer) = writer else { return Ok(Some("建群人没有在线且「测试用例」角色检测通过的节点，出不了用例".into())) };
    let Some(doc) = requirements::latest_doc(pool, project).await? else { return Ok(Some("缺需求文档：请先给这个项目提交需求文档，再继续".into())) };
    let shots = sqlx::query("select count(*) as n, coalesce(sum(octet_length(bytes)), 0)::bigint as total from module_screenshots where module_id = $1").bind(module).fetch_one(&mut *tx).await?;
    let (n, total): (i64, i64) = (shots.get("n"), shots.get("total"));
    if n == 0 {
        return Ok(Some("缺 UI 图：请在模块里上传要测区域的截图，再继续".into()));
    }
    if n as usize > MAX_SHOTS || total as usize > MAX_TOTAL_SHOT_BYTES {
        return Ok(Some(format!("模块截图太多（{n} 张，{} MB），超过一次生成的上限，请删掉不用的再继续", total / 1024 / 1024)));
    }
    let focus = focus(&mut tx, group, task.get("title"), task.get("req_codes")).await?;
    let inserted: Result<Uuid, sqlx::Error> = sqlx::query_scalar(
        "insert into casegen_requests (project_id, module_id, doc_id, node_id, requested_by, ui_links, writer_role, reviewer_role, focus)
         values ($1,$2,$3,$4,$5,'[]',$6,$7,$8) returning id",
    )
    .bind(project)
    .bind(module)
    .bind(doc)
    .bind(writer.node)
    .bind(creator)
    .bind(&writer.role)
    .bind(&writer.reviewer)
    .bind(focus)
    .fetch_one(&mut *tx)
    .await;
    let request = match inserted {
        Ok(id) => id,
        // 这个模块在节点上已经有一个生成（页面发起的）：任务留着，等它结束
        Err(sqlx::Error::Database(e)) if e.constraint() == Some("casegen_requests_active") => return Ok(None),
        Err(e) => return Err(e),
    };
    sqlx::query("insert into casegen_screenshots (request_id, seq, content_type, bytes, sha256) select $1, (row_number() over (order by created_at, id) - 1)::int, content_type, bytes, sha256 from module_screenshots where module_id = $2")
        .bind(request)
        .bind(module)
        .execute(&mut *tx)
        .await?;
    sqlx::query("update group_tasks set status = 'running', request_id = $2 where id = $1").bind(t.get::<Uuid, _>("id")).bind(request).execute(&mut *tx).await?;
    sqlx::query("update groups set used_casegen = used_casegen + 1 where id = $1").bind(group).execute(&mut *tx).await?;
    engine::system_message(&mut tx, group, &format!("任务#{}开始出用例：由节点上的「{}」角色生成，带 {n} 张模块截图。结束后结果发到群里。", task.get::<i32, _>("no"), writer.name), false).await?;
    tx.commit().await?;
    Ok(None)
}

/// 交给生成端的范围说明：分工内容、对应需求条目、档案里没有争议的事实。
async fn focus(conn: &mut PgConnection, group: Uuid, title: String, codes: Vec<String>) -> Result<String, sqlx::Error> {
    let mut text = format!("分工范围：{title}\n");
    if !codes.is_empty() {
        let items: Vec<(String, String)> = sqlx::query_as(
            "select distinct on (i.code) i.code, i.title from requirement_items i join groups g on g.project_id = i.project_id join project_docs d on d.id = i.doc_id
             where g.id = $1 and i.code = any($2) order by i.code, d.created_at desc",
        )
        .bind(group)
        .bind(&codes)
        .fetch_all(&mut *conn)
        .await?;
        let list: Vec<String> = items.iter().map(|(c, t)| format!("{c} {t}")).collect();
        text.push_str(&format!("对应的需求条目：{}\n", list.join("；")));
    }
    let row = sqlx::query("select version, content, disputed from dossier_versions where group_id = $1 order by version desc limit 1").bind(group).fetch_optional(conn).await?;
    if let Some(row) = row {
        let (content, disputed): (Value, Value) = (row.get("content"), row.get("disputed"));
        let mut facts = content.as_object().cloned().unwrap_or_default();
        facts.retain(|k, _| disputed.get(k).is_none());
        if !facts.is_empty() {
            let facts = serde_json::to_string_pretty(&facts).unwrap_or_default();
            text.push_str(&format!("模块档案 v{} 里已确认的事实：\n{}\n", row.get::<i32, _>("version"), facts.chars().take(DOSSIER_IN_FOCUS).collect::<String>()));
        }
    }
    Ok(text.chars().take(FOCUS_CHARS).collect())
}

/// 节点一直不回音的生成请求按失败算。
async fn expire(app: &AppState) -> Result<(), sqlx::Error> {
    let pool = app.pool();
    sqlx::query(
        "update casegen_requests r set status = case when exists (select 1 from jsonb_array_elements(coalesce(r.outline, '[]'::jsonb)) e where e->>'status' = 'done') then 'partial' else 'failed' end,
                detail = '节点没有回报生成进度（超时）', finished_at = now()
         from group_tasks t where t.request_id = r.id and t.status = 'running' and r.status = 'running' and coalesce(r.progress_at, r.claimed_at) < now() - make_interval(mins => $1)",
    )
    .bind(CLAIM_TIMEOUT_MINUTES)
    .execute(pool)
    .await?;
    let queued: Vec<(Uuid, Uuid)> = sqlx::query_as("select r.id, r.node_id from casegen_requests r join group_tasks t on t.request_id = r.id where t.status = 'running' and r.status = 'queued' and r.requested_at < now() - make_interval(mins => $1)")
        .bind(QUEUED_WAIT_MIN)
        .fetch_all(pool)
        .await?;
    for (request, node) in queued {
        if !app.node_connected(node).await {
            sqlx::query("update casegen_requests set status = 'cancelled', detail = '节点一直不在线，没有领走', finished_at = now() where id = $1 and status = 'queued'").bind(request).execute(pool).await?;
        }
    }
    Ok(())
}

/// 生成（连同评审复核）结束了就把结果发回群里。返回群和「要不要停住」。
async fn report(app: &AppState, task: Uuid) -> Result<Option<(Uuid, Option<String>)>, sqlx::Error> {
    let mut tx = app.pool().begin().await?;
    let Some(t) = sqlx::query("select group_id, no, assignee, action_id, request_id, title from group_tasks where id = $1 and status = 'running' for update").bind(task).fetch_optional(&mut *tx).await? else {
        return Ok(None);
    };
    let group: Uuid = t.get("group_id");
    let request: Option<Uuid> = t.get("request_id");
    let r = sqlx::query("select status, detail, review_detail, finished_at < now() - make_interval(mins => $2) as review_overdue from casegen_requests where id = $1")
        .bind(request)
        .bind(REVIEW_WAIT_MIN)
        .fetch_optional(&mut *tx)
        .await?;
    let (status, detail, review_detail, overdue) = match &r {
        Some(r) => (r.get::<String, _>("status"), r.get::<String, _>("detail"), r.get::<String, _>("review_detail"), r.get::<Option<bool>, _>("review_overdue").unwrap_or(false)),
        None => ("cancelled".to_string(), "生成请求已经不在了".to_string(), String::new(), false),
    };
    if matches!(status.as_str(), "queued" | "running") {
        return Ok(None);
    }
    let cases = sqlx::query(sqlx::AssertSqlSafe(format!("select c.code, c.title, c.review_status, c.review_note from test_cases c join casegen_requests r on {CASES_OF_REQUEST} where r.id = $1 order by c.code")))
        .bind(request)
        .fetch_all(&mut *tx)
        .await?;
    let drafts = cases.iter().filter(|c| c.get::<String, _>("review_status") == "draft").count();
    if drafts > 0 && !overdue && matches!(status.as_str(), "finished" | "partial") {
        return Ok(None);
    }
    let no: i32 = t.get("no");
    let mut text = format!("【用例生成结果】任务#{no}：{}\n{detail}\n", t.get::<String, _>("title"));
    if !review_detail.is_empty() {
        text.push_str(&format!("{review_detail}\n"));
    }
    if drafts > 0 {
        text.push_str(&format!("评审复核一直没有回报，有 {drafts} 条仍是草稿。\n"));
    }
    let mut codes = vec![];
    for c in &cases {
        let code: String = c.get("code");
        let verdict = match c.get::<String, _>("review_status").as_str() {
            "reviewed_ok" => "评审员没提疑问（仍要主席批准）".to_string(),
            "needs_human" => format!("待人工确认：{}", c.get::<String, _>("review_note").chars().take(150).collect::<String>()),
            "approved" => "已批准".to_string(),
            _ => "草稿".to_string(),
        };
        let line = format!("{code} {} —— {verdict}\n", c.get::<String, _>("title"));
        if text.chars().count() + line.chars().count() <= REPORT_CHARS {
            text.push_str(&line);
        }
        codes.push(code);
    }
    if !cases.is_empty() {
        text.push_str("要看用例全文用 read_case；有依据的异议用 rebut（target 写 case:编号）。\n");
    }
    // 没生成完整就停下来告诉主席（额度用完也走这里），不自动重试
    let stop = (status != "finished").then(|| format!("任务#{no}的用例生成没有完整结束：{}", detail.chars().take(300).collect::<String>()));
    let redactor = Redactor::load(app, &mut tx).await.map_err(|(_, why)| sqlx::Error::Protocol(why.into()))?;
    let text = engine::clean_with(&redactor, &text);
    // 正常结束先叫评审员挑刺（没有评审员叫组长）；没做完整叫组长和主席
    let mentions: Vec<Uuid> = sqlx::query_scalar(
        "select id from group_members where group_id = $1 and case when $2 then post in ('lead', 'chair')
             else post = case when exists (select 1 from group_members where group_id = $1 and post = 'reviewer') then 'reviewer' else 'lead' end end",
    )
        .bind(group)
        .bind(stop.is_some())
        .fetch_all(&mut *tx)
        .await?;
    sqlx::query("insert into group_messages (group_id, author_kind, text, mentions, evidence) values ($1,'system',$2,$3,$4)")
        .bind(group)
        .bind(text)
        .bind(mentions)
        .bind(json!([{ "request_id": request, "cases": codes }]))
        .execute(&mut *tx)
        .await?;
    let done = if cases.is_empty() { "failed" } else { "done" };
    let result = format!("生成 {} 条", cases.len());
    sqlx::query("update group_tasks set status = $2, result = $3, finished_at = clock_timestamp() where id = $1").bind(task).bind(done).bind(&result).execute(&mut *tx).await?;
    sqlx::query("update group_actions set status = $2, result = $3, decided_at = clock_timestamp() where id = $1")
        .bind(t.get::<Option<Uuid>, _>("action_id"))
        .bind(if cases.is_empty() { "failed" } else { "confirmed" })
        .bind(&result)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some((group, stop)))
}
