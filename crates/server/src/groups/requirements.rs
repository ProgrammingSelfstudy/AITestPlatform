//! 需求条目：把需求文档按标题确定性地拆成 `REQ-xx`（不调模型）。
//! 输入包只带编号和标题，正文由成员用 `read_req` 按编号取，需求再多输入也不会跟着无限变长。

use std::collections::{HashMap, HashSet};

use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

/// 单个条目正文上限，超了分成几条
pub const ITEM_CHARS: usize = 3000;
const TITLE_CHARS: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub title: String,
    pub body: String,
}

fn heading(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    ((1..=6).contains(&level) && rest.starts_with(' ')).then(|| rest.trim()).filter(|t| !t.is_empty())
}

/// 按段落凑成不超过上限的几块；单个段落（或单行）本身超长就按字数硬切。
fn chunks(body: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut current = String::new();
    for line in body.lines() {
        let chars: Vec<char> = line.chars().collect();
        for piece in if chars.is_empty() { vec![String::new()] } else { chars.chunks(max).map(|c| c.iter().collect()).collect() } {
            if !current.is_empty() && current.chars().count() + piece.chars().count() + 1 > max {
                out.push(std::mem::take(&mut current));
            }
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(&piece);
        }
    }
    out.push(current);
    out.into_iter().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect()
}

/// 拆文档：一个标题到下一个标题之间是一条；只有标题没有正文的不单独成条（它的子标题各自成条）。
/// 代码块里的 `#` 不算标题。
pub fn split(doc: &str) -> Vec<Section> {
    let mut raw: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut fenced = false;
    for line in doc.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        match heading(line).filter(|_| !fenced) {
            Some(title) => raw.push((title.to_string(), String::new())),
            None => {
                let body = &mut raw.last_mut().expect("至少有一段").1;
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    let mut out = vec![];
    for (title, body) in raw {
        let parts = chunks(&body, ITEM_CHARS);
        let many = parts.len() > 1;
        for (i, part) in parts.into_iter().enumerate() {
            let base = if title.is_empty() { part.lines().next().unwrap_or("正文") } else { &title };
            let mut name: String = base.chars().take(TITLE_CHARS).collect();
            if many {
                name.push_str(&format!("（{}）", i + 1));
            }
            out.push(Section { title: name, body: part });
        }
    }
    out
}

/// 给一版文档建条目（已经建过就什么都不做）。同一个项目串行，编号不会撞。
pub async fn ensure(conn: &mut PgConnection, doc: Uuid) -> Result<(), sqlx::Error> {
    let row = sqlx::query("select project_id, content from project_docs where id = $1").bind(doc).fetch_one(&mut *conn).await?;
    let project: Uuid = row.get("project_id");
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 0))").bind(project).execute(&mut *conn).await?;
    let done: bool = sqlx::query_scalar("select exists(select 1 from requirement_items where doc_id = $1)").bind(doc).fetch_one(&mut *conn).await?;
    if done {
        return Ok(());
    }
    // 旧版本里同一个标题用过的编号（越新的版本越优先）
    let old = sqlx::query("select i.title, i.code from requirement_items i join project_docs d on d.id = i.doc_id where i.project_id = $1 order by d.created_at desc, i.seq")
        .bind(project)
        .fetch_all(&mut *conn)
        .await?;
    let mut by_title: HashMap<String, Vec<String>> = HashMap::new();
    let mut highest = 0u32;
    for r in &old {
        let code: String = r.get("code");
        highest = highest.max(code.trim_start_matches("REQ-").parse().unwrap_or(0));
        let codes = by_title.entry(r.get("title")).or_default();
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    let mut used: HashSet<String> = HashSet::new();
    for (i, s) in split(&row.get::<String, _>("content")).into_iter().enumerate() {
        let code = by_title.get(&s.title).and_then(|codes| codes.iter().find(|c| !used.contains(*c)).cloned()).unwrap_or_else(|| {
            highest += 1;
            format!("REQ-{highest:02}")
        });
        used.insert(code.clone());
        sqlx::query("insert into requirement_items (project_id, doc_id, seq, code, title, body) values ($1,$2,$3,$4,$5,$6)")
            .bind(project)
            .bind(doc)
            .bind(i as i32 + 1)
            .bind(code)
            .bind(s.title)
            .bind(s.body)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// 这个群该看的需求文档（没提交过为空），顺手补建条目（老数据）。
/// 模块群只认本模块最近一次提交用例生成时带的那份，不借别的模块的；总监群（`module` 为空）看项目最新一版。
pub async fn group_doc(pool: &PgPool, project: Uuid, module: Option<Uuid>) -> Result<Option<Uuid>, sqlx::Error> {
    let doc: Option<Uuid> = match module {
        Some(module) => sqlx::query_scalar("select doc_id from casegen_requests where module_id = $1 order by requested_at desc, id limit 1").bind(module).fetch_optional(pool).await?,
        None => sqlx::query_scalar("select id from project_docs where project_id = $1 order by created_at desc, id limit 1").bind(project).fetch_optional(pool).await?,
    };
    if let Some(doc) = doc {
        let mut tx = pool.begin().await?;
        ensure(&mut tx, doc).await?;
        tx.commit().await?;
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 按标题拆_空标题不成条_代码块里的井号不算_超长分条() {
        let long = "长".repeat(ITEM_CHARS + 10);
        let doc = format!("开头说明\n# 总标题\n## 1. 范围\n- 甲\n## 2. 空\n### 2.1 子项\n```\n# 不是标题\n```\n## 3. 长\n{long}\n");
        let s = split(&doc);
        let titles: Vec<&str> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["开头说明", "1. 范围", "2.1 子项", "3. 长（1）", "3. 长（2）"]);
        assert!(s[2].body.contains("# 不是标题"));
        assert!(s.iter().all(|s| s.body.chars().count() <= ITEM_CHARS));
        assert!(split("").is_empty());
    }
}
