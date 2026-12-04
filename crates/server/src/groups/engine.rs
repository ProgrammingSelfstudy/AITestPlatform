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
use super::{LOOKUPS, allowed_actions, post_label, requirements, stage_label, walkthrough};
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

/// 建群人的节点里找一个在线、且这个角色检测通过的。
async fn node_for_role(app: &AppState, creator: Uuid, role: &str) -> Result<Result<Uuid, String>, sqlx::Error> {
    let owned: Vec<Uuid> = sqlx::query_scalar("select id from nodes where owner_user_id = $1 order by id").bind(creator).fetch_all(app.pool()).await?;
    let mut online = false;
    for node in owned {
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
        format!("建群人在线的节点上没有检测通过的角色「{role}」，请到「角色与模型」页检测后再继续")
    } else {
        "建群人没有在线的节点，节点上线后再继续".into()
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
        (Some(role), _) => match node_for_role(app, creator, role).await? {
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
    let turn = GroupTurn { turn_id, group_id: group, member_id: member.id, role_id: String::new(), packet: packet.text, recent: packet.recent };
    match via {
        Via::Node(node, role_id) => {
            if !app.send_to(node, ServerMsg::GroupTurn(GroupTurn { role_id, ..turn })).await {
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
    if let Err(e) = recorded {
        pause(&app, group, "这一轮发言没能存下来").await?;
        return Err(e);
    }
    if done.ok {
        advance(app, group).await?;
    }
    Ok(())
}

async fn record(app: &AppState, group: Uuid, pending: &Pending, done: &GroupTurnDone) -> Result<(), sqlx::Error> {
    let pool = app.pool();
    let members = context::members(pool, group).await?;
    let Some(me) = members.iter().find(|m| m.id == pending.member) else { return Ok(()) };
    let mut conn = pool.acquire().await?;
    let redactor = Redactor::load(app, &mut conn).await.map_err(|(_, why)| sqlx::Error::Protocol(why.into()))?;
    drop(conn);

    if !done.ok {
        let reason = clip(&clean_with(&redactor, &done.error), 500);
        let text = format!("{}没有发言成功：{reason}", me.label());
        sqlx::query("insert into group_messages (group_id, author_kind, author_id, text, is_error) values ($1,'ai',$2,$3,true)").bind(group).bind(me.id).bind(&text).execute(pool).await?;
        return pause(app, group, &text).await;
    }

    let mut text = clip(clean_with(&redactor, done.text.trim()).trim(), MAX_TEXT - 2000);
    if text.is_empty() {
        text = "（没有说话，只提交了动作）".into();
    }
    let mut mentions: Vec<Uuid> = vec![];
    for name in &done.mentions {
        mentions.extend(find_members(&members, name).into_iter().filter(|id| *id != me.id));
    }

    let project: Uuid = sqlx::query_scalar("select project_id from groups where id = $1").bind(group).fetch_one(pool).await?;
    let doc = requirements::latest_doc(pool, project).await?;

    // 走查要看节点在不在线，得在开事务之前查
    let host = if done.actions.iter().any(|a| a.kind == "request_walkthrough") {
        let creator: Uuid = sqlx::query_scalar("select creator_user_id from groups where id = $1").bind(group).fetch_one(pool).await?;
        walkthrough::find_host(app, creator).await?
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
                let id = store_action(&mut tx, &turn, &action, applied.status, "").await?;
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
    tx.commit().await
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
}

impl Applied {
    fn done() -> Self {
        Self { status: "confirmed", mention: vec![], evidence: vec![], blocking: false, stop: None, walk: None }
    }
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
            if let Some(field) = target.strip_prefix("dossier:") {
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
                return Ok(Err("读需求：给的编号在最新需求文档里都不存在".into()));
            }
        }
        "search_chat" => applied.status = "pending",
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
