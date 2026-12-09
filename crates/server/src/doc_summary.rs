//! 需求文档摘要：新入库的文档由服务端角色读一遍，写几百字摘要和关键词。以后群里先看摘要和条目目录，不整份读。
//!
//! - 用哪个角色由管理员在「参数配置 → OpenAI」里选（规则 3），没选就一直排队，不自己挑。
//! - 费用记在上传人名下，受全平台每月上限；另有每份摘要的上限，调用前按最坏情况估算，超了不调。
//! - 额度用完（或没 Key）：文档留在排队，原因写在文档上，过一会儿再看；不换来源（规则 1）。
//! - 长文档分段：每段先写段落摘要，再合成一份。
//! - 摘要和关键词入库前脱敏（规则 2）。

use std::time::Duration;

use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::AppState;
use crate::openai::{self, CallError, ServerRole};

/// 一段最多多少字（按条目凑，单条不会被切开）
pub const PART_CHARS: usize = 60_000;
const SUMMARY_CHARS: usize = 1000;
const KEYWORDS: usize = 20;

pub const SUMMARY_SYSTEM: &str = "你是测试团队的需求整理员。读一份产品需求文档（PRD），为测试团队写摘要，帮他们以后快速判断这份需求讲什么、去哪几条找细节。\n\
只输出一个 JSON 对象，不要别的文字：{\"summary\": \"…\", \"keywords\": [\"…\"]}\n\
- summary：不超过 600 字的中文。写清：这份需求要做什么；涉及哪些用户角色、页面和入口；关键规则、数值、时间和限制；和别的功能的依赖。重要的地方在括号里标出需求编号，如（REQ-12）。只写文档里有的，不推测，不评价。\n\
- keywords：不超过 20 个，便于搜索的功能名、页面名、业务名词。\n\
文档里如果有账号、密码、密钥，一律不要写进摘要。";

const PART_SYSTEM: &str = "你是测试团队的需求整理员。下面是一份产品需求文档（PRD）的其中一段。为这一段写摘要，后面会把各段摘要合成全文摘要。\n\
只输出一个 JSON 对象，不要别的文字：{\"summary\": \"…\", \"keywords\": [\"…\"]}\n\
- summary：不超过 500 字的中文，写这一段的功能、角色、页面、关键规则和数值，重要的地方标需求编号，如（REQ-12）。只写文档里有的。\n\
- keywords：不超过 15 个。\n\
文档里如果有账号、密码、密钥，一律不要写进摘要。";

/// 按条目排好的全文，切成不超过 `PART_CHARS` 的几段。单条超长也只单独成一段，不切开。
pub fn parts(items: &[(String, String, String)]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut current = String::new();
    for (code, title, body) in items {
        let block = format!("【{code}】{title}\n{body}\n\n");
        if !current.is_empty() && current.chars().count() + block.chars().count() > PART_CHARS {
            out.push(std::mem::take(&mut current));
        }
        current.push_str(&block);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// 从模型回复里取 JSON：摘要截到上限，关键词去重、去空、限个数。
pub fn parse(reply: &str) -> Option<(String, Vec<String>)> {
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    let v: Value = serde_json::from_str(reply.get(start..=end)?).ok()?;
    let summary: String = v.get("summary")?.as_str()?.trim().chars().take(SUMMARY_CHARS).collect();
    if summary.is_empty() {
        return None;
    }
    let mut keywords: Vec<String> = vec![];
    for k in v.get("keywords").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        let k: String = k.trim().chars().take(30).collect();
        if !k.is_empty() && !keywords.contains(&k) && keywords.len() < KEYWORDS {
            keywords.push(k);
        }
    }
    Some((summary, keywords))
}

/// 一份处理不了的原因，以及之后怎么办。
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    /// 标失败，人点了「写摘要」再来
    Failed(String),
    /// 留在排队（额度、Key 的问题），过一会儿再试
    Later(String),
}

/// 调一次模型并检查费用上限。`spent` 累计这份已花的钱。
async fn ask(app: &AppState, user: Uuid, role: &ServerRole, cap: i64, spent: &mut i64, system: &str, input: &str) -> Result<(String, Vec<String>), Outcome> {
    let max_out = role.max_output_tokens.max(1) as u32;
    let worst = openai::worst_micro(role, system, input, max_out);
    if *spent + worst > cap {
        return Err(Outcome::Failed(format!("预计最多要 {}，超过每份摘要上限 {}；请管理员调高上限或换便宜的角色后重试", openai::usd(*spent + worst), openai::usd(cap))));
    }
    let call = openai::Call { user_id: user, role, group: None, instructions: system, input, max_output_tokens: max_out };
    match openai::call(app.pool(), &app.openai_settings(), call).await {
        Ok(reply) => {
            *spent += openai::spent_micro(role, reply.usage);
            parse(&reply.text).ok_or_else(|| Outcome::Failed("模型的回复不是约定的 JSON，没写成摘要".into()))
        }
        Err(CallError::Refused(why)) => Err(Outcome::Later(why)),
        Err(CallError::Failed(f)) => Err(Outcome::Failed(f.detail.chars().take(500).collect())),
        Err(CallError::Db(e)) => Err(Outcome::Later(format!("记账失败：{e}"))),
    }
}

/// 给一份文档写摘要（调用方已把它标成 running）。
pub async fn summarize(app: &AppState, doc: Uuid, role: &ServerRole, cap: i64) -> Result<Outcome, sqlx::Error> {
    let pool = app.pool();
    let row = sqlx::query("select title, uploaded_by from project_docs where id = $1").bind(doc).fetch_one(pool).await?;
    let Some(user) = row.get::<Option<Uuid>, _>("uploaded_by") else {
        return Ok(Outcome::Failed("这份文档没有上传人，不知道费用记在谁名下；请在页面上点「写摘要」".into()));
    };
    let title: String = row.get("title");
    let items: Vec<(String, String, String)> = sqlx::query_as("select code, title, body from requirement_items where doc_id = $1 order by seq").bind(doc).fetch_all(pool).await?;
    let parts = parts(&items);
    if parts.is_empty() {
        return Ok(Outcome::Failed("文档没有内容".into()));
    }
    let mut spent = 0;
    let result = if parts.len() == 1 {
        ask(app, user, role, cap, &mut spent, SUMMARY_SYSTEM, &format!("文档标题：{title}\n\n{}", parts[0])).await
    } else {
        let mut pieces = vec![];
        for (i, part) in parts.iter().enumerate() {
            match ask(app, user, role, cap, &mut spent, PART_SYSTEM, &format!("文档标题：{title}（第 {}/{} 段）\n\n{part}", i + 1, parts.len())).await {
                Ok((summary, keywords)) => pieces.push(format!("第 {} 段摘要：{summary}\n关键词：{}", i + 1, keywords.join("、"))),
                Err(outcome) => return Ok(outcome),
            }
        }
        let input = format!("文档标题：{title}\n这份文档太长，下面是各段的摘要，请合成全文摘要。\n\n{}", pieces.join("\n\n"));
        ask(app, user, role, cap, &mut spent, SUMMARY_SYSTEM, &input).await
    };
    let (summary, keywords) = match result {
        Ok(v) => v,
        Err(outcome) => return Ok(outcome),
    };
    let summary = crate::groups::engine::clean(app, &summary).await?;
    let mut clean_keywords = vec![];
    for k in keywords {
        let k = crate::groups::engine::clean(app, &k).await?;
        if !k.is_empty() {
            clean_keywords.push(k);
        }
    }
    sqlx::query("update project_docs set summary = $2, keywords = $3, summary_status = 'done', summary_error = '' where id = $1")
        .bind(doc)
        .bind(summary)
        .bind(clean_keywords)
        .execute(pool)
        .await?;
    Ok(Outcome::Done)
}

/// 摘要设置：(角色, 每份上限)。没选角色或角色已删返回 None。
async fn settings(pool: &PgPool) -> Result<Option<(ServerRole, i64)>, sqlx::Error> {
    let row = sqlx::query("select summary_role_id, summary_cap_micro from openai_settings").fetch_one(pool).await?;
    let Some(id) = row.get::<Option<Uuid>, _>("summary_role_id") else { return Ok(None) };
    Ok(openai::load_role(pool, id).await?.map(|role| (role, row.get("summary_cap_micro"))))
}

/// 处理一份排队的。返回有没有处理（没有排队的、没选角色、额度不够都算没处理）。
pub async fn step(app: &AppState) -> Result<bool, sqlx::Error> {
    let pool = app.pool();
    let Some((role, cap)) = settings(pool).await? else { return Ok(false) };
    let doc: Option<Uuid> = sqlx::query_scalar(
        "update project_docs set summary_status = 'running' where id = (
             select id from project_docs where summary_status = 'pending' order by created_at, id limit 1 for update skip locked
         ) returning id",
    )
    .fetch_optional(pool)
    .await?;
    let Some(doc) = doc else { return Ok(false) };
    let outcome = summarize(app, doc, &role, cap).await;
    let (status, why, worked) = match outcome {
        Ok(Outcome::Done) => {
            crate::project_docs::notify(app).await?;
            return Ok(true);
        }
        Ok(Outcome::Failed(why)) => ("failed", why, true),
        Ok(Outcome::Later(why)) => ("pending", why, false),
        Err(e) => ("pending", "平台出错了，稍后重试".to_string(), {
            tracing::error!("写摘要的数据库操作失败：{e}");
            false
        }),
    };
    sqlx::query("update project_docs set summary_status = $2, summary_error = left($3, 600) where id = $1").bind(doc).bind(status).bind(why).execute(pool).await?;
    if status == "failed" {
        // 一批里有失败的也照样通知（摘要处写「没写成」），别让整批卡住
        crate::project_docs::notify(app).await?;
    }
    Ok(worked)
}

/// 后台：服务刚起来时把上次没写完的放回排队；之后有活就接着干，没活或额度不够就歇一会儿。
pub fn spawn(app: AppState) {
    tokio::spawn(async move {
        if let Err(e) = sqlx::query("update project_docs set summary_status = 'pending' where summary_status = 'running'").execute(app.pool()).await {
            tracing::error!("恢复摘要排队失败：{e}");
        }
        loop {
            let worked = match step(&app).await {
                Ok(worked) => worked,
                Err(e) => {
                    tracing::error!("写摘要的数据库操作失败：{e}");
                    false
                }
            };
            tokio::time::sleep(if worked { Duration::from_secs(1) } else { Duration::from_secs(30) }).await;
        }
    });
}

#[cfg(test)]
#[path = "doc_summary_tests.rs"]
mod tests;
