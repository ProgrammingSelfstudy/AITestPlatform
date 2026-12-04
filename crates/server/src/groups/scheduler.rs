//! 调度器：数据库状态机，不接 Temporal。决定下一个谁说话；每次只有一个 AI 在发言。
//!
//! 优先级：⓪ 上一轮申请查东西、结果还没带给他的成员（同一人不能因此连说超过两轮，之后让被 @ 的人先说） ① 被 @ 还没回的 AI 成员（最早被 @ 的先）② 当前阶段负责的岗位（有新消息才说）。
//! 先于这两条的停止条件：群被停住、发言轮数预算到上限（没设 = 不自动推进）、还有阻塞问题等主席回答。
//! 不自动换节点、不换模型来源、不自动加预算（规则 1、9）。

use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// 这个成员发言
    Speak(Uuid),
    /// 暂时没人该说话（等主席、没有新消息…），原因给人看；有新消息或预算变化后会重新评估
    Wait(String),
    /// 停住（群被暂停、预算到上限），原因给人看
    Stop(String),
}

/// 阶段负责的岗位。
pub fn stage_post(stage: &str) -> &'static str {
    match stage {
        "walkthrough" => "login_tester",
        "review" => "reviewer",
        "execute" => "biz_tester",
        // discover / questions / assign / approve / report 都由组长主持
        _ => "lead",
    }
}

pub async fn next(pool: &PgPool, group: Uuid) -> Result<Decision, sqlx::Error> {
    let g = sqlx::query("select stage, status, pause_reason, budget_turns, used_turns, module_id from groups where id = $1").bind(group).fetch_one(pool).await?;
    let status: String = g.get("status");
    if status != "active" {
        let reason: String = g.get("pause_reason");
        let why = if reason.is_empty() { "群已被停住".to_string() } else { reason };
        return Ok(Decision::Stop(why));
    }
    let (budget, used): (i32, i32) = (g.get("budget_turns"), g.get("used_turns"));
    if budget == 0 {
        return Ok(Decision::Stop("还没设发言轮数预算，不自动推进".into()));
    }
    if used >= budget {
        return Ok(Decision::Stop(format!("发言轮数到上限（{used}/{budget}），需要主席决定是否追加")));
    }
    let blocking: bool = sqlx::query_scalar("select exists(select 1 from group_actions where group_id = $1 and kind = 'ask_chairman' and status = 'pending' and args->>'blocking' = 'true')").bind(group).fetch_one(pool).await?;
    if blocking {
        return Ok(Decision::Wait("有阻塞问题在等主席回答".into()));
    }

    if super::walkthrough::active(&mut *pool.acquire().await?, group).await? {
        return Ok(Decision::Wait("手机走查进行中，结束后继续".into()));
    }

    if super::tasks::generating(&mut *pool.acquire().await?, group).await? {
        return Ok(Decision::Wait("用例生成进行中，结束后继续".into()));
    }

    // ⓪ 申请了查东西的，让他接着把话说完
    let reader: Option<Uuid> = sqlx::query_scalar(
        "select a.member_id from group_actions a join group_members mem on mem.id = a.member_id
         where a.group_id = $1 and a.kind = any($2) and a.status = 'pending' and (mem.node_role_id is not null or mem.server_role_id is not null)
         order by a.created_at, a.id limit 1",
    )
    .bind(group)
    .bind(&super::LOOKUPS[..])
    .fetch_optional(pool)
    .await?;
    // 最近两轮 AI 发言都是他：这次让别人先说，没有别人要说再回到他
    let hogging: bool = match reader {
        Some(id) => {
            let last: Vec<Option<Uuid>> = sqlx::query_scalar("select author_id from group_messages where group_id = $1 and author_kind = 'ai' and not is_error order by created_at desc limit 2").bind(group).fetch_all(pool).await?;
            last.len() == 2 && last.iter().all(|a| *a == Some(id))
        }
        None => false,
    };
    if let Some(id) = reader.filter(|_| !hogging) {
        return Ok(Decision::Speak(id));
    }

    // ① 被 @ 还没回的 AI 成员
    let mentioned: Option<Uuid> = sqlx::query_scalar(
        "select mem.id from group_members mem
         join lateral (
             select min(m.created_at) as t from group_messages m
             where m.group_id = mem.group_id and mem.id = any(m.mentions) and not m.is_error
               and m.created_at > coalesce((select max(coalesce(seen_until, created_at)) from group_messages where group_id = mem.group_id and author_id = mem.id and not is_error), '-infinity'::timestamptz)
         ) x on true
         where mem.group_id = $1 and mem.kind = 'ai' and (mem.node_role_id is not null or mem.server_role_id is not null) and x.t is not null
         order by x.t limit 1",
    )
    .bind(group)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = mentioned.or(reader) {
        return Ok(Decision::Speak(id));
    }

    // ② 当前阶段负责的岗位：有别人的新消息才说，免得自己和自己聊
    let stage: String = g.get("stage");
    // 总监群只有总监主持
    let post = if g.get::<Option<Uuid>, _>("module_id").is_some() { stage_post(&stage) } else { "director" };
    let owner: Option<Uuid> = sqlx::query_scalar("select id from group_members where group_id = $1 and kind = 'ai' and post = $2 and (node_role_id is not null or server_role_id is not null) order by created_at, id limit 1")
        .bind(group)
        .bind(post)
        .fetch_optional(pool)
        .await?;
    let Some(owner) = owner else {
        return Ok(Decision::Wait(format!("阶段「{stage}」的负责岗位没有绑好模型的成员")));
    };
    let fresh: bool = sqlx::query_scalar(
        "select exists(select 1 from group_messages where group_id = $1 and not is_error and author_kind <> 'system' and author_id is distinct from $2
           and created_at > coalesce((select max(coalesce(seen_until, created_at)) from group_messages where group_id = $1 and author_id = $2 and not is_error), '-infinity'::timestamptz))",
    )
    .bind(group)
    .bind(owner)
    .fetch_one(pool)
    .await?;
    Ok(if fresh { Decision::Speak(owner) } else { Decision::Wait("没有新消息，等主席或同事开口".into()) })
}
