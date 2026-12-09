//! 输入包拼装：每轮发言给模型的是**按优先级裁剪的固定预算包**，不是整段聊天记录。
//!
//! 优先级（从高到低）：岗位卡 → 档案当前版 → @我且没回应的消息（全文）→ 阶段纪要 → 最近 N 条群消息。
//! 超预算时只裁最后一项（最旧的先丢），前几项不裁——这样需求再多、聊得再久，输入也不会无限变长。

use protocol::GroupLine;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{LOOKUPS, allowed_actions, post_label, requirements, stage_label, tasks};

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
/// 需求条目索引的总字数上限
pub const REQ_INDEX_CHARS: usize = 4000;
/// 上一轮要查的内容的总字数上限
pub const LOOKUP_CHARS: usize = 8000;
const SEARCH_HITS: i64 = 10;
/// 任务单带几条
const TASKS: i64 = 10;
/// 本群生成的用例清单的总字数上限
const CASE_LIST_CHARS: usize = 3000;
/// 带几个还没回答的问题
const OPEN_QUESTIONS: i64 = 10;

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

async fn req_index(pool: &PgPool, docs: &[Uuid]) -> Result<String, sqlx::Error> {
    let Some(&doc) = docs.first() else {
        return Ok("【需求条目】\n（本模块没有需求文档。不要拿别的模块的资料代替，群里以前引用过的别的模块内容作废；需要的话请主席在本模块提交需求文档）\n\n".into());
    };
    let (_, title, summary, _) = requirements::doc_brief(pool, doc).await?;
    let mut out = format!("【需求文档】《{title}》\n");
    if !summary.is_empty() {
        out.push_str(&format!("摘要：{summary}\n"));
    }
    out.push_str(&item_index(pool, doc, REQ_INDEX_CHARS, "用 read_req 的 query 按关键词找").await?);
    out.push('\n');
    Ok(out)
}

/// 一份文档的条目目录（编号 标题），超过 `max` 字截断。
async fn item_index(pool: &PgPool, doc: Uuid, max: usize, more: &str) -> Result<String, sqlx::Error> {
    let items = sqlx::query("select code, title from requirement_items where doc_id = $1 order by seq").bind(doc).fetch_all(pool).await?;
    let mut out = String::from("【需求条目（只有标题，正文用 read_req 按编号取）】\n");
    let mut used = 0;
    for (i, r) in items.iter().enumerate() {
        let line = format!("{} {}\n", r.get::<String, _>("code"), r.get::<String, _>("title"));
        used += line.chars().count();
        if used > max {
            out.push_str(&format!("…还有 {} 条没列出，{more}\n", items.len() - i));
            break;
        }
        out.push_str(&line);
    }
    Ok(out)
}

/// 用例搜索最多列几条
const CASE_HITS: i64 = 15;

/// 在全项目没归档的用例里按关键词找（空格分开的词都要出现在标题、前置条件、步骤、账号类型或模块名里），按出现次数排。
pub async fn search_cases(pool: &PgPool, group: Uuid, query: &str) -> Result<Vec<String>, sqlx::Error> {
    let words: Vec<String> = query.split_whitespace().take(5).map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return Ok(vec![]);
    }
    let rows = sqlx::query(
        "select c.code, c.title, c.preconditions, c.account_identity, c.review_status, m.name as module
         from test_cases c join groups g on g.project_id = c.project_id left join modules m on m.id = c.module_id
         cross join lateral (select lower(c.title || ' ' || c.preconditions::text || ' ' || c.steps::text || ' ' || coalesce(c.account_identity, '') || ' ' || coalesce(m.name, '')) as hay) h
         where g.id = $1 and c.status <> 'archived' and (select bool_and(strpos(h.hay, w) > 0) from unnest($2::text[]) w)
         order by (select sum(strpos(lower(c.title), w)) from unnest($2::text[]) w) desc, c.code
         limit $3",
    )
    .bind(group)
    .bind(&words)
    .bind(CASE_HITS)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|c| {
            let pre: Vec<String> = c.get::<serde_json::Value, _>("preconditions").as_array().map(|a| a.iter().filter_map(|x| x.as_str().or_else(|| x.get("text").and_then(|t| t.as_str())).map(String::from)).collect()).unwrap_or_default();
            let identity = c.get::<Option<String>, _>("account_identity").map(|i| format!("；账号类型 {i}")).unwrap_or_default();
            format!(
                "{} [{}] {}（{}{identity}）前置：{}",
                c.get::<String, _>("code"),
                c.get::<Option<String>, _>("module").unwrap_or_else(|| "未归模块".into()),
                c.get::<String, _>("title"),
                c.get::<String, _>("review_status"),
                if pre.is_empty() { "无".into() } else { clip(&pre.join("；"), 120) }
            )
        })
        .collect())
}

/// 这个成员上一轮申请要查的东西，查出来放进包里。总字数固定，平分给每一项。
async fn lookups(pool: &PgPool, group: Uuid, member: Uuid, docs: &[Uuid], name_of: &impl Fn(Uuid) -> Option<String>) -> Result<String, sqlx::Error> {
    let asked = sqlx::query("select kind, args from group_actions where group_id = $1 and member_id = $2 and kind = any($3) and status = 'pending' order by created_at, id")
        .bind(group)
        .bind(member)
        .bind(&LOOKUPS[..])
        .fetch_all(pool)
        .await?;
    // (小标题, 内容)
    let mut found: Vec<(String, String)> = vec![];
    for r in &asked {
        let args: serde_json::Value = r.get("args");
        let str_of = |key: &str| args.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
        if r.get::<String, _>("kind") == "read_req" {
            let codes: Vec<String> = args.get("codes").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).collect()).unwrap_or_default();
            for item in sqlx::query("select code, title, body from requirement_items where doc_id = any($1) and code = any($2) order by code").bind(docs).bind(&codes).fetch_all(pool).await? {
                found.push((format!("{} {}", item.get::<String, _>("code"), item.get::<String, _>("title")), item.get("body")));
            }
            if let Some(module) = str_of("doc") {
                let body = match requirements::doc_by_module(pool, docs, module).await? {
                    Some(doc) => {
                        let (_, title, summary, _) = requirements::doc_brief(pool, doc).await?;
                        let summary = if summary.is_empty() { "（还没有摘要）".into() } else { summary };
                        format!("《{title}》\n摘要：{summary}\n{}", item_index(pool, doc, LOOKUP_CHARS / 2, "用 query 按关键词找").await?)
                    }
                    None => "（本群能看的需求里没有这个模块）".into(),
                };
                found.push((format!("模块「{module}」的需求"), body));
            }
            if let Some(query) = str_of("query") {
                let mut list: Vec<String> = vec![];
                if docs.len() > 1 {
                    for (module, title) in requirements::search_docs(pool, docs, query).await? {
                        list.push(format!("文档 {module}：《{title}》"));
                    }
                }
                for (code, module, title) in requirements::search(pool, docs, query).await? {
                    list.push(if docs.len() > 1 { format!("{code} [{module}] {title}") } else { format!("{code} {title}") });
                }
                found.push((format!("需求里含「{query}」的（每个词都要有）"), if list.is_empty() { "（没有，换个说法或少写几个词再试）".into() } else { list.join("\n") }));
            }
        } else if r.get::<String, _>("kind") == "read_case" {
            let codes: Vec<String> = args.get("codes").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).collect()).unwrap_or_default();
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "select distinct c.code, c.title, c.preconditions, c.steps, c.expected, c.review_status, c.review_note
                 from group_tasks t join casegen_requests r on r.id = t.request_id join test_cases c on {} where t.group_id = $1 and c.code = any($2) order by c.code",
                tasks::CASES_OF_REQUEST
            )))
            .bind(group)
            .bind(&codes)
            .fetch_all(pool)
            .await?;
            for c in rows {
                let texts = |key: &str| -> Vec<String> {
                    c.get::<serde_json::Value, _>(key).as_array().map(|a| a.iter().filter_map(|x| x.as_str().or_else(|| x.get("text").and_then(|t| t.as_str())).map(String::from)).collect()).unwrap_or_default()
                };
                let numbered = |list: Vec<String>| list.iter().enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect::<Vec<_>>().join("\n");
                let body = format!(
                    "状态：{} {}\n前置条件：{}\n步骤：\n{}\n预期：\n{}",
                    c.get::<String, _>("review_status"),
                    c.get::<String, _>("review_note"),
                    texts("preconditions").join("；"),
                    numbered(texts("steps")),
                    numbered(texts("expected"))
                );
                found.push((format!("用例 {} {}", c.get::<String, _>("code"), c.get::<String, _>("title")), body));
            }
            if let Some(query) = str_of("query") {
                let hits = search_cases(pool, group, query).await?;
                found.push((format!("全项目用例里含「{query}」的（每个词都要有）"), if hits.is_empty() { "（没有。平台上没有现成用例能当这个前置步骤，要明确提出来）".into() } else { hits.join("\n") }));
            }
        } else {
            let id = str_of("message_id").and_then(|s| s.parse::<Uuid>().ok());
            let query = str_of("query");
            let hits = sqlx::query(
                "select id, author_id, text from (
                     select id, author_id, text, created_at from group_messages
                     where group_id = $1 and not is_error and (id = $2 or ($3::text is not null and strpos(lower(text), lower($3)) > 0))
                     order by created_at desc limit $4) m order by created_at",
            )
            .bind(group)
            .bind(id)
            .bind(query)
            .bind(SEARCH_HITS)
            .fetch_all(pool)
            .await?;
            let list: Vec<String> = hits
                .iter()
                .map(|h| {
                    let who = h.get::<Option<Uuid>, _>("author_id").and_then(name_of).unwrap_or_else(|| "系统".into());
                    // 按消息号取的给全文，按关键词搜的每条给一段
                    let body: String = h.get("text");
                    format!("[{}] {who}：{}", h.get::<Uuid, _>("id"), if id.is_some() { body } else { clip(&body, 400) })
                })
                .collect();
            let what = query.map(|q| format!("群消息里含「{q}」的")).unwrap_or_else(|| "指定的群消息".into());
            found.push((what, if list.is_empty() { "（没有找到）".into() } else { list.join("\n") }));
        }
    }
    if found.is_empty() {
        return Ok(String::new());
    }
    let per = (LOOKUP_CHARS / found.len()).max(200);
    let mut out = String::from("【你上一轮要查的内容】\n");
    for (title, body) in found {
        if out.chars().count() > LOOKUP_CHARS {
            out.push_str("…内容太多，后面的没带上，请分次查\n");
            break;
        }
        out.push_str(&format!("〔{title}〕\n{}\n", clip(body.trim(), per)));
    }
    out.push('\n');
    Ok(out)
}

/// 给 `member` 拼这一轮的输入包。
pub async fn build(pool: &PgPool, group: Uuid, member: &Member) -> Result<Packet, sqlx::Error> {
    let g = sqlx::query("select g.stage, g.project_id, g.module_id, (select name from modules where id = g.module_id) as module_name from groups g where g.id = $1")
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
    text.push_str(&format!("群：{}；当前阶段：{}\n", format!("模块「{}」", module_name.unwrap_or_default()), stage_label(&stage)));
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

    let identities: Vec<String> = sqlx::query_scalar("select distinct unnest(a.identities) from test_accounts a join groups g on g.project_id = a.project_id where g.id = $1 order by 1").bind(group).fetch_all(pool).await?;
    let identities = if identities.is_empty() { "（没有）".to_string() } else { identities.join("、") };
    if allowed_actions(&member.post).contains(&"request_walkthrough") {
        let w: (i32, i32) = sqlx::query_as("select used_walkthroughs, budget_walkthroughs from groups where id = $1").bind(group).fetch_one(pool).await?;
        text.push_str(&format!("【手机走查】已用 {}/{} 次；账号池里的用户类型：{identities}\n\n", w.0, w.1));
    } else {
        text.push_str(&format!("【账号池里的用户类型】{identities}\n\n"));
    }

    // 任务单：自己没做完的；组长看全群
    let leads = allowed_actions(&member.post).contains(&"assign");
    let list = sqlx::query("select no, kind, title, status, result, assignee from group_tasks where group_id = $1 and ($2 or (assignee = $3 and status in ('open','running'))) order by no desc limit $4")
        .bind(group)
        .bind(leads)
        .bind(member.id)
        .bind(TASKS)
        .fetch_all(pool)
        .await?;
    if !list.is_empty() {
        text.push_str(if leads { "【全群任务单】\n" } else { "【我的任务单】\n" });
        for t in list.iter().rev() {
            let state = match t.get::<String, _>("status").as_str() {
                "open" => "待办",
                "running" => "生成中",
                "done" => "完成",
                _ => "没做成",
            };
            let kind = if t.get::<String, _>("kind") == "cases" { "出用例" } else { "事项" };
            let who = t.get::<Option<Uuid>, _>("assignee").and_then(name_of).unwrap_or_default();
            text.push_str(&format!("#{} {kind}，{who}：{}（{state} {}）\n", t.get::<i32, _>("no"), clip(&t.get::<String, _>("title"), 300), clip(&t.get::<String, _>("result"), 100)));
        }
        text.push('\n');
    }
    if leads {
        let c: (i32, i32) = sqlx::query_as("select used_casegen, budget_casegen from groups where id = $1").bind(group).fetch_one(pool).await?;
        text.push_str(&format!("【出用例次数】已用 {}/{}\n\n", c.0, c.1));
    }
    let cases: Vec<(String, String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select distinct c.code, c.title, c.review_status from group_tasks t join casegen_requests r on r.id = t.request_id join test_cases c on {} where t.group_id = $1 order by c.code",
        tasks::CASES_OF_REQUEST
    )))
    .bind(group)
    .fetch_all(pool)
    .await?;
    if !cases.is_empty() {
        text.push_str("【本群生成的用例（编号 标题 状态；全文用 read_case）】\n");
        let mut used = 0;
        for (i, (code, title, status)) in cases.iter().enumerate() {
            let line = format!("{code} {} {status}\n", clip(title, 60));
            used += line.chars().count();
            if used > CASE_LIST_CHARS {
                text.push_str(&format!("…还有 {} 条没列出\n", cases.len() - i));
                break;
            }
            text.push_str(&line);
        }
        text.push('\n');
    }

    // 还没回答的问题：免得换个说法再问一遍
    let open: Vec<(Option<Uuid>, serde_json::Value)> = sqlx::query_as("select member_id, args from group_actions where group_id = $1 and kind = 'ask_chairman' and status = 'pending' order by created_at desc limit $2")
        .bind(group)
        .bind(OPEN_QUESTIONS)
        .fetch_all(pool)
        .await?;
    if !open.is_empty() {
        text.push_str("【已经问过主席、还没回答的问题（不要换个说法重复问）】\n");
        for (who, args) in open.iter().rev() {
            let question = args.get("question").and_then(|q| q.as_str()).unwrap_or_default();
            text.push_str(&format!("- {}问：{}\n", who.and_then(name_of).unwrap_or_default(), clip(question, 200)));
        }
        text.push('\n');
    }

    // 5. 需求条目索引（只有编号和标题）
    let docs = requirements::group_docs(pool, g.get("module_id")).await?;
    text.push_str(&req_index(pool, &docs).await?);

    // 6. 上一轮要查的内容
    text.push_str(&lookups(pool, group, member.id, &docs, &name_of).await?);

    // 7. 最近 N 条群消息（预算不够先裁这一项）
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
