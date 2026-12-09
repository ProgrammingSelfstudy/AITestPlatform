//! 页面接口：模块群。查看公开；组建、绑角色、开停、发言、回答只有建群人能做——群里 AI 用的是他的节点和额度（规则 9）。

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::engine::{self, advance};
use super::{STAGES, post_label, proposals, roster_post, stage_label};
use super::scheduler::Decision;
use crate::api::{ApiState, require_browser_user};
use crate::internal;

type ApiError = (StatusCode, String);
const MAX_MESSAGE_CHARS: usize = 4000;
const MAX_BUDGET_TURNS: i32 = 500;
const MAX_WALKTHROUGHS: i32 = 50;
const MAX_CASEGEN: i32 = 50;
const MAX_BUDGET_USD: f64 = 10_000.0;

/// 编制模板里没有（停用、删光）时用的默认值：群里至少要有组长。
const DEFAULT_LEAD: (&str, &str) = ("lead", "管进度，组织大家摸清本模块的前置条件、登录和开房流程，把结论写进档案，裁决组内争议");

/// 组群时要有哪些 AI 成员：(岗位, 名字, 职责)。组长排在最前（其他人的上级）。
pub(crate) async fn roster(conn: &mut sqlx::PgConnection) -> Result<Vec<(&'static str, String, String)>, sqlx::Error> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "select i.code, i.name, i.value from config_items i join config_types t on t.id = i.type_id
         where t.code = 'group_roster' and t.status = 'normal' and i.status = 'normal' order by i.sort, i.id",
    )
    .fetch_all(conn)
    .await?;
    let mut list: Vec<(&'static str, String, String)> = rows
        .into_iter()
        .filter_map(|(code, name, duty)| roster_post(&code).map(|post| (post, name.chars().take(60).collect(), duty.chars().take(2000).collect())))
        .collect();
    let (post, duty) = DEFAULT_LEAD;
    if !list.iter().any(|(p, _, _)| *p == post) {
        list.push((post, post_label(post).to_string(), duty.to_string()));
    }
    list.sort_by_key(|(p, _, _)| *p != "lead");
    Ok(list)
}

fn bad(message: impl Into<String>) -> ApiError {
    (StatusCode::BAD_REQUEST, message.into())
}

fn db(e: sqlx::Error) -> ApiError {
    internal("模块群的数据库操作失败", e)
}

fn no_group() -> ApiError {
    (StatusCode::NOT_FOUND, "没有这个群".into())
}

async fn require_creator(state: &ApiState, headers: &HeaderMap, group: Uuid) -> Result<Uuid, ApiError> {
    let user = require_browser_user(state, headers).await?;
    let creator: Option<Uuid> = sqlx::query_scalar("select creator_user_id from groups where id = $1").bind(group).fetch_optional(state.app.pool()).await.map_err(db)?;
    match creator {
        None => Err(no_group()),
        Some(c) if c != user => Err((StatusCode::FORBIDDEN, "这是别人建的群：你能看，但只有建群人能让它发言（用的是建群人的节点和额度）".into())),
        Some(_) => Ok(user),
    }
}

pub(crate) async fn api_list(State(state): State<ApiState>) -> Result<impl IntoResponse, ApiError> {
    let rows = sqlx::query(
        "select g.id, g.module_id, m.name as module, p.name as project, u.name as creator, g.stage, g.status, g.pause_reason
         from groups g left join modules m on m.id = g.module_id join projects p on p.id = g.project_id join users u on u.id = g.creator_user_id order by g.created_at, g.id",
    )
    .fetch_all(state.app.pool())
    .await
    .map_err(db)?;
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<Uuid, _>("id"), "module_id": r.get::<Option<Uuid>, _>("module_id"), "module": r.get::<Option<String>, _>("module"), "project": r.get::<String, _>("project"),
                "creator": r.get::<String, _>("creator"), "stage": r.get::<String, _>("stage"), "status": r.get::<String, _>("status"),
                "pause_reason": r.get::<String, _>("pause_reason"),
            })
        })
        .collect();
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(list)))
}

#[derive(Deserialize)]
pub(crate) struct CreateBody {
    module_id: Uuid,
}

/// 给模块组群：没有就建，缺默认岗位就补上（老对话迁来的群只有一个管理员）。成员还没绑模型，要另外绑。
pub(crate) async fn api_create(State(state): State<ApiState>, headers: HeaderMap, Json(body): Json<CreateBody>) -> Result<impl IntoResponse, ApiError> {
    let user = require_browser_user(&state, &headers).await?;
    let mut tx = state.app.pool().begin().await.map_err(db)?;
    // 锁住模块行：同时点两次不会建出两套
    let module = body.module_id;
    let project: Uuid = sqlx::query_scalar("select project_id from modules where id = $1 for update").bind(module).fetch_optional(&mut *tx).await.map_err(db)?.ok_or((StatusCode::NOT_FOUND, "没有这个模块".to_string()))?;
    let existing = sqlx::query("select id, creator_user_id from groups where project_id = $1 and module_id = $2").bind(project).bind(module).fetch_optional(&mut *tx).await.map_err(db)?;
    let group: Uuid = match existing {
        Some(r) if r.get::<Uuid, _>("creator_user_id") != user => return Err((StatusCode::CONFLICT, "这个群是别人建的".into())),
        Some(r) => r.get("id"),
        None => sqlx::query_scalar("insert into groups (project_id, module_id, creator_user_id) values ($1,$2,$3) returning id")
            .bind(project)
            .bind(module)
            .bind(user)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?,
    };
    sqlx::query(
        "insert into group_members (group_id, kind, user_id, name, post, duty)
         select $1, 'human', u.id, u.name, 'chair', '主席' from users u
         where u.id = $2 and not exists (select 1 from group_members where group_id = $1 and user_id = $2)",
    )
    .bind(group)
    .bind(user)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    let mut lead: Option<Uuid> = None;
    // 同一岗位在模板里排第几个，就对应群里这个岗位的第几个成员：已经有的不动，缺的补上
    let mut seen: std::collections::HashMap<&str, i64> = Default::default();
    for (post, name, duty) in roster(&mut tx).await.map_err(db)? {
        let n = seen.entry(post).or_insert(0);
        let found: Option<Uuid> = sqlx::query_scalar("select id from group_members where group_id = $1 and post = $2 and kind = 'ai' order by created_at, id offset $3 limit 1").bind(group).bind(post).bind(*n).fetch_optional(&mut *tx).await.map_err(db)?;
        *n += 1;
        let id = match found {
            Some(id) => id,
            None => sqlx::query_scalar("insert into group_members (group_id, kind, name, post, duty, superior_id) values ($1,'ai',$2,$3,$4,$5) returning id")
                .bind(group)
                .bind(name)
                .bind(post)
                .bind(duty)
                .bind(lead)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?,
        };
        if post == "lead" {
            lead = Some(id);
        }
    }
    tx.commit().await.map_err(db)?;
    Ok((StatusCode::CREATED, Json(json!({ "id": group }))))
}

/// 「待你决定」：我建的群里在等我的事——问题、交到我这里的裁决、停住的群、等批准的用例。
pub(crate) async fn api_decisions(State(state): State<ApiState>, headers: HeaderMap) -> Result<impl IntoResponse, ApiError> {
    let user = require_browser_user(&state, &headers).await?;
    let items = decisions(state.app.pool(), user).await.map_err(db)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(json!({ "count": items.len(), "items": items }))))
}

pub(crate) async fn decisions(pool: &sqlx::PgPool, user: Uuid) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "select * from (
             -- 阻塞问题排最前
             select case when a.kind = 'ask_chairman' and a.args->>'blocking' = 'true' then 0 else 1 end as rank,
                    case when a.kind = 'ask_chairman' then 'question' else 'escalation' end as kind,
                    a.group_id, a.id as action_id, coalesce(a.args->>'question', a.args->>'reason', '') as text, a.created_at
             from group_actions a join groups g on g.id = a.group_id
             where g.creator_user_id = $1 and a.status = 'pending' and (a.kind = 'ask_chairman' or (a.kind = 'escalate' and a.args->>'to' = 'chair'))
             union all
             -- AI 的提议，等主席确认才执行
             select 1, 'proposal', a.group_id, a.id,
                    case a.kind when 'generate_cases' then format('给模块「%s」生成用例', a.args->>'module')
                                else format('对模块「%s」的 %s 条用例发起测试', a.args->>'module', jsonb_array_length(coalesce(a.args->'case_codes', '[]'))) end,
                    a.created_at
             from group_actions a join groups g on g.id = a.group_id
             where g.creator_user_id = $1 and a.status = 'pending' and a.kind in ('generate_cases', 'run_tests')
             union all
             select 2, 'paused', g.id, null, g.pause_reason, g.created_at from groups g
             where g.creator_user_id = $1 and g.status = 'paused' and g.pause_reason not in ('', '主席暂停了')
             union all
             select 3, 'cases', g.id, null,
                    format('%s 条用例等你批准（其中待人工确认 %s 条）', count(*), count(*) filter (where c.review_status = 'needs_human')), g.created_at
             from groups g join test_cases c on c.module_id = g.module_id
             where g.creator_user_id = $1 and c.status <> 'archived' and c.origin = 'generated' and c.review_status in ('reviewed_ok', 'needs_human')
             group by g.id
         ) d left join lateral (select m.name as module from groups g join modules m on m.id = g.module_id where g.id = d.group_id) n on true
         order by d.rank, d.created_at",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "kind": r.get::<String, _>("kind"), "group_id": r.get::<Uuid, _>("group_id"), "module": r.get::<Option<String>, _>("module"),
                "action_id": r.get::<Option<Uuid>, _>("action_id"), "text": r.get::<String, _>("text"), "blocking": r.get::<i32, _>("rank") == 0,
            })
        })
        .collect())
}

pub(crate) async fn api_view(State(state): State<ApiState>, Path(id): Path<Uuid>) -> Result<impl IntoResponse, ApiError> {
    let pool = state.app.pool();
    let g = sqlx::query(
        "select g.module_id, u.name as creator, g.stage, g.status, g.pause_reason, g.budget_turns, g.used_turns, g.budget_api_micro, g.budget_walkthroughs, g.used_walkthroughs, g.budget_casegen, g.used_casegen,
                (select coalesce(sum(coalesce(cost_micro, reserved_micro)), 0)::bigint from api_usage where group_id = g.id) as api_micro
         from groups g join users u on u.id = g.creator_user_id where g.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(db)?
    .ok_or_else(no_group)?;
    let members: Vec<Value> = super::context::members(pool, id)
        .await
        .map_err(db)?
        .iter()
        .map(|m| json!({ "id": m.id, "kind": m.kind, "name": m.name, "post": m.post, "post_label": post_label(&m.post), "duty": m.duty, "node_role_id": m.node_role_id, "server_role_id": m.server_role_id }))
        .collect();
    let messages: Vec<Value> = sqlx::query("select * from (select id, author_kind, author_id, text, mentions, reply_to, evidence, is_error, created_at from group_messages where group_id = $1 order by created_at desc limit 200) m order by created_at")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<Uuid, _>("id"), "author_kind": r.get::<String, _>("author_kind"), "author_id": r.get::<Option<Uuid>, _>("author_id"),
                "text": r.get::<String, _>("text"), "mentions": r.get::<Vec<Uuid>, _>("mentions"), "reply_to": r.get::<Option<Uuid>, _>("reply_to"),
                "evidence": r.get::<Value, _>("evidence"), "is_error": r.get::<bool, _>("is_error"), "created_at": r.get::<DateTime<Utc>, _>("created_at"),
            })
        })
        .collect();
    let actions: Vec<Value> = sqlx::query("select * from (select id, message_id, member_id, kind, args, why, status, result, created_at from group_actions where group_id = $1 order by created_at desc limit 200) a order by created_at")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<Uuid, _>("id"), "message_id": r.get::<Uuid, _>("message_id"), "member_id": r.get::<Option<Uuid>, _>("member_id"),
                "kind": r.get::<String, _>("kind"), "args": r.get::<Value, _>("args"), "why": r.get::<String, _>("why"),
                "status": r.get::<String, _>("status"), "result": r.get::<String, _>("result"),
            })
        })
        .collect();
    let dossier = sqlx::query("select version, content, disputed from dossier_versions where group_id = $1 order by version desc limit 1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(db)?
        .map(|r| json!({ "version": r.get::<i32, _>("version"), "content": r.get::<Value, _>("content"), "disputed": r.get::<Value, _>("disputed") }));
    let history: Vec<Value> = sqlx::query("select version, note, author_id, created_at from dossier_versions where group_id = $1 order by version desc limit 20")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db)?
        .iter()
        .map(|r| json!({ "version": r.get::<i32, _>("version"), "note": r.get::<String, _>("note"), "author_id": r.get::<Option<Uuid>, _>("author_id"), "created_at": r.get::<DateTime<Utc>, _>("created_at") }))
        .collect();
    let summaries: Vec<Value> = sqlx::query("select stage, text, created_at from stage_summaries where group_id = $1 order by created_at")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db)?
        .iter()
        .map(|r| json!({ "stage": r.get::<String, _>("stage"), "text": r.get::<String, _>("text"), "created_at": r.get::<DateTime<Utc>, _>("created_at") }))
        .collect();
    let walkthroughs: Vec<Value> = sqlx::query("select w.run_id, w.goal, r.status from walkthroughs w join runs r on r.id = w.run_id where w.group_id = $1 order by w.created_at")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db)?
        .iter()
        .map(|r| json!({ "run_id": r.get::<Uuid, _>("run_id"), "goal": r.get::<String, _>("goal"), "status": r.get::<String, _>("status") }))
        .collect();
    let tasks: Vec<Value> = sqlx::query("select no, assignee, kind, title, req_codes, status, result, request_id from group_tasks where group_id = $1 order by no")
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            json!({
                "no": r.get::<i32, _>("no"), "assignee": r.get::<Option<Uuid>, _>("assignee"), "kind": r.get::<String, _>("kind"), "title": r.get::<String, _>("title"),
                "req_codes": r.get::<Vec<String>, _>("req_codes"), "status": r.get::<String, _>("status"), "result": r.get::<String, _>("result"), "request_id": r.get::<Option<Uuid>, _>("request_id"),
            })
        })
        .collect();
    let body = json!({
        "dossier_history": history,
        "tasks": tasks,
        "budget_casegen": g.get::<i32, _>("budget_casegen"), "used_casegen": g.get::<i32, _>("used_casegen"),
        "walkthroughs": walkthroughs,
        "budget_walkthroughs": g.get::<i32, _>("budget_walkthroughs"), "used_walkthroughs": g.get::<i32, _>("used_walkthroughs"),
        "summaries": summaries,
        "id": id, "module_id": g.get::<Option<Uuid>, _>("module_id"), "creator": g.get::<String, _>("creator"),
        "stage": g.get::<String, _>("stage"), "status": g.get::<String, _>("status"), "pause_reason": g.get::<String, _>("pause_reason"),
        "budget_turns": g.get::<i32, _>("budget_turns"), "used_turns": g.get::<i32, _>("used_turns"),
        "budget_api_usd": g.get::<i64, _>("budget_api_micro") as f64 / 1e6, "api_spent_usd": g.get::<i64, _>("api_micro") as f64 / 1e6,
        "speaking": state.app.0.group_turns.speaking(id), "members": members, "messages": messages, "actions": actions, "dossier": dossier,
    });
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

#[derive(Deserialize)]
pub(crate) struct BindBody {
    #[serde(default)]
    node_role_id: Option<String>,
    #[serde(default)]
    server_role_id: Option<Uuid>,
}

pub(crate) async fn api_bind(State(state): State<ApiState>, Path((id, member)): Path<(Uuid, Uuid)>, headers: HeaderMap, Json(body): Json<BindBody>) -> Result<StatusCode, ApiError> {
    require_creator(&state, &headers, id).await?;
    let node_role = body.node_role_id.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    if node_role.is_some() && body.server_role_id.is_some() {
        return Err(bad("节点角色和服务端角色只能选一个"));
    }
    if node_role.as_ref().is_some_and(|r| r.chars().count() > 100 || crate::configs::has_key_shape(r)) {
        return Err(bad("节点角色 id 不对"));
    }
    if let Some(role) = body.server_role_id {
        if crate::openai::load_role(state.app.pool(), role).await.map_err(db)?.is_none() {
            return Err(bad("没有这个服务端角色"));
        }
    }
    let done = sqlx::query("update group_members set node_role_id = $3, server_role_id = $4 where id = $2 and group_id = $1 and kind = 'ai'")
        .bind(id)
        .bind(member)
        .bind(node_role)
        .bind(body.server_role_id)
        .execute(state.app.pool())
        .await
        .map_err(db)?;
    if done.rows_affected() == 0 { Err((StatusCode::NOT_FOUND, "群里没有这个 AI 成员".into())) } else { Ok(StatusCode::NO_CONTENT) }
}

fn next_view(decision: Decision) -> Value {
    match decision {
        Decision::Speak(member) => json!({ "next": "speak", "member": member }),
        Decision::Wait(reason) => json!({ "next": "wait", "reason": reason }),
        Decision::Stop(reason) => json!({ "next": "stop", "reason": reason }),
    }
}

#[derive(Deserialize)]
pub(crate) struct ControlBody {
    /// true = 继续自动推进；false = 暂停
    run: bool,
    #[serde(default)]
    budget_turns: Option<i32>,
    #[serde(default)]
    budget_api_usd: Option<f64>,
    /// 主席切换阶段
    #[serde(default)]
    stage: Option<String>,
    /// 手机走查次数预算
    #[serde(default)]
    budget_walkthroughs: Option<i32>,
    /// 出用例次数预算
    #[serde(default)]
    budget_casegen: Option<i32>,
}

pub(crate) async fn api_control(State(state): State<ApiState>, Path(id): Path<Uuid>, headers: HeaderMap, Json(body): Json<ControlBody>) -> Result<Json<Value>, ApiError> {
    require_creator(&state, &headers, id).await?;
    if body.budget_turns.is_some_and(|b| !(0..=MAX_BUDGET_TURNS).contains(&b)) {
        return Err(bad(format!("发言轮数预算要在 0 到 {MAX_BUDGET_TURNS} 之间")));
    }
    if body.budget_api_usd.is_some_and(|b| !(0.0..=MAX_BUDGET_USD).contains(&b)) {
        return Err(bad(format!("群的 OpenAI 上限要在 0 到 {MAX_BUDGET_USD} 美元之间")));
    }
    if body.budget_walkthroughs.is_some_and(|b| !(0..=MAX_WALKTHROUGHS).contains(&b)) {
        return Err(bad(format!("走查次数预算要在 0 到 {MAX_WALKTHROUGHS} 之间")));
    }
    if body.budget_casegen.is_some_and(|b| !(0..=MAX_CASEGEN).contains(&b)) {
        return Err(bad(format!("出用例次数预算要在 0 到 {MAX_CASEGEN} 之间")));
    }
    if let Some(stage) = &body.stage {
        if !STAGES.contains(&stage.as_str()) {
            return Err(bad("没有这个阶段"));
        }
        let mut tx = state.app.pool().begin().await.map_err(db)?;
        let changed = sqlx::query("update groups set stage = $2 where id = $1 and stage <> $2").bind(id).bind(stage).execute(&mut *tx).await.map_err(db)?;
        if changed.rows_affected() > 0 {
            engine::system_message(&mut tx, id, &format!("主席把阶段切到「{}」", stage_label(stage)), false).await.map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
    }
    sqlx::query("update groups set status = $2, pause_reason = $3, budget_turns = coalesce($4, budget_turns), budget_api_micro = coalesce($5, budget_api_micro), budget_walkthroughs = coalesce($6, budget_walkthroughs), budget_casegen = coalesce($7, budget_casegen) where id = $1")
        .bind(id)
        .bind(if body.run { "active" } else { "paused" })
        .bind(if body.run { "" } else { "主席暂停了" })
        .bind(body.budget_turns)
        .bind(body.budget_api_usd.map(|b| (b * 1e6).round() as i64))
        .bind(body.budget_walkthroughs)
        .bind(body.budget_casegen)
        .execute(state.app.pool())
        .await
        .map_err(db)?;
    crate::groups::tasks::progress(&state.app).await.map_err(db)?;
    let decision = advance(state.app.clone(), id).await.map_err(db)?;
    Ok(Json(next_view(decision)))
}

async fn check_message(state: &ApiState, text: &str) -> Result<String, ApiError> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(bad(format!("消息不能为空，也不超过 {MAX_MESSAGE_CHARS} 个字")));
    }
    let cleaned = engine::clean(&state.app, text).await.map_err(db)?;
    if cleaned != text {
        return Err(bad("这段话里像是有密码、账号或密钥，没有保存。账号请用占位符 {{account.xxx}}"));
    }
    Ok(cleaned)
}

/// 主席在群里说一句。
async fn chair_says(conn: &mut sqlx::PgConnection, group: Uuid, user: Uuid, text: &str, mentions: &[Uuid], reply_to: Option<Uuid>) -> Result<Uuid, ApiError> {
    let me: Uuid = sqlx::query_scalar("select id from group_members where group_id = $1 and user_id = $2").bind(group).bind(user).fetch_optional(&mut *conn).await.map_err(db)?.ok_or((StatusCode::CONFLICT, "你还不是这个群的成员，请先组建一次".to_string()))?;
    let known: i64 = sqlx::query_scalar("select count(*) from group_members where group_id = $1 and id = any($2)").bind(group).bind(mentions).fetch_one(&mut *conn).await.map_err(db)?;
    if known as usize != mentions.len() {
        return Err(bad("@ 的成员不在这个群里（或写重了）"));
    }
    if let Some(reply) = reply_to {
        let ok: bool = sqlx::query_scalar("select exists(select 1 from group_messages where id = $1 and group_id = $2)").bind(reply).bind(group).fetch_one(&mut *conn).await.map_err(db)?;
        if !ok {
            return Err(bad("要回复的消息不在这个群里"));
        }
    }
    sqlx::query_scalar("insert into group_messages (group_id, author_kind, author_id, text, mentions, reply_to) values ($1,'human',$2,$3,$4,$5) returning id")
        .bind(group)
        .bind(me)
        .bind(text)
        .bind(mentions)
        .bind(reply_to)
        .fetch_one(conn)
        .await
        .map_err(db)
}

#[derive(Deserialize)]
pub(crate) struct PostBody {
    text: String,
    #[serde(default)]
    mentions: Vec<Uuid>,
    #[serde(default)]
    reply_to: Option<Uuid>,
}

pub(crate) async fn api_post(State(state): State<ApiState>, Path(id): Path<Uuid>, headers: HeaderMap, Json(body): Json<PostBody>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = require_creator(&state, &headers, id).await?;
    let text = check_message(&state, &body.text).await?;
    let mut conn = state.app.pool().acquire().await.map_err(db)?;
    let message = chair_says(&mut conn, id, user, &text, &body.mentions, body.reply_to).await?;
    drop(conn);
    let decision = advance(state.app.clone(), id).await.map_err(db)?;
    let mut out = next_view(decision);
    out["message_id"] = json!(message);
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Deserialize)]
pub(crate) struct AnswerBody {
    text: String,
}

/// 回答 AI 向主席提的问题，或对交到主席这里的事下结论：动作标成已答，回答作为一条 @ 提问人的消息进群。
pub(crate) async fn api_answer(State(state): State<ApiState>, Path((id, action)): Path<(Uuid, Uuid)>, headers: HeaderMap, Json(body): Json<AnswerBody>) -> Result<Json<Value>, ApiError> {
    let user = require_creator(&state, &headers, id).await?;
    let text = check_message(&state, &body.text).await?;
    let mut tx = state.app.pool().begin().await.map_err(db)?;
    let row = sqlx::query(
        "update group_actions set status = 'confirmed', result = $3, decided_by = $4, decided_at = clock_timestamp()
         where id = $2 and group_id = $1 and status = 'pending' and (kind = 'ask_chairman' or (kind = 'escalate' and args->>'to' = 'chair'))
         returning member_id, message_id",
    )
    .bind(id)
    .bind(action)
    .bind(text.chars().take(2000).collect::<String>())
    .bind(user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or((StatusCode::NOT_FOUND, "没有这个等你回答的事".to_string()))?;
    let asker: Vec<Uuid> = row.get::<Option<Uuid>, _>("member_id").into_iter().collect();
    chair_says(&mut tx, id, user, &text, &asker, Some(row.get("message_id"))).await?;
    tx.commit().await.map_err(db)?;
    let decision = advance(state.app.clone(), id).await.map_err(db)?;
    Ok(Json(next_view(decision)))
}

/// 确认一条提议（生成用例、发起测试）：只有建群人能确认。先抢占（连点两次不会执行两遍），再核对一遍，然后用建群人的身份执行。
/// 结果记在动作上，并作为一条系统消息进群，提议的人下一轮能看到。
pub(crate) async fn api_confirm(State(state): State<ApiState>, Path((id, action)): Path<(Uuid, Uuid)>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let user = require_creator(&state, &headers, id).await?;
    let pool = state.app.pool();
    let row = sqlx::query(
        "update group_actions set status = 'confirmed', decided_by = $3, decided_at = clock_timestamp()
         where id = $2 and group_id = $1 and status = 'pending' and kind in ('generate_cases', 'run_tests')
         returning kind, args",
    )
    .bind(id)
    .bind(action)
    .bind(user)
    .fetch_optional(pool)
    .await
    .map_err(db)?
    .ok_or((StatusCode::NOT_FOUND, "没有这条等你确认的提议（可能已经处理过）".to_string()))?;
    let (kind, args): (String, Value) = (row.get("kind"), row.get("args"));
    let (status, result, next) = match proposals::execute(&state.app, id, &kind, &args, user).await {
        Ok((result, next)) => ("confirmed", result, next),
        Err(reason) => ("failed", reason, Value::Null),
    };
    let result: String = result.chars().take(1900).collect();
    let mut tx = pool.begin().await.map_err(db)?;
    sqlx::query("update group_actions set status = $2, result = $3 where id = $1").bind(action).bind(status).bind(&result).execute(&mut *tx).await.map_err(db)?;
    let what = proposals::describe(&kind, &args);
    let text = if status == "confirmed" { format!("主席确认了提议「{what}」：{result}") } else { format!("主席确认了提议「{what}」，但没做成：{result}") };
    engine::system_message(&mut tx, id, &text, status == "failed").await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    if status == "failed" {
        return Err((StatusCode::CONFLICT, result));
    }
    Ok(Json(json!({ "result": result, "next": next })))
}

/// 忽略一条提议：什么也不执行，群里留一条系统消息。
pub(crate) async fn api_dismiss(State(state): State<ApiState>, Path((id, action)): Path<(Uuid, Uuid)>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let user = require_creator(&state, &headers, id).await?;
    let mut tx = state.app.pool().begin().await.map_err(db)?;
    let row = sqlx::query(
        "update group_actions set status = 'dismissed', decided_by = $3, decided_at = clock_timestamp()
         where id = $2 and group_id = $1 and status = 'pending' and kind in ('generate_cases', 'run_tests')
         returning kind, args",
    )
    .bind(id)
    .bind(action)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or((StatusCode::NOT_FOUND, "没有这条等你确认的提议（可能已经处理过）".to_string()))?;
    let what = proposals::describe(&row.get::<String, _>("kind"), &row.get::<Value, _>("args"));
    engine::system_message(&mut tx, id, &format!("主席忽略了提议「{what}」，没有执行。"), false).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(StatusCode::NO_CONTENT)
}
