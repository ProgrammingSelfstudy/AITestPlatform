//! 一轮发言的下发与收尾：选人 → 拼包 → 发给节点或服务端直接调 → 核对动作 → 落库 → 排下一轮。
//!
//! - 每个群同时只有一轮在进行。
//! - 任何失败（节点不在线、角色不可用、额度或上限用完、超时、模型报错）都停住这个群并在群里写明原因，
//!   **不重试、不换节点、不换来源、不自动加预算**（规则 1、9）。
//! - 动作只是申请：这里按库里的数据和发言人的岗位再核对一遍。
//! - 群消息、动作参数、档案落库前过一遍脱敏（规则 2）。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use protocol::{CheckStatus, GroupAction, GroupTurn, GroupTurnDone, ServerMsg};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::context::{self, Member};
use super::scheduler::{self, Decision};
use super::{LOOKUPS, allowed_actions, post_label, reporting, requirements, stage_label, tasks, walkthrough};
use crate::reviews::Redactor;
use crate::{AppState, openai};

/// 一轮发言超过这么久没结果就当失败。
pub const TURN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_TEXT: usize = 30_000;
const DROPPED_SECRET: &str = "（这段内容疑似含明文凭证，已整段丢弃）";

#[derive(Debug, Clone)]
pub struct Pending {
    turn_id: Uuid,
    member: Uuid,
    /// None = 服务端角色，服务端自己在调
    node: Option<Uuid>,
    /// 拼输入包的时刻
    seen: DateTime<Utc>,
    at: Instant,
    /// 结果已经在落库，别的结果和超时清理不要再碰
    closing: bool,
}

#[derive(Default)]
pub struct Turns {
    /// 群 id → 进行中的那一轮
    running: std::sync::Mutex<HashMap<Uuid, Pending>>,
    /// 选人和下发要串行，否则同时进来的两次推进会让两个人一起开口
    deciding: tokio::sync::Mutex<()>,
}

impl Turns {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Pending>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 正在发言的成员
    pub fn speaking(&self, group: Uuid) -> Option<Uuid> {
        self.map().get(&group).map(|p| p.member)
    }

    /// 认领一轮来收尾：只有第一个认领成功。
    fn claim(&self, matches: impl Fn(&Pending) -> bool) -> Vec<(Uuid, Pending)> {
        self.map()
            .iter_mut()
            .filter(|(_, p)| !p.closing && matches(p))
            .map(|(g, p)| {
                p.closing = true;
                (*g, p.clone())
            })
            .collect()
    }
}

/// 过一遍脱敏：已知的账号明文换掉；长得像密钥或「密码："…"」的整段丢掉。占位符 `{{account.xxx}}` 保留。
pub(crate) async fn clean(app: &AppState, text: &str) -> Result<String, sqlx::Error> {
    let mut conn = app.pool().acquire().await?;
    let redactor = Redactor::load(app, &mut conn).await.map_err(|(_, why)| sqlx::Error::Protocol(why.into()))?;
    Ok(clean_with(&redactor, text))
}

pub(crate) fn clean_with(redactor: &Redactor, text: &str) -> String {
    if crate::configs::has_key_shape(text) || crate::trials::looks_like_secret(text) {
        DROPPED_SECRET.into()
    } else {
        redactor.mask(text)
    }
}

fn clean_value(redactor: &Redactor, value: &mut Value) {
    match value {
        Value::String(s) => *s = clean_with(redactor, s),
        Value::Array(items) => items.iter_mut().for_each(|v| clean_value(redactor, v)),
        Value::Object(fields) => fields.values_mut().for_each(|v| clean_value(redactor, v)),
        _ => {}
    }
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub(crate) async fn system_message(conn: &mut PgConnection, group: Uuid, text: &str, is_error: bool) -> Result<(), sqlx::Error> {
    sqlx::query("insert into group_messages (group_id, author_kind, text, is_error) values ($1,'system',$2,$3)")
        .bind(group)
        .bind(clip(text, MAX_TEXT))
        .bind(is_error)
        .execute(conn)
        .await?;
    Ok(())
}

/// 停住这个群并写明原因。已经停住的不重复写。
pub(crate) async fn pause(app: &AppState, group: Uuid, reason: &str) -> Result<(), sqlx::Error> {
    let mut tx = app.pool().begin().await?;
    let done = sqlx::query("update groups set status = 'paused', pause_reason = $2 where id = $1 and status = 'active'")
        .bind(group)
        .bind(clip(reason, 600))
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() > 0 {
        system_message(&mut tx, group, &format!("已停住：{reason}"), false).await?;
    }
    tx.commit().await
}

type Advance = Pin<Box<dyn Future<Output = Result<Decision, sqlx::Error>> + Send>>;

/// 推进一步：该谁说话就让谁说。返回这次的决定（给页面看）。
pub fn advance(app: AppState, group: Uuid) -> Advance {
    Box::pin(async move {
        let turns = &app.0.group_turns;
        let _deciding = turns.deciding.lock().await;
        if let Some(member) = turns.speaking(group) {
            return Ok(Decision::Speak(member));
        }
        let decision = scheduler::next(app.pool(), group).await?;
        match &decision {
            Decision::Speak(member) => {
                if let Some(reason) = start(&app, group, *member).await? {
                    pause(&app, group, &reason).await?;
                    return Ok(Decision::Stop(reason));
                }
            }
            Decision::Stop(reason) => {
                // 设过预算、跑到头了：落成停住状态，免得看起来还在进行
                let budget: i32 = sqlx::query_scalar("select budget_turns from groups where id = $1").bind(group).fetch_one(app.pool()).await?;
                if budget > 0 {
                    pause(&app, group, reason).await?;
                }
            }
            Decision::Wait(_) => {}
        }
        Ok(decision)
    })
}

/// 在线节点里找一个这个角色检测通过的。
async fn node_for_role(app: &AppState, role: &str) -> Result<Result<Uuid, String>, sqlx::Error> {
    let nodes: Vec<Uuid> = sqlx::query_scalar("select id from nodes order by id").fetch_all(app.pool()).await?;
    let mut online = false;
    for node in nodes {
        if !app.node_connected(node).await {
            continue;
        }
        online = true;
        let ready = app.roles_report(node).is_some_and(|r| r.roles.iter().any(|r| r.config.id == role && r.check.status == CheckStatus::Ok));
        if ready {
            return Ok(Ok(node));
        }
    }
    Ok(Err(if online {
        format!("在线的节点上没有检测通过的角色「{role}」，请管理员到「角色与模型」页检测后再继续")
    } else {
        "节点没有在线，上线后再继续".into()
    }))
}

/// 开始一轮。返回 `Some(原因)` 表示没法开始。调用方持有 `deciding`。
async fn start(app: &AppState, group: Uuid, member_id: Uuid) -> Result<Option<String>, sqlx::Error> {
    let pool = app.pool();
    let Some(member) = context::members(pool, group).await?.into_iter().find(|m| m.id == member_id && m.bound()) else {
        return Ok(Some("要发言的成员没有绑好模型".into()));
    };
    let g = sqlx::query("select creator_user_id, budget_api_micro from groups where id = $1").bind(group).fetch_one(pool).await?;
    let creator: Uuid = g.get("creator_user_id");

    enum Via {
        Node(Uuid, String),
        Server(openai::ServerRole, i64),
    }
    let via = match (&member.node_role_id, member.server_role_id) {
        (Some(role), _) => match node_for_role(app, role).await? {
            Ok(node) => Via::Node(node, role.clone()),
            Err(why) => return Ok(Some(why)),
        },
        (None, Some(id)) => match openai::load_role(pool, id).await? {
            Some(role) => Via::Server(role, g.get("budget_api_micro")),
            None => return Ok(Some(format!("{}绑的服务端角色已经删掉了", member.label()))),
        },
        (None, None) => return Ok(Some("要发言的成员没有绑好模型".into())),
    };

    let seen: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()").fetch_one(pool).await?;
    let packet = context::build(pool, group, &member).await?;
    // 先扣一轮：失败的调用也可能花了额度
    let spent = sqlx::query("update groups set used_turns = used_turns + 1 where id = $1 and status = 'active' and used_turns < budget_turns").bind(group).execute(pool).await?;
    if spent.rows_affected() == 0 {
        return Ok(Some("发言轮数到上限或群已停住".into()));
    }
    let turn_id = Uuid::new_v4();
    let node = match &via {
        Via::Node(node, _) => Some(*node),
        Via::Server(..) => None,
    };
    app.0.group_turns.map().insert(group, Pending { turn_id, member: member.id, node, seen, at: Instant::now(), closing: false });
    let turn = GroupTurn { openai_grant: None, turn_id, group_id: group, member_id: member.id, role_id: String::new(), packet: packet.text, recent: packet.recent };
    match via {
        Via::Node(node, role_id) => {
            let role = app.roles_report(node).and_then(|r| r.roles.into_iter().map(|r| r.config).find(|r| r.id == role_id));
            let openai_grant = match role {
                Some(role) => crate::openai_proxy::grant_for_role(pool, node, creator, &role, Some(group), 900).await?,
                None => None,
            };
            if !app.send_to(node, ServerMsg::GroupTurn(GroupTurn { role_id, openai_grant, ..turn })).await {
                app.0.group_turns.map().remove(&group);
                sqlx::query("update groups set used_turns = used_turns - 1 where id = $1").bind(group).execute(pool).await?;
                return Ok(Some("节点刚刚断线了，这一轮没有发出去".into()));
            }
        }
        Via::Server(role, cap_micro) => {
            tokio::spawn(server_turn(app.clone(), creator, role, cap_micro, turn));
        }
    }
    Ok(None)
}

/// 服务端角色：服务端直接调 OpenAI，费用记在建群人名下，受群上限和每月上限约束。
async fn server_turn(app: AppState, creator: Uuid, role: openai::ServerRole, cap_micro: i64, turn: GroupTurn) {
    let input = agent::group::build_prompt(&turn);
    let call = openai::Call {
        user_id: creator,
        role: &role,
        group: Some(openai::GroupCap { group_id: turn.group_id, cap_micro }),
        instructions: agent::group::GROUP_SYSTEM,
        input: &input,
        max_output_tokens: role.max_output_tokens as u32,
    };
    let done = match openai::call(app.pool(), &app.openai_settings(), call).await {
        Ok(reply) => {
            let p = agent::group::parse_turn(&reply.text);
            let text = if p.dropped > 0 { format!("{}\n\n（有 {} 处点名或动作格式不对、不在允许的范围内，已忽略。）", p.text, p.dropped) } else { p.text };
            GroupTurnDone { turn_id: turn.turn_id, ok: true, text, mentions: p.mentions, actions: p.actions, error: String::new() }
        }
        Err(e) => GroupTurnDone { turn_id: turn.turn_id, ok: false, text: String::new(), mentions: vec![], actions: vec![], error: e.to_string() },
    };
    for (group, pending) in app.0.group_turns.claim(|p| p.turn_id == turn.turn_id) {
        if let Err(e) = close(app.clone(), group, pending, done.clone()).await {
            tracing::error!(%group, "群发言结果落库失败：{e}");
        }
    }
}

/// 节点送回发言结果。对不上进行中的发言（过期、别的节点冒送）就忽略。
pub(crate) async fn on_node_done(app: &AppState, node: Uuid, done: GroupTurnDone) -> Result<(), sqlx::Error> {
    let claimed = app.0.group_turns.claim(|p| p.turn_id == done.turn_id && p.node == Some(node));
    if claimed.is_empty() {
        tracing::warn!(%node, turn_id = %done.turn_id, "收到没有对应发言的结果，忽略");
    }
    for (group, pending) in claimed {
        close(app.clone(), group, pending, done.clone()).await?;
    }
    Ok(())
}

async fn fail_turns(app: &AppState, claimed: Vec<(Uuid, Pending)>, error: &str) -> Result<(), sqlx::Error> {
    for (group, pending) in claimed {
        let done = GroupTurnDone { turn_id: pending.turn_id, ok: false, text: String::new(), mentions: vec![], actions: vec![], error: error.into() };
        close(app.clone(), group, pending, done).await?;
    }
    Ok(())
}

pub(crate) async fn node_gone(app: &AppState, node: Uuid) -> Result<(), sqlx::Error> {
    let claimed = app.0.group_turns.claim(|p| p.node == Some(node));
    fail_turns(app, claimed, "节点断线了").await
}

pub(crate) async fn expire_stale(app: &AppState, timeout: Duration) -> Result<(), sqlx::Error> {
    let claimed = app.0.group_turns.claim(|p| p.at.elapsed() >= timeout);
    fail_turns(app, claimed, "超过时限没有回音（节点或模型卡住了）").await
}

/// 收尾一轮：落库，腾出位置，成功就排下一轮。
async fn close(app: AppState, group: Uuid, pending: Pending, done: GroupTurnDone) -> Result<(), sqlx::Error> {
    let recorded = record(&app, group, &pending, &done).await;
    app.0.group_turns.map().remove(&group);
    let wake = match recorded {
        Ok(wake) => wake,
        Err(e) => {
            pause(&app, group, "这一轮发言没能存下来").await?;
            return Err(e);
        }
    };
    if done.ok {
        tasks::progress(&app).await?;
        advance(app.clone(), group).await?;
    }
    // 汇报、上交、裁决带回：别的群也该动了
    for other in wake {
        advance(app.clone(), other).await?;
    }
    Ok(())
}

/// 落库。返回除本群外还要推进的群。
async fn record(app: &AppState, group: Uuid, pending: &Pending, done: &GroupTurnDone) -> Result<Vec<Uuid>, sqlx::Error> {
    let pool = app.pool();
    let members = context::members(pool, group).await?;
    let Some(me) = members.iter().find(|m| m.id == pending.member) else { return Ok(vec![]) };
    let mut conn = pool.acquire().await?;
    let redactor = Redactor::load(app, &mut conn).await.map_err(|(_, why)| sqlx::Error::Protocol(why.into()))?;
    drop(conn);

    if !done.ok {
        let reason = clip(&clean_with(&redactor, &done.error), 500);
        let text = format!("{}没有发言成功：{reason}", me.label());
        sqlx::query("insert into group_messages (group_id, author_kind, author_id, text, is_error) values ($1,'ai',$2,$3,true)").bind(group).bind(me.id).bind(&text).execute(pool).await?;
        pause(app, group, &text).await?;
        return Ok(vec![]);
    }

    let mut text = clip(clean_with(&redactor, done.text.trim()).trim(), MAX_TEXT - 2000);
    if text.is_empty() {
        text = "（没有说话，只提交了动作）".into();
    }
    let mut mentions: Vec<Uuid> = vec![];
    for name in &done.mentions {
        mentions.extend(find_members(&members, name).into_iter().filter(|id| *id != me.id));
    }

    let (project, module): (Uuid, Option<Uuid>) = sqlx::query_as("select project_id, module_id from groups where id = $1").bind(group).fetch_one(pool).await?;
    let doc = requirements::group_doc(pool, project, module).await?;

    // 走查要看节点在不在线，得在开事务之前查
    let host = if done.actions.iter().any(|a| a.kind == "request_walkthrough") {
        walkthrough::find_host(app).await?
    } else {
        Err(String::new())
    };
    let has_accounts = app.account_key().is_some();

    let mut tx = pool.begin().await?;
    // 这一轮的输入包里已经带上了之前要查的内容
    sqlx::query("update group_actions set status = 'confirmed', result = '结果已带给提问人', decided_at = clock_timestamp() where group_id = $1 and member_id = $2 and kind = any($3) and status = 'pending' and created_at <= $4")
        .bind(group)
        .bind(me.id)
        .bind(&LOOKUPS[..])
        .bind(pending.seen)
        .execute(&mut *tx)
        .await?;
    let message: Uuid = sqlx::query_scalar("insert into group_messages (group_id, author_kind, author_id, text, seen_until) values ($1,'ai',$2,$3,$4) returning id")
        .bind(group)
        .bind(me.id)
        .bind(&text)
        .bind(pending.seen)
        .fetch_one(&mut *tx)
        .await?;
    let turn = Turn { group, message, me, members: &members, doc, host, has_accounts };
    let mut notes = vec![];
    let mut evidence: Vec<Value> = vec![];
    let mut blocking = false;
    let mut stop = None;
    let mut wake = vec![];
    for (i, action) in done.actions.iter().enumerate() {
        let mut action = action.clone();
        clean_value(&redactor, &mut action.args);
        action.why = clip(&clean_with(&redactor, &action.why), 600);
        let verdict = if i >= agent::group::MAX_ACTIONS {
            Err("一次发言的动作太多".to_string())
        } else if !agent::group::KINDS.contains(&action.kind.as_str()) {
            Err(format!("动作「{}」现在没有开放", clip(&action.kind, 40)))
        } else if !allowed_actions(&me.post).contains(&action.kind.as_str()) {
            Err(format!("{}不能用动作 {}", post_label(&me.post), action.kind))
        } else if !agent::group::shape_ok(&action) {
            Err(format!("动作 {} 的内容不合格（反驳必须带证据）", action.kind))
        } else {
            apply(&mut tx, &turn, &action).await?
        };
        match verdict {
            Ok(applied) => {
                mentions.extend(applied.mention);
                evidence.extend(applied.evidence);
                blocking |= applied.blocking;
                stop = stop.or(applied.stop);
                wake.extend(applied.wake);
                if let Some(args) = applied.args {
                    action.args = args;
                }
                let id = store_action(&mut tx, &turn, &action, applied.status, "").await?;
                if let Some(t) = applied.task {
                    sqlx::query("insert into group_tasks (group_id, no, assignee, assigned_by, action_id, kind, title, req_codes) values ($1, (select coalesce(max(no), 0) + 1 from group_tasks where group_id = $1), $2,$3,$4,$5,$6,$7)")
                        .bind(group)
                        .bind(t.assignee)
                        .bind(me.id)
                        .bind(id)
                        .bind(t.kind)
                        .bind(t.title)
                        .bind(t.codes)
                        .execute(&mut *tx)
                        .await?;
                }
                if let Some(w) = applied.walk {
                    sqlx::query("insert into walkthroughs (run_id, group_id, requested_by, action_id, goal, self_login) values ($1,$2,$3,$4,$5,$6)")
                        .bind(w.run_id)
                        .bind(group)
                        .bind(me.id)
                        .bind(id)
                        .bind(w.goal)
                        .bind(w.self_login)
                        .execute(&mut *tx)
                        .await?;
                    system_message(&mut tx, group, "手机走查已排队，结束后流程记录会发到群里。", false).await?;
                }
            }
            Err(why) => {
                // 白名单之外的类型库里存不了，只在消息里记原因
                if agent::group::KINDS.contains(&action.kind.as_str()) {
                    store_action(&mut tx, &turn, &action, "rejected", &why).await?;
                }
                notes.push(why);
            }
        }
    }
    if !notes.is_empty() {
        text.push_str(&format!("\n\n（有 {} 个动作核对不通过，已丢掉：{}）", notes.len(), notes.join("；")));
    }
    mentions.sort_unstable();
    mentions.dedup();
    sqlx::query("update group_messages set text = $2, mentions = $3, evidence = $4 where id = $1")
        .bind(message)
        .bind(clip(&text, MAX_TEXT))
        .bind(&mentions)
        .bind(Value::Array(evidence))
        .execute(&mut *tx)
        .await?;
    if blocking {
        system_message(&mut tx, group, "有阻塞问题在等主席回答，回答之前不再自动推进。", false).await?;
    }
    if let Some(reason) = stop {
        let done = sqlx::query("update groups set status = 'paused', pause_reason = $2 where id = $1 and status = 'active'").bind(group).bind(clip(&reason, 600)).execute(&mut *tx).await?;
        if done.rows_affected() > 0 {
            system_message(&mut tx, group, &format!("已停住：{reason}"), false).await?;
        }
    }
    tx.commit().await?;
    Ok(wake)
}

/// 模型按名字点人：认名字、「名字（岗位）」和岗位名（「主席」= 所有真人主席）。
fn find_members(members: &[Member], name: &str) -> Vec<Uuid> {
    let exact: Vec<Uuid> = members.iter().filter(|m| m.name == name || m.label() == name).map(|m| m.id).collect();
    if !exact.is_empty() {
        return exact;
    }
    members.iter().filter(|m| post_label(&m.post) == name).map(|m| m.id).collect()
}

struct Turn<'a> {
    group: Uuid,
    message: Uuid,
    me: &'a Member,
    members: &'a [Member],
    /// 项目最新一版需求文档
    doc: Option<Uuid>,
    /// 能跑走查的节点；本次没人申请走查时是空的错误
    host: Result<walkthrough::Host, String>,
    has_accounts: bool,
}

struct Applied {
    status: &'static str,
    mention: Vec<Uuid>,
    evidence: Vec<Value>,
    blocking: bool,
    /// 要停住群的原因
    stop: Option<String>,
    /// 新排队的走查
    walk: Option<walkthrough::Created>,
    /// 新派的任务
    task: Option<NewTask>,
    /// 另一个要推进的群
    wake: Option<Uuid>,
    /// 平台改写过的动作参数
    args: Option<Value>,
}

impl Applied {
    fn done() -> Self {
        Self { status: "confirmed", mention: vec![], evidence: vec![], blocking: false, stop: None, walk: None, task: None, wake: None, args: None }
    }
}

struct NewTask {
    assignee: Uuid,
    kind: &'static str,
    title: String,
    codes: Vec<String>,
}

fn list_arg(action: &GroupAction, key: &str) -> Vec<String> {
    action.args.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).collect()).unwrap_or_default()
}

/// 本群生成出来的某条用例：(用例 id, 复核状态)。
async fn group_case(conn: &mut PgConnection, group: Uuid, code: &str) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select c.id, c.review_status from group_tasks t join casegen_requests r on r.id = t.request_id join test_cases c on {} where t.group_id = $1 and c.code = $2 limit 1",
        tasks::CASES_OF_REQUEST
    )))
    .bind(group)
    .bind(code)
    .fetch_optional(conn)
    .await
}

async fn store_action(conn: &mut PgConnection, turn: &Turn<'_>, action: &GroupAction, status: &str, result: &str) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("insert into group_actions (group_id, message_id, member_id, kind, args, why, status, result, decided_at) values ($1,$2,$3,$4,$5,$6,$7,$8, case when $7 = 'pending' then null else clock_timestamp() end) returning id")
        .bind(turn.group)
        .bind(turn.message)
        .bind(turn.me.id)
        .bind(&action.kind)
        .bind(&action.args)
        .bind(&action.why)
        .bind(status)
        .bind(clip(result, 2000))
        .fetch_one(conn)
        .await
}

fn arg<'a>(action: &'a GroupAction, key: &str) -> &'a str {
    action.args.get(key).and_then(Value::as_str).map(str::trim).unwrap_or_default()
}

/// 群里的某条正常消息，返回它的作者。
async fn target_message(conn: &mut PgConnection, group: Uuid, target: &str) -> Result<Option<(Uuid, Option<Uuid>)>, sqlx::Error> {
    let Ok(id) = target.parse::<Uuid>() else { return Ok(None) };
    let row = sqlx::query("select id, author_id from group_messages where id = $1 and group_id = $2 and not is_error").bind(id).bind(group).fetch_optional(conn).await?;
    Ok(row.map(|r| (r.get("id"), r.get("author_id"))))
}

/// 当前档案：版本号、内容、有争议的字段。
async fn dossier(conn: &mut PgConnection, group: Uuid) -> Result<(i32, serde_json::Map<String, Value>, serde_json::Map<String, Value>), sqlx::Error> {
    let row = sqlx::query("select version, content, disputed from dossier_versions where group_id = $1 order by version desc limit 1").bind(group).fetch_optional(conn).await?;
    let object = |v: Value| v.as_object().cloned().unwrap_or_default();
    Ok(row.map(|r| (r.get("version"), object(r.get("content")), object(r.get("disputed")))).unwrap_or_default())
}

async fn new_dossier(conn: &mut PgConnection, turn: &Turn<'_>, version: i32, content: serde_json::Map<String, Value>, disputed: serde_json::Map<String, Value>, note: &str) -> Result<(), sqlx::Error> {
    sqlx::query("insert into dossier_versions (group_id, version, content, disputed, author_id, note) values ($1,$2,$3,$4,$5,$6)")
        .bind(turn.group)
        .bind(version + 1)
        .bind(Value::Object(content))
        .bind(Value::Object(disputed))
        .bind(turn.me.id)
        .bind(clip(note, 600))
        .execute(conn)
        .await?;
    Ok(())
}

/// 执行一个已经过岗位和形状检查的动作。`Err` = 对不上库里的数据，丢掉并记原因。
async fn apply(conn: &mut PgConnection, turn: &Turn<'_>, action: &GroupAction) -> Result<Result<Applied, String>, sqlx::Error> {
    let others = |author: Option<Uuid>| author.filter(|a| *a != turn.me.id && turn.members.iter().any(|m| m.id == *a)).into_iter().collect::<Vec<_>>();
    let mut applied = Applied::done();
    match action.kind.as_str() {
        "ask_chairman" => {
            applied.status = "pending";
            applied.blocking = action.args.get("blocking").and_then(Value::as_bool).unwrap_or(false);
            applied.mention = turn.members.iter().filter(|m| m.post == "chair").map(|m| m.id).collect();
        }
        "rebut" => {
            let target = arg(action, "target");
            if let Some(code) = target.strip_prefix("case:") {
                let Some((case, status)) = group_case(conn, turn.group, code).await? else { return Ok(Err(format!("反驳：本群没有生成过用例「{}」", clip(code, 40)))) };
                if status == "approved" {
                    // 已经批准的不改状态，交给主席决定
                    applied.mention = turn.members.iter().filter(|m| m.post == "chair").map(|m| m.id).collect();
                    applied.stop = Some(format!("{}对已批准的用例 {code} 提出异议，请主席决定", turn.me.label()));
                } else {
                    let note = format!("群评审异议（{}）：{}", turn.me.label(), arg(action, "reason"));
                    sqlx::query("update test_cases set review_status = 'needs_human', review_note = left(concat_ws('；', nullif(review_note, ''), $2::text), 600), reviewed_at = now() where id = $1")
                        .bind(case)
                        .bind(note)
                        .execute(conn)
                        .await?;
                    applied.mention = turn.members.iter().filter(|m| m.post == "lead" && m.id != turn.me.id).map(|m| m.id).collect();
                }
            } else if let Some(field) = target.strip_prefix("dossier:") {
                let (version, content, mut disputed) = dossier(conn, turn.group).await?;
                if !content.contains_key(field) {
                    return Ok(Err(format!("反驳：档案里没有字段「{field}」")));
                }
                disputed.insert(field.to_string(), json!(turn.message));
                new_dossier(conn, turn, version, content, disputed, &format!("{}对「{field}」提出异议", turn.me.label())).await?;
            } else {
                let Some((_, author)) = target_message(conn, turn.group, target).await? else { return Ok(Err("反驳：找不到要反驳的那条消息".into())) };
                applied.mention = others(author);
            }
            applied.evidence = action.args.get("evidence").and_then(Value::as_array).cloned().unwrap_or_default();
        }
        "rule" => {
            let Some((target, author)) = target_message(conn, turn.group, arg(action, "target")).await? else { return Ok(Err("裁决：找不到要裁决的那条消息".into())) };
            applied.mention = others(author);
            // 这条是下级上交来的：结论带回去
            applied.wake = reporting::resolve(&mut *conn, turn.group, &target.to_string(), &format!("{}裁决", turn.me.label()), arg(action, "decision")).await?;
            // 裁决的是对用例提异议的那条消息：裁决记到用例上，状态仍等人确认
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "update test_cases set review_note = left(concat_ws('；', nullif(review_note, ''), $3::text), 600) where review_status <> 'approved' and id in (
                     select c.id from group_actions a join group_tasks t on t.group_id = a.group_id join casegen_requests r on r.id = t.request_id join test_cases c on {}
                     where a.group_id = $1 and a.message_id = $2 and a.kind = 'rebut' and a.status <> 'rejected' and a.args->>'target' = 'case:' || c.code)",
                tasks::CASES_OF_REQUEST
            )))
            .bind(turn.group)
            .bind(target)
            .bind(format!("{}裁决：{}", turn.me.label(), arg(action, "decision")))
            .execute(&mut *conn)
            .await?;
            // 裁决的是对档案提异议的那条消息：争议结束
            let (version, content, mut disputed) = dossier(conn, turn.group).await?;
            let before = disputed.len();
            disputed.retain(|_, by| by.as_str() != Some(target.to_string().as_str()));
            if disputed.len() != before {
                new_dossier(conn, turn, version, content, disputed, &format!("裁决：{}", arg(action, "decision"))).await?;
            }
        }
        "update_dossier" => {
            let field = arg(action, "field").to_string();
            let (version, mut content, mut disputed) = dossier(conn, turn.group).await?;
            disputed.remove(&field);
            content.insert(field, action.args.get("value").cloned().unwrap_or(Value::Null));
            new_dossier(conn, turn, version, content, disputed, arg(action, "note")).await?;
        }
        "read_req" => {
            applied.status = "pending";
            let codes: Vec<String> = action.args.get("codes").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).collect()).unwrap_or_default();
            let known: i64 = sqlx::query_scalar("select count(*) from requirement_items where doc_id = $1 and code = any($2)").bind(turn.doc).bind(&codes).fetch_one(conn).await?;
            if known == 0 && arg(action, "query").is_empty() {
                return Ok(Err("读需求：给的编号在本群能看的需求文档里都不存在".into()));
            }
        }
        "search_chat" => applied.status = "pending",
        "read_case" => {
            applied.status = "pending";
            let mut known = false;
            for code in list_arg(action, "codes") {
                known |= group_case(&mut *conn, turn.group, &code).await?.is_some();
            }
            if !known {
                return Ok(Err("读用例：给的编号在本群生成的用例里都没有".into()));
            }
        }
        "report" => {
            let summary = arg(action, "summary");
            match reporting::module_name(&mut *conn, turn.group).await? {
                // 组长 → 总监群
                Some(module) => {
                    let facts = reporting::facts(&mut *conn, turn.group).await?;
                    let text = format!("【模块汇报】模块「{module}」{}：{summary}\n平台统计：{facts}", turn.me.label());
                    match reporting::director_of(&mut *conn, turn.group).await? {
                        Some(d) => {
                            reporting::post(&mut *conn, d.group, &text, &[d.member]).await?;
                            system_message(&mut *conn, turn.group, "汇报已发到总监群。", false).await?;
                            applied.wake = Some(d.group);
                        }
                        // 没有叫得动的总监：直接给主席
                        None => {
                            let chairs = reporting::chairs(&mut *conn, turn.group).await?;
                            reporting::post(conn, turn.group, &text, &chairs).await?;
                        }
                    }
                }
                // 总监 → 主席
                None => {
                    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(turn.group).fetch_one(&mut *conn).await?;
                    let overview = reporting::overview(&mut *conn, project).await?;
                    let chairs = reporting::chairs(&mut *conn, turn.group).await?;
                    reporting::post(conn, turn.group, &format!("【总监汇报】{summary}\n平台统计：\n{overview}"), &chairs).await?;
                }
            }
        }
        "escalate" => {
            let Some((target, _)) = target_message(&mut *conn, turn.group, arg(action, "target")).await? else { return Ok(Err("上交：找不到那条消息".into())) };
            let again: bool = sqlx::query_scalar("select exists(select 1 from group_actions where group_id = $1 and kind = 'escalate' and status = 'pending' and args->>'target' = $2)").bind(turn.group).bind(target.to_string()).fetch_one(&mut *conn).await?;
            if again {
                return Ok(Err("上交：这件事已经交上去了，还在等结论".into()));
            }
            let reason = arg(action, "reason");
            // 参数由平台重写：带回结论靠 relay，不能听模型的
            let mut args = json!({ "target": target, "reason": reason, "to": "chair" });
            match reporting::director_of(&mut *conn, turn.group).await? {
                Some(d) => {
                    let module = reporting::module_name(&mut *conn, turn.group).await?.unwrap_or_default();
                    let quote = reporting::quote(&mut *conn, turn.group, target).await?;
                    let text = format!("【上交裁决】模块「{module}」{}：{reason}\n原消息——{quote}\n请用 rule 裁决这条消息；裁不了就 escalate 给主席。", turn.me.label());
                    let relay = reporting::post(&mut *conn, d.group, &text, &[d.member]).await?;
                    args["to"] = json!("director");
                    args["relay"] = json!(relay);
                    args["relay_group"] = json!(d.group);
                    system_message(&mut *conn, turn.group, "已上交给总监裁决。", false).await?;
                    applied.wake = Some(d.group);
                }
                None => applied.mention = reporting::chairs(conn, turn.group).await?,
            }
            applied.status = "pending";
            applied.args = Some(args);
        }
        "assign" => {
            let kind = if arg(action, "kind") == "other" { "other" } else { "cases" };
            let found = find_members(turn.members, arg(action, "to"));
            let target = turn.members.iter().find(|m| found.contains(&m.id) && m.bound() && m.id != turn.me.id);
            let Some(target) = target else { return Ok(Err("分工：找不到这个能接活的同事".into())) };
            if kind == "cases" && !matches!(target.post.as_str(), "login_tester" | "biz_tester") {
                return Ok(Err("分工：出用例只能派给测试员".into()));
            }
            let g = sqlx::query("select module_id, (select count(*) from group_tasks where group_id = $1 and status in ('open','running')) as open from groups where id = $1 for update").bind(turn.group).fetch_one(&mut *conn).await?;
            if kind == "cases" && g.get::<Option<Uuid>, _>("module_id").is_none() {
                return Ok(Err("分工：总监群没有模块，不能出用例".into()));
            }
            if g.get::<i64, _>("open") >= tasks::MAX_OPEN {
                return Ok(Err("分工：没做完的任务太多了，先收尾".into()));
            }
            let title = arg(action, "task").to_string();
            let same: bool = sqlx::query_scalar("select exists(select 1 from group_tasks where group_id = $1 and assignee = $2 and title = $3 and status in ('open','running'))").bind(turn.group).bind(target.id).bind(&title).fetch_one(&mut *conn).await?;
            if same {
                return Ok(Err("分工：这件事已经派过了，还没做完".into()));
            }
            let codes = list_arg(action, "codes");
            let known: i64 = sqlx::query_scalar("select count(*) from requirement_items where doc_id = $1 and code = any($2)").bind(turn.doc).bind(&codes).fetch_one(conn).await?;
            if known as usize != codes.len() {
                return Ok(Err("分工：给的需求编号有不存在的（或写重了）".into()));
            }
            applied.status = "pending";
            // 出用例由平台排生成，不用叫人；其他事项叫接活的人
            if kind == "other" {
                applied.mention = vec![target.id];
            }
            applied.task = Some(NewTask { assignee: target.id, kind, title, codes });
        }
        "finish_task" => {
            let no = action.args.get("task").and_then(Value::as_i64).unwrap_or_default();
            let row = sqlx::query("select id, assignee, assigned_by, action_id from group_tasks where group_id = $1 and no = $2 and kind = 'other' and status = 'open' for update")
                .bind(turn.group)
                .bind(i32::try_from(no).unwrap_or_default())
                .fetch_optional(&mut *conn)
                .await?;
            let Some(row) = row else { return Ok(Err("交差：没有这个待办事项（出用例的任务由平台收尾）".into())) };
            if row.get::<Option<Uuid>, _>("assignee") != Some(turn.me.id) && !matches!(turn.me.post.as_str(), "lead" | "director") {
                return Ok(Err("交差：这不是派给你的事".into()));
            }
            let result = arg(action, "result");
            sqlx::query("update group_tasks set status = 'done', result = $2, finished_at = clock_timestamp() where id = $1").bind(row.get::<Uuid, _>("id")).bind(result).execute(&mut *conn).await?;
            sqlx::query("update group_actions set status = 'confirmed', result = $2, decided_at = clock_timestamp() where id = $1").bind(row.get::<Option<Uuid>, _>("action_id")).bind(result).execute(conn).await?;
            applied.mention = others(row.get("assigned_by"));
        }
        "close_stage" => {
            let stage: String = sqlx::query_scalar("select stage from groups where id = $1 for update").bind(turn.group).fetch_one(&mut *conn).await?;
            sqlx::query("insert into stage_summaries (group_id, stage, text, author_id) values ($1,$2,$3,$4)")
                .bind(turn.group)
                .bind(&stage)
                .bind(arg(action, "summary"))
                .bind(turn.me.id)
                .execute(conn)
                .await?;
            applied.stop = Some(format!("组长认为「{}」阶段可以结束了，纪要已存档；要不要进入下一阶段由主席决定", stage_label(&stage)));
        }
        "request_walkthrough" => match walkthrough::create(conn, turn.group, &action.args, &turn.host, turn.has_accounts).await? {
            Ok(created) => {
                applied.status = "pending";
                applied.walk = Some(created);
            }
            Err(walkthrough::Refused::Bad(why)) => return Ok(Err(why)),
            Err(walkthrough::Refused::Stop(why)) => {
                applied.status = "failed";
                applied.stop = Some(why);
                applied.mention = turn.members.iter().filter(|m| m.post == "chair").map(|m| m.id).collect();
            }
        },
        other => return Ok(Err(format!("动作「{other}」现在没有开放"))),
    }
    Ok(Ok(applied))
}
