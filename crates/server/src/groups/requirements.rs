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
    let row = sqlx::query("select project_id, module_id, content from project_docs where id = $1").bind(doc).fetch_one(&mut *conn).await?;
    let project: Uuid = row.get("project_id");
    let module: Option<Uuid> = row.get("module_id");
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 0))").bind(project).execute(&mut *conn).await?;
    let done: bool = sqlx::query_scalar("select exists(select 1 from requirement_items where doc_id = $1)").bind(doc).fetch_one(&mut *conn).await?;
    if done {
        return Ok(());
    }
    // 编号全项目唯一，接着最大的往下编
    let codes: Vec<String> = sqlx::query_scalar("select code from requirement_items where project_id = $1").bind(project).fetch_all(&mut *conn).await?;
    let mut highest = codes.iter().map(|c| c.trim_start_matches("REQ-").parse().unwrap_or(0)).max().unwrap_or(0u32);
    // 同一模块旧版本里同一个标题用过的编号（越新的版本越优先）；别的模块同名标题（「背景」之类）不沿用
    let old = sqlx::query(
        "select i.title, i.code from requirement_items i join project_docs d on d.id = i.doc_id
         where i.project_id = $1 and d.module_id is not distinct from $2 order by d.created_at desc, i.seq",
    )
    .bind(project)
    .bind(module)
    .fetch_all(&mut *conn)
    .await?;
    let mut by_title: HashMap<String, Vec<String>> = HashMap::new();
    for r in &old {
        let code: String = r.get("code");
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

/// 模块当前的需求文档：最近传给这个模块的一份，或最近一次生成用例时带的一份，取更晚的那个。
pub async fn module_doc(conn: &mut PgConnection, module: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "select doc from (
             select id as doc, created_at as at from project_docs where module_id = $1
             union all
             select doc_id, requested_at from casegen_requests where module_id = $1
         ) x order by at desc limit 1",
    )
    .bind(module)
    .fetch_optional(conn)
    .await
}

/// 这个群该看的需求文档（没提交过为空），顺手补建条目（老数据）。只认本模块的当前文档，不借别的模块的。
pub async fn group_doc(pool: &PgPool, module: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    let doc = module_doc(&mut *pool.acquire().await?, module).await?;
    if let Some(doc) = doc {
        let mut tx = pool.begin().await?;
        ensure(&mut tx, doc).await?;
        tx.commit().await?;
    }
    Ok(doc)
}

/// 这个群能看的需求文档：本模块当前那份（没有就是空）。
pub async fn group_docs(pool: &PgPool, module: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    Ok(group_doc(pool, module).await?.into_iter().collect())
}

/// 一份文档的概况：(模块名, 标题, 摘要, 条目数)。
pub async fn doc_brief(pool: &PgPool, doc: Uuid) -> Result<(String, String, String, i64), sqlx::Error> {
    sqlx::query_as(
        "select coalesce(m.name, '（没归模块）'), d.title, d.summary, (select count(*) from requirement_items i where i.doc_id = d.id)
         from project_docs d left join modules m on m.id = d.module_id where d.id = $1",
    )
    .bind(doc)
    .fetch_one(pool)
    .await
}

/// 按模块名在能看的文档里找一份。
pub async fn doc_by_module(pool: &PgPool, docs: &[Uuid], module: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("select d.id from project_docs d join modules m on m.id = d.module_id where d.id = any($1) and m.name = $2")
        .bind(docs)
        .bind(module.trim())
        .fetch_optional(pool)
        .await
}

/// 搜索命中：(编号, 模块名, 标题)
pub type Hit = (String, String, String);

/// 多关键词（空格分开，最多 5 个）搜条目：每个词都要出现，出现次数多的排前面，最多 30 条。
pub async fn search(pool: &PgPool, docs: &[Uuid], query: &str) -> Result<Vec<Hit>, sqlx::Error> {
    let words: Vec<String> = query.split_whitespace().take(5).map(str::to_lowercase).collect();
    if words.is_empty() {
        return Ok(vec![]);
    }
    sqlx::query_as(
        "select i.code, coalesce(m.name, ''), i.title from requirement_items i join project_docs d on d.id = i.doc_id left join modules m on m.id = d.module_id,
             lateral (select lower(i.title || ' ' || i.body) as t) x
         where i.doc_id = any($1) and (select bool_and(strpos(x.t, w) > 0) from unnest($2::text[]) w)
         order by (select sum((length(x.t) - length(replace(x.t, w, ''))) / length(w)) from unnest($2::text[]) w) desc, m.name, i.seq
         limit 30",
    )
    .bind(docs)
    .bind(&words)
    .fetch_all(pool)
    .await
}

/// 摘要或关键词里含全部关键词的文档：(模块名, 标题)
pub async fn search_docs(pool: &PgPool, docs: &[Uuid], query: &str) -> Result<Vec<(String, String)>, sqlx::Error> {
    let words: Vec<String> = query.split_whitespace().take(5).map(str::to_lowercase).collect();
    if words.is_empty() {
        return Ok(vec![]);
    }
    sqlx::query_as(
        "select coalesce(m.name, ''), d.title from project_docs d left join modules m on m.id = d.module_id
         where d.id = any($1) and (select bool_and(strpos(lower(d.title || ' ' || d.summary || ' ' || array_to_string(d.keywords, ' ')), w) > 0) from unnest($2::text[]) w)
         order by m.name limit 20",
    )
    .bind(docs)
    .bind(&words)
    .fetch_all(pool)
    .await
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

/// 同一模块里这份文档和上一版比：(新增, 改动, 删除) 的编号。没有上一版返回 None。
pub async fn changes(conn: &mut PgConnection, doc: Uuid) -> Result<Option<(Vec<String>, Vec<String>, Vec<String>)>, sqlx::Error> {
    let prev: Option<Uuid> = sqlx::query_scalar(
        "select p.id from project_docs d join project_docs p on p.module_id = d.module_id and p.id <> d.id and p.created_at < d.created_at
         where d.id = $1 order by p.created_at desc limit 1",
    )
    .bind(doc)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(prev) = prev else { return Ok(None) };
    let rows: Vec<(String, String)> = sqlx::query_as(
        "select coalesce(n.code, o.code),
                case when o.code is null then 'added' when n.code is null then 'removed' when n.body <> o.body or n.title <> o.title then 'changed' else 'same' end
         from (select code, title, body from requirement_items where doc_id = $1) n
         full join (select code, title, body from requirement_items where doc_id = $2) o on o.code = n.code
         order by 1",
    )
    .bind(doc)
    .bind(prev)
    .fetch_all(&mut *conn)
    .await?;
    let pick = |kind: &str| rows.iter().filter(|(_, k)| k == kind).map(|(c, _)| c.clone()).collect::<Vec<_>>();
    Ok(Some((pick("added"), pick("changed"), pick("removed"))))
}

/// 改版说明：「改版：新增 REQ-1、改动 REQ-2、删除无；其余 N 条没变，沿用之前的结论」。
pub fn changes_line(changes: &(Vec<String>, Vec<String>, Vec<String>), total: i64) -> String {
    let list = |v: &Vec<String>| if v.is_empty() { "无".to_string() } else { v.join("、") };
    let same = total - changes.0.len() as i64 - changes.1.len() as i64;
    format!("改版：新增 {}；改动 {}；删除 {}；其余 {same} 条没变，沿用之前的结论，只分析新增和改动的", list(&changes.0), list(&changes.1), list(&changes.2))
}
