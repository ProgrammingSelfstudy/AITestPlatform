//! 项目的需求文档：每份归一个模块，同一模块再传一份就是新版本。入库时拆成需求条目（不调模型），
//! 摘要由 `doc_summary` 后台写。网页上传走 `ingest`。

use axum::Json;
use axum::extract::{Path, State};
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::api::{ApiState, require_browser_user};
use crate::internal;
use crate::modules::{check_doc, check_module_name};

type ApiError = (StatusCode, String);

/// 文档标题：第一个 Markdown 标题，没有就取第一行；最多 100 字。
pub fn title_of(doc: &str) -> String {
    let heading = doc.lines().find_map(|l| {
        let rest = l.trim_start_matches('#');
        let level = l.len() - rest.len();
        ((1..=6).contains(&level) && rest.starts_with(' ')).then(|| rest.trim()).filter(|t| !t.is_empty())
    });
    heading.or_else(|| doc.lines().map(str::trim).find(|l| !l.is_empty())).unwrap_or("需求文档").chars().take(100).collect()
}

/// 文件名去掉扩展名，当模块名和标题用。
pub fn stem(file_name: &str) -> String {
    let name = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let stem = match name.rsplit_once('.') {
        Some((stem, ext)) if ["md", "markdown", "txt"].contains(&ext.to_ascii_lowercase().as_str()) && !stem.is_empty() => stem,
        _ => name,
    };
    stem.trim().chars().take(80).collect()
}

/// 归到哪个模块。
#[derive(Debug, Clone)]
pub enum Target {
    Module(Uuid),
    /// 按名字找，没有就新建
    Named(String),
}

#[derive(Debug, Serialize)]
pub struct Ingested {
    pub doc_id: Uuid,
    pub module_id: Uuid,
    pub module: String,
    pub title: String,
    pub items: i64,
    /// 内容和本模块已有的某一版完全一样，没有新建
    pub duplicate: bool,
}

/// 入库一份文档。出错返回给人看的原因。
pub async fn ingest(pool: &PgPool, project_id: Uuid, user: Uuid, title: &str, content: &str, target: Target, batch: Option<Uuid>) -> Result<Ingested, String> {
    let doc = check_doc(content).map_err(|e| e.to_string())?;
    let title = match title.trim() {
        "" => title_of(&doc),
        t => t.chars().take(100).collect(),
    };
    let fail = |e: sqlx::Error| {
        tracing::error!("需求文档入库失败：{e}");
        "平台出错了，文档没有入库".to_string()
    };
    let mut tx = pool.begin().await.map_err(fail)?;
    let module_id: Uuid = match target {
        Target::Module(id) => sqlx::query_scalar("select id from modules where id = $1 and project_id = $2").bind(id).bind(project_id).fetch_optional(&mut *tx).await.map_err(fail)?.ok_or("没有这个模块")?,
        Target::Named(name) => {
            let name = check_module_name(&name).map_err(|e| e.to_string())?;
            sqlx::query_scalar("insert into modules (project_id, name) values ($1, $2) on conflict (project_id, name) do update set name = excluded.name returning id")
                .bind(project_id)
                .bind(name)
                .fetch_one(&mut *tx)
                .await
                .map_err(fail)?
        }
    };
    let module: String = sqlx::query_scalar("select name from modules where id = $1").bind(module_id).fetch_one(&mut *tx).await.map_err(fail)?;
    let sha = hex::encode(Sha256::digest(doc.as_bytes()));
    let existing: Option<(Uuid, Option<Uuid>)> = sqlx::query_as("select id, module_id from project_docs where project_id = $1 and sha256 = $2").bind(project_id).bind(&sha).fetch_optional(&mut *tx).await.map_err(fail)?;
    let (doc_id, duplicate) = match existing {
        Some((id, Some(m))) if m == module_id => (id, true),
        Some((_, Some(m))) => {
            let other: String = sqlx::query_scalar("select name from modules where id = $1").bind(m).fetch_one(&mut *tx).await.map_err(fail)?;
            return Err(format!("这份内容已经作为模块「{other}」的需求传过了"));
        }
        // 老数据没归模块：归到这个模块
        Some((id, None)) => {
            sqlx::query("update project_docs set module_id = $2, title = $3 where id = $1").bind(id).bind(module_id).bind(&title).execute(&mut *tx).await.map_err(fail)?;
            (id, false)
        }
        None => {
            let id: Uuid = sqlx::query_scalar(
                "insert into project_docs (project_id, sha256, content, module_id, title, uploaded_by, summary_status, batch_id, created_at)
                 values ($1,$2,$3,$4,$5,$6,'pending',$7,clock_timestamp()) returning id",
            )
            .bind(project_id)
            .bind(&sha)
            .bind(&doc)
            .bind(module_id)
            .bind(&title)
            .bind(user)
            .bind(batch)
            .fetch_one(&mut *tx)
            .await
            .map_err(fail)?;
            (id, false)
        }
    };
    crate::groups::requirements::ensure(&mut tx, doc_id).await.map_err(fail)?;
    let items: i64 = sqlx::query_scalar("select count(*) from requirement_items where doc_id = $1").bind(doc_id).fetch_one(&mut *tx).await.map_err(fail)?;
    tx.commit().await.map_err(fail)?;
    Ok(Ingested { doc_id, module_id, module, title, items, duplicate })
}

async fn project(state: &ApiState, name: &str) -> Result<Uuid, ApiError> {
    sqlx::query_scalar("select id from projects where name = $1")
        .bind(name)
        .fetch_optional(state.app.pool())
        .await
        .map_err(|e| internal("查询项目失败", e))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("没有这个项目：{name}")))
}

/// `GET /api/projects/{project}/docs`：每个模块的当前文档（没有文档的模块也列出来，方便上传时选）。
pub(crate) async fn api_list(State(state): State<ApiState>, Path(name): Path<String>) -> Result<Json<Value>, ApiError> {
    let project_id = project(&state, &name).await?;
    let rows = sqlx::query(
        "select m.id as module_id, m.name as module, d.id, d.title, char_length(d.content) as chars, d.created_at, d.summary, d.keywords,
                d.summary_status, d.summary_error, u.name as uploaded_by,
                (select count(*) from requirement_items i where i.doc_id = d.id) as items,
                (select count(*) from project_docs v where v.module_id = m.id) as versions
         from modules m
         left join lateral (select * from project_docs x where x.module_id = m.id order by x.created_at desc, x.id limit 1) d on true
         left join users u on u.id = d.uploaded_by
         where m.project_id = $1 order by m.name",
    )
    .bind(project_id)
    .fetch_all(state.app.pool())
    .await
    .map_err(|e| internal("查询需求文档失败", e))?;
    let docs: Vec<Value> = rows
        .iter()
        .map(|r| {
            let doc: Option<Uuid> = r.get("id");
            json!({
                "module_id": r.get::<Uuid, _>("module_id"),
                "module": r.get::<String, _>("module"),
                "doc": doc.map(|id| json!({
                    "id": id,
                    "title": r.get::<String, _>("title"),
                    "chars": r.get::<i32, _>("chars"),
                    "items": r.get::<i64, _>("items"),
                    "versions": r.get::<i64, _>("versions"),
                    "created_at": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                    "uploaded_by": r.get::<Option<String>, _>("uploaded_by"),
                    "summary": r.get::<String, _>("summary"),
                    "keywords": r.get::<Vec<String>, _>("keywords"),
                    "summary_status": r.get::<String, _>("summary_status"),
                    "summary_error": r.get::<String, _>("summary_error"),
                })),
            })
        })
        .collect();
    let role: Option<Uuid> = sqlx::query_scalar("select summary_role_id from openai_settings").fetch_one(state.app.pool()).await.map_err(|e| internal("查询摘要设置失败", e))?;
    Ok(Json(json!({ "modules": docs, "summary_role_set": role.is_some() })))
}

#[derive(Deserialize)]
pub(crate) struct UploadBody {
    #[serde(default)]
    title: String,
    content: String,
    #[serde(default)]
    module_id: Option<Uuid>,
    #[serde(default)]
    new_module: Option<String>,
    /// 同一次上传的几份带同一个批次号，摘要写完后合并成一条通知
    #[serde(default)]
    batch_id: Option<Uuid>,
}

/// `POST /api/projects/{project}/docs`：传一份。要登录且设了密码（写摘要花额度，规则 9）。
pub(crate) async fn api_upload(State(state): State<ApiState>, Path(name): Path<String>, headers: HeaderMap, body: Result<Json<UploadBody>, JsonRejection>) -> Result<(StatusCode, Json<Ingested>), ApiError> {
    let Json(body) = body.map_err(|_| (StatusCode::BAD_REQUEST, "请求格式无效，或文档太大".to_string()))?;
    let user = require_browser_user(&state, &headers).await?;
    let project_id = project(&state, &name).await?;
    let target = match (body.module_id, body.new_module) {
        (Some(id), _) => Target::Module(id),
        (None, Some(name)) => Target::Named(name),
        (None, None) => return Err((StatusCode::BAD_REQUEST, "请选择归到哪个模块".into())),
    };
    let done = ingest(state.app.pool(), project_id, user, &body.title, &body.content, target, body.batch_id).await.map_err(|why| (StatusCode::BAD_REQUEST, why))?;
    Ok((if done.duplicate { StatusCode::OK } else { StatusCode::CREATED }, Json(done)))
}

/// `POST /api/projects/{project}/docs/{id}/summarize`：重新排队写摘要（失败了、或想重写）。
pub(crate) async fn api_resummarize(State(state): State<ApiState>, Path((name, id)): Path<(String, Uuid)>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let user = require_browser_user(&state, &headers).await?;
    let project_id = project(&state, &name).await?;
    // 老文档没有上传人：费用记在点按钮的人名下。重写摘要不算新需求，不再通知
    let changed = sqlx::query("update project_docs set summary_status = 'pending', summary_error = '', uploaded_by = coalesce(uploaded_by, $3), notified_at = coalesce(notified_at, clock_timestamp()) where id = $1 and project_id = $2 and summary_status <> 'running'")
        .bind(id)
        .bind(project_id)
        .bind(user)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("更新摘要状态失败", e))?;
    if changed.rows_affected() == 0 {
        return Err((StatusCode::CONFLICT, "没有这份文档，或摘要正在写".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 摘要都写完（成功或失败）的一批新文档，往群里发一次「新需求」通知：各模块已有的群 @ 组长。
/// 被 @ 的 AI 会先接话（回「收到」并安排）。没批次号的单份自成一批。返回发了几条。
pub async fn notify(app: &crate::AppState) -> Result<usize, sqlx::Error> {
    let pool = app.pool();
    // 整批都不在排队、也没通知过的
    let batches: Vec<Uuid> = sqlx::query_scalar(
        "select distinct coalesce(d.batch_id, d.id) from project_docs d
         where d.notified_at is null and d.summary_status in ('done', 'failed') and d.module_id is not null
           and not exists (select 1 from project_docs o where o.batch_id = d.batch_id and o.notified_at is null and o.summary_status in ('pending', 'running'))",
    )
    .fetch_all(pool)
    .await?;
    let mut sent = 0;
    let mut woke: Vec<Uuid> = vec![];
    for batch in batches {
        let mut tx = pool.begin().await?;
        let docs: Vec<(Uuid, Uuid, String, String, String, i64)> = sqlx::query_as(
            "update project_docs d set notified_at = clock_timestamp() from modules m
             where m.id = d.module_id and d.notified_at is null and coalesce(d.batch_id, d.id) = $1 and d.summary_status in ('done', 'failed')
             returning d.id, m.id, m.name, d.title, d.summary, (select count(*) from requirement_items i where i.doc_id = d.id)",
        )
        .bind(batch)
        .fetch_all(&mut *tx)
        .await?;
        if docs.is_empty() {
            continue;
        }
        // 每份和本模块上一版比，改版的只分析变化
        let mut diff: Vec<Option<String>> = vec![];
        for (doc, _, _, _, _, items) in &docs {
            diff.push(crate::groups::requirements::changes(&mut tx, *doc).await?.map(|c| crate::groups::requirements::changes_line(&c, *items)));
        }
        // 各模块已有的群
        for ((_, module, name, title, summary, items), diff) in docs.iter().zip(&diff) {
            let group: Option<Uuid> = sqlx::query_scalar("select id from groups where module_id = $1").bind(module).fetch_optional(&mut *tx).await?;
            if let Some(group) = group {
                let summary = if summary.is_empty() { "（摘要没写成）".to_string() } else { summary.chars().take(300).collect() };
                let diff = diff.as_ref().map(|d| format!("\n{d}")).unwrap_or_default();
                let text = format!("【新需求】模块「{name}」的需求文档更新为《{title}》，共 {items} 条。\n摘要：{summary}{diff}\n请组长确认收到，先做需求分析：@ 需求分析员分头找缺的前置条件和问题，汇总后统一问主席。");
                say(&mut tx, group, "lead", &text).await?;
                sent += 1;
                woke.push(group);
            }
        }
        tx.commit().await?;
    }
    for group in woke {
        if let Err(e) = crate::groups::engine::advance(app.clone(), group).await {
            tracing::error!(%group, "新需求通知后推进失败：{e}");
        }
    }
    Ok(sent)
}

/// 发一条系统消息 @ 某岗位（绑了模型的）；这个岗位没人就不 @，消息照发。
async fn say(conn: &mut sqlx::PgConnection, group: Uuid, post: &str, text: &str) -> Result<(), sqlx::Error> {
    let who: Vec<Uuid> = sqlx::query_scalar("select id from group_members where group_id = $1 and kind = 'ai' and post = $2 and (node_role_id is not null or server_role_id is not null) order by created_at limit 1")
        .bind(group)
        .bind(post)
        .fetch_all(&mut *conn)
        .await?;
    sqlx::query("insert into group_messages (group_id, author_kind, text, mentions) values ($1, 'system', $2, $3)").bind(group).bind(text).bind(&who).execute(&mut *conn).await?;
    Ok(())
}

#[cfg(test)]
#[path = "project_docs_tests.rs"]
mod tests;
