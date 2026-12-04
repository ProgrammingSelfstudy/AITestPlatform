//! 输入包拼装：每轮发言给模型的是**按优先级裁剪的固定预算包**，不是整段聊天记录。
//!
//! 优先级（从高到低）：岗位卡 → 档案当前版 → @我且没回应的消息（全文）→ 阶段纪要 → 最近 N 条群消息。
//! 超预算时只裁最后一项（最旧的先丢），前几项不裁——这样需求再多、聊得再久，输入也不会无限变长。

use protocol::GroupLine;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{allowed_actions, post_label};

/// 最近消息条数上限
pub const RECENT_N: i64 = 20;
/// 最近消息的总字数预算
pub const RECENT_CHARS: usize = 8000;
/// 单条消息放进包里的字数上限
pub const LINE_CHARS: usize = 2000;
/// 档案当前版放进包里的字数上限
pub const DOSSIER_CHARS: usize = 6000;
/// @我的消息总字数上限（超了截断单条，不丢条数）
pub const MENTION_CHARS: usize = 6000;
/// 带几条最近的阶段纪要
pub const SUMMARIES: i64 = 3;
const SUMMARY_CHARS: usize = 1500;

#[derive(Debug, Clone)]
pub struct Member {
    pub id: Uuid,
    pub kind: String,
    pub user_id: Option<Uuid>,
    pub name: String,
    pub post: String,
    pub duty: String,
    pub superior_id: Option<Uuid>,
    pub node_role_id: Option<String>,
    pub server_role_id: Option<Uuid>,
}

impl Member {
    pub fn label(&self) -> String {
        format!("{}（{}）", self.name, post_label(&self.post))
    }

    /// 绑了模型才能发言
    pub fn bound(&self) -> bool {
        self.kind == "ai" && (self.node_role_id.is_some() || self.server_role_id.is_some())
    }
}

pub async fn members(pool: &PgPool, group: Uuid) -> Result<Vec<Member>, sqlx::Error> {
    let rows = sqlx::query("select id, kind, user_id, name, post, duty, superior_id, node_role_id, server_role_id from group_members where group_id = $1 order by created_at, id")
        .bind(group)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .iter()
        .map(|r| Member {
            id: r.get("id"),
            kind: r.get("kind"),
            user_id: r.get("user_id"),
            name: r.get("name"),
            post: r.get("post"),
            duty: r.get("duty"),
            superior_id: r.get("superior_id"),
            node_role_id: r.get("node_role_id"),
            server_role_id: r.get("server_role_id"),
        })
        .collect())
}

pub struct Packet {
    pub text: String,
    pub recent: Vec<GroupLine>,
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max { text.to_string() } else { format!("{}…（后面已截断）", text.chars().take(max).collect::<String>()) }
}

/// 最近消息按总字数预算裁剪：从最新往回数，放不下就把更旧的整条丢掉（至少留最新一条）。入参按时间从旧到新。
pub fn trim_recent(lines: Vec<GroupLine>, budget: usize) -> Vec<GroupLine> {
    let mut used = 0usize;
    let mut kept: Vec<GroupLine> = vec![];
    for line in lines.into_iter().rev() {
        let cost = line.text.chars().count() + line.author.chars().count();
        if used + cost > budget && !kept.is_empty() {
            break;
        }
        used += cost;
        kept.push(line);
    }
    kept.reverse();
    kept
}

/// 给 `member` 拼这一轮的输入包。
pub async fn build(pool: &PgPool, group: Uuid, member: &Member) -> Result<Packet, sqlx::Error> {
    let g = sqlx::query("select g.stage, g.module_id, (select name from modules where id = g.module_id) as module_name from groups g where g.id = $1")
        .bind(group)
        .fetch_one(pool)
        .await?;
    let stage: String = g.get("stage");
    let module_name: Option<String> = g.get("module_name");
    let all = members(pool, group).await?;
    let name_of = |id: Uuid| all.iter().find(|m| m.id == id).map(Member::label);

    let mut text = String::new();
    // 1. 岗位卡
    text.push_str("【岗位卡】\n");
    text.push_str(&format!("你是：{}\n", member.label()));
    if !member.duty.trim().is_empty() {
        text.push_str(&format!("职责：{}\n", member.duty.trim()));
    }
    text.push_str(&format!("上级：{}\n", member.superior_id.and_then(name_of).unwrap_or_else(|| "主席".into())));
    text.push_str(&format!("群：{}；当前阶段：{}\n", module_name.map(|n| format!("模块「{n}」")).unwrap_or_else(|| "项目总监群".into()), stage));
    text.push_str(&format!("你能用的动作：{}\n\n", allowed_actions(&member.post).join("、")));
    text.push_str("【成员】\n");
    for m in &all {
        text.push_str(&format!("- {}{}\n", m.label(), if m.kind == "human" { "（真人）" } else { "" }));
    }
    text.push('\n');

    // 2. 档案当前版（结论只从这里来，不靠翻聊天）
    let dossier = sqlx::query("select version, content, disputed from dossier_versions where group_id = $1 order by version desc limit 1").bind(group).fetch_optional(pool).await?;
    match dossier {
        Some(d) => {
            let (version, content, disputed): (i32, serde_json::Value, serde_json::Value) = (d.get("version"), d.get("content"), d.get("disputed"));
            text.push_str(&format!("【档案当前版 v{version}】\n{}\n", clip(&serde_json::to_string_pretty(&content).unwrap_or_default(), DOSSIER_CHARS)));
            if disputed.as_object().is_some_and(|o| !o.is_empty()) {
                text.push_str(&format!("有争议的字段：{}\n", disputed.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join("、")));
            }
            text.push('\n');
        }
        None => text.push_str("【档案当前版】\n（还没有档案）\n\n"),
    }

    // 3. @我、还没回应的消息（全文）
    let mentioned = sqlx::query(
        "select m.id, m.author_kind, m.author_id, m.text from group_messages m
         where m.group_id = $1 and $2 = any(m.mentions) and not m.is_error
           and m.created_at > coalesce((select max(coalesce(seen_until, created_at)) from group_messages where group_id = $1 and author_id = $2 and not is_error), '-infinity'::timestamptz)
         order by m.created_at",
    )
    .bind(group)
    .bind(member.id)
    .fetch_all(pool)
    .await?;
    if !mentioned.is_empty() {
        text.push_str("【@你、还没回应的消息】\n");
        let per = (MENTION_CHARS / mentioned.len()).max(300);
        for r in &mentioned {
            let author: Option<Uuid> = r.get("author_id");
            text.push_str(&format!("[{}] {}：{}\n", r.get::<Uuid, _>("id"), author.and_then(name_of).unwrap_or_else(|| "系统".into()), clip(r.get::<String, _>("text").trim(), per)));
        }
        text.push('\n');
    }

    // 4. 阶段纪要（最近几条）
    let summaries = sqlx::query("select stage, text from (select stage, text, created_at from stage_summaries where group_id = $1 order by created_at desc limit $2) s order by created_at").bind(group).bind(SUMMARIES).fetch_all(pool).await?;
    if !summaries.is_empty() {
        text.push_str("【阶段纪要】\n");
        for s in &summaries {
            text.push_str(&format!("- {}：{}\n", s.get::<String, _>("stage"), clip(s.get::<String, _>("text").trim(), SUMMARY_CHARS)));
        }
        text.push('\n');
    }

    // 5. 最近 N 条群消息（预算不够先裁这一项）
    let rows = sqlx::query(
        "select id, author_id, author_kind, text from (select id, author_id, author_kind, text, created_at from group_messages where group_id = $1 and not is_error order by created_at desc limit $2) m order by created_at",
    )
    .bind(group)
    .bind(RECENT_N)
    .fetch_all(pool)
    .await?;
    let lines: Vec<GroupLine> = rows
        .iter()
        .map(|r| {
            let author: Option<Uuid> = r.get("author_id");
            let kind: String = r.get("author_kind");
            let who = author.and_then(name_of).unwrap_or_else(|| if kind == "system" { "系统".into() } else { "（已离开的成员）".into() });
            GroupLine { id: r.get("id"), author: who, text: clip(r.get::<String, _>("text").trim(), LINE_CHARS) }
        })
        .collect();
    Ok(Packet { text, recent: trim_recent(lines, RECENT_CHARS) })
}
