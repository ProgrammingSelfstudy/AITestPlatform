//! 模块详情页的数据：UI 图（可增删）、用例 CSV（导出、导入）、各用例最近一次的录屏。
//!
//! - 数据大家都能看；增删图、导入用例要先登录（有密码的名字）并带审核口令（路由层 `authorize_write`）。
//! - CSV 导入先把整个文件校验一遍，任何一行不合格整个文件都不写，并说明是第几行；通过后在一个事务里写入。
//! - 用例里出现明文密码一律拒绝（规则 2），错误里不回显值。

use axum::http::header;
use axum::response::IntoResponse;

use protocol::Target;

use super::*;

// ---------------------------------------------------------------- 公共

fn module_uuid(id: &str) -> Result<Uuid, ApiError> {
    id.parse().map_err(|_| (StatusCode::NOT_FOUND, "没有这个模块".to_string()))
}

async fn require_module(pool: &PgPool, id: Uuid) -> Result<String, ApiError> {
    sqlx::query_scalar("select name from modules where id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| internal("查询模块失败", e))?
        .ok_or((StatusCode::NOT_FOUND, "没有这个模块".to_string()))
}

/// 写操作的发起人：必须是已登录的名字。
async fn writer(state: &ApiState, headers: &HeaderMap) -> Result<Uuid, ApiError> {
    match users::browser_user(state.app.pool(), headers).await.map_err(|e| internal("校验用户失败", e))? {
        BrowserUser::Identified(user) => Ok(user),
        BrowserUser::LoginRequired => Err((StatusCode::UNAUTHORIZED, users::NEED_LOGIN_MESSAGE.into())),
        _ => Err((StatusCode::FORBIDDEN, users::NEED_NAME_MESSAGE.into())),
    }
}

fn bad(message: impl Into<String>) -> ApiError {
    (StatusCode::BAD_REQUEST, message.into())
}

// ---------------------------------------------------------------- 项目设置

#[derive(Debug, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectSettings {
    /// 默认的 web 测试链接；空 = 没配
    #[serde(default)]
    web_url: Option<String>,
}

pub(crate) async fn api_project_settings(State(state): State<ApiState>, Path(project): Path<String>) -> Result<Json<ProjectSettings>, ApiError> {
    let web_url: Option<Option<String>> = sqlx::query_scalar("select web_url from projects where name = $1")
        .bind(&project)
        .fetch_optional(state.app.pool())
        .await
        .map_err(|e| internal("查询项目设置失败", e))?;
    let web_url = web_url.ok_or((StatusCode::NOT_FOUND, "没有这个项目".to_string()))?;
    Ok(Json(ProjectSettings { web_url }))
}

pub(crate) async fn api_save_project_settings(
    State(state): State<ApiState>,
    Path(project): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ProjectSettings>, JsonRejection>,
) -> Result<Json<ProjectSettings>, ApiError> {
    let Json(input) = body.map_err(|_| bad("项目设置格式无效"))?;
    let web_url = input.web_url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
    if web_url.as_deref().is_some_and(|u| !crate::cases::web_url_ok(u)) {
        return Err(bad("测试链接要是 http:// 或 https:// 开头的网址，且不能带账号密码（值未显示）"));
    }
    writer(&state, &headers).await?;
    let done = sqlx::query("update projects set web_url = $2 where name = $1")
        .bind(&project)
        .bind(&web_url)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("保存项目设置失败", e))?;
    if done.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "没有这个项目".into()));
    }
    Ok(Json(ProjectSettings { web_url }))
}

// ---------------------------------------------------------------- UI 图

#[derive(Serialize)]
pub(crate) struct ShotMeta {
    id: Uuid,
    name: String,
    content_type: String,
    size: i64,
    created_at: DateTime<Utc>,
    created_by: Option<String>,
}

pub(crate) async fn api_list_screenshots(State(state): State<ApiState>, Path(id): Path<String>) -> Result<Json<Vec<ShotMeta>>, ApiError> {
    let module = module_uuid(&id)?;
    let pool = state.app.pool();
    require_module(pool, module).await?;
    let rows = sqlx::query(
        "select s.id, s.name, s.content_type, length(s.bytes)::bigint as size, s.created_at, u.name as created_by
         from module_screenshots s left join users u on u.id = s.created_by
         where s.module_id = $1 order by s.created_at, s.id",
    )
    .bind(module)
    .fetch_all(pool)
    .await
    .map_err(|e| internal("查询 UI 图失败", e))?;
    Ok(Json(
        rows.iter()
            .map(|r| ShotMeta {
                id: r.get("id"),
                name: r.get("name"),
                content_type: r.get("content_type"),
                size: r.get("size"),
                created_at: r.get("created_at"),
                created_by: r.get("created_by"),
            })
            .collect(),
    ))
}

pub(crate) async fn api_get_screenshot(State(state): State<ApiState>, Path((id, sid)): Path<(String, String)>) -> Result<impl IntoResponse, ApiError> {
    let module = module_uuid(&id)?;
    let sid: Uuid = sid.parse().map_err(|_| (StatusCode::NOT_FOUND, "没有这张图".to_string()))?;
    let row = sqlx::query("select content_type, bytes from module_screenshots where id = $1 and module_id = $2")
        .bind(sid)
        .bind(module)
        .fetch_optional(state.app.pool())
        .await
        .map_err(|e| internal("读取 UI 图失败", e))?
        .ok_or((StatusCode::NOT_FOUND, "没有这张图".to_string()))?;
    let content_type: String = row.get("content_type");
    let bytes: Vec<u8> = row.get("bytes");
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, max-age=300".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        bytes,
    ))
}

#[derive(Deserialize)]
pub(crate) struct NamedShot {
    #[serde(default)]
    name: String,
    data_b64: String,
}

#[derive(Deserialize)]
pub(crate) struct AddShots {
    screenshots: Vec<NamedShot>,
}

fn shot_name(raw: &str, index: usize) -> String {
    let name: String = raw.trim().chars().filter(|c| !c.is_control()).take(120).collect();
    if name.is_empty() { format!("截图 {}", index + 1) } else { name }
}

/// 给模块加图：一次最多 100 张，单张 ≤ 3MB、只收 PNG / JPEG；模块里合计最多 100 张、100MB；同一张图（内容相同）不会存两份。
pub(crate) async fn api_add_screenshots(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<AddShots>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let module = module_uuid(&id)?;
    let Json(input) = body.map_err(|_| bad("请求格式无效，或内容太大（图片合计不要超过 100MB）"))?;
    if input.screenshots.is_empty() {
        return Err(bad("请选择要上传的图片"));
    }
    if input.screenshots.len() > MAX_SHOTS {
        return Err(bad(format!("一次最多上传 {MAX_SHOTS} 张")));
    }
    let user = writer(&state, &headers).await?;
    let mut shots = Vec::new();
    for (i, s) in input.screenshots.iter().enumerate() {
        let shot = decode_shot(i, &ShotInput { data_b64: s.data_b64.clone() }).map_err(|e| api_error(e, "校验图片失败"))?;
        let sha = hex::encode(Sha256::digest(&shot.bytes));
        shots.push((shot_name(&s.name, i), shot, sha));
    }
    let pool = state.app.pool();
    let mut tx = pool.begin().await.map_err(|e| internal("上传 UI 图失败", e))?;
    // 锁住模块这一行：两个人同时上传时，张数和总大小的检查才不会各算各的
    let exists: Option<Uuid> = sqlx::query_scalar("select id from modules where id = $1 for update")
        .bind(module)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| internal("上传 UI 图失败", e))?;
    if exists.is_none() {
        return Err((StatusCode::NOT_FOUND, "没有这个模块".to_string()));
    }
    let (count, total): (i64, i64) = sqlx::query_as("select count(*), coalesce(sum(length(bytes)), 0)::bigint from module_screenshots where module_id = $1")
        .bind(module)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| internal("上传 UI 图失败", e))?;
    let existing: Vec<String> = sqlx::query_scalar("select sha256 from module_screenshots where module_id = $1")
        .bind(module)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| internal("上传 UI 图失败", e))?;
    let mut seen: std::collections::HashSet<String> = existing.into_iter().collect();
    let mut fresh = Vec::new();
    let mut duplicates = 0usize;
    for item in shots {
        if seen.insert(item.2.clone()) { fresh.push(item) } else { duplicates += 1 }
    }
    let new_bytes: usize = fresh.iter().map(|(_, s, _)| s.bytes.len()).sum();
    if count as usize + fresh.len() > MAX_SHOTS {
        return Err(bad(format!("这个模块最多 {MAX_SHOTS} 张 UI 图，现在已有 {count} 张，请先删掉一些再传")));
    }
    if total as usize + new_bytes > MAX_TOTAL_SHOT_BYTES {
        return Err(bad(format!("这个模块的 UI 图合计不能超过 {} MB，请先删掉一些或裁小一点", MAX_TOTAL_SHOT_BYTES / 1024 / 1024)));
    }
    for (name, shot, sha) in &fresh {
        // created_at 用 clock_timestamp()：同一个事务里 now() 都一样，列表顺序就不稳定了
        sqlx::query("insert into module_screenshots (module_id, name, content_type, bytes, sha256, created_by, created_at) values ($1,$2,$3,$4,$5,$6,clock_timestamp())")
            .bind(module)
            .bind(name)
            .bind(shot.content_type)
            .bind(&shot.bytes)
            .bind(sha)
            .bind(user)
            .execute(&mut *tx)
            .await
            .map_err(|e| internal("上传 UI 图失败", e))?;
    }
    tx.commit().await.map_err(|e| internal("上传 UI 图失败", e))?;
    Ok(Json(serde_json::json!({ "added": fresh.len(), "duplicates": duplicates })))
}

pub(crate) async fn api_delete_screenshot(
    State(state): State<ApiState>,
    Path((id, sid)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let module = module_uuid(&id)?;
    let sid: Uuid = sid.parse().map_err(|_| (StatusCode::NOT_FOUND, "没有这张图".to_string()))?;
    writer(&state, &headers).await?;
    let done = sqlx::query("delete from module_screenshots where id = $1 and module_id = $2")
        .bind(sid)
        .bind(module)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("删除 UI 图失败", e))?;
    if done.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "没有这张图".to_string()));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------- CSV

pub(crate) const CSV_HEADER: [&str; 10] = ["编号", "标题", "端", "网页入口", "级别", "前置条件", "步骤", "预期", "复核状态", "最近结果"];
const MAX_IMPORT_ROWS: usize = 500;
const MAX_IMPORT_BYTES: usize = 1024 * 1024;

/// 「端」单元格 / 请求里的端写法拆成一个个词
fn words(cell: &str) -> Vec<String> {
    cell.split(['、', ',', '，', '/', ';', '；', '\n']).map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect()
}

/// 解析端和网页入口。`entry` 可以是 `in_app` / `App 内`、`url` / `链接`，或直接写网址（以 `/` 开头是路径）。
/// 选了链接入口而网址留空时，表示用项目 / 任务的测试链接。
fn parse_ends(raw_targets: &[String], entry: &str, url: &str, problems: &mut Vec<String>) -> (Vec<Target>, Option<&'static str>, Option<String>) {
    let mut targets = vec![];
    for word in raw_targets.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
        match Target::parse(word) {
            Some((t, _)) => targets.push(t),
            None => problems.push(format!("端只能是 安卓 App、iOS App、安卓网页、iOS 网页（不认识「{}」）", word.chars().take(20).collect::<String>())),
        }
    }
    targets.sort();
    targets.dedup();
    if targets.is_empty() {
        targets.push(Target::AndroidApp);
    }
    if !targets.iter().any(|t| t.is_web()) {
        return (targets, None, None);
    }
    let compact: String = entry.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    let (kind, mut link) = match compact.as_str() {
        "" => (protocol::targets::implied_entry(raw_targets), url.trim().to_string()),
        "in_app" | "app内" => (Some(protocol::targets::WEB_IN_APP), String::new()),
        "url" | "链接" => (Some(protocol::targets::WEB_URL), url.trim().to_string()),
        _ => (Some(protocol::targets::WEB_URL), entry.trim().to_string()),
    };
    let kind = kind.or((!link.is_empty()).then_some(protocol::targets::WEB_URL));
    if kind.is_none() {
        problems.push("勾了网页端要写网页入口：App 内，或链接（网址 / 以 / 开头的路径 / 只写「链接」用项目测试链接）".into());
    }
    if kind != Some(protocol::targets::WEB_URL) {
        link.clear();
    }
    if !link.is_empty() && !crate::cases::web_ref_ok(&link) {
        problems.push("网页地址要是 http(s) 网址（不能带账号密码）或以 / 开头的路径（值未显示）".into());
    }
    (targets, kind, Some(link).filter(|l| !l.is_empty()))
}

fn review_text(status: &str) -> &'static str {
    match status {
        "draft" => "草稿",
        "reviewed_ok" => "评审通过",
        "needs_human" => "待人工确认",
        "approved" => "已批准",
        "rejected" => "已拒绝",
        _ => "未知",
    }
}

fn result_text(final_result: Option<&str>, blocked_reason: Option<&str>, has_run: bool) -> String {
    if blocked_reason == Some("skipped") {
        return "已跳过".into();
    }
    match (final_result, has_run) {
        (Some("passed"), _) => "通过".into(),
        (Some("failed"), _) => "失败".into(),
        (Some("uncertain"), _) => "待人工确认".into(),
        (Some("blocked"), _) => "受阻".into(),
        (Some(other), _) => other.to_string(),
        (None, true) => "进行中".into(),
        (None, false) => "未执行".into(),
    }
}

/// CSV 一个单元格：含逗号、引号、换行就加引号；以 = + @ 开头的前面补一个 '，免得 Excel 当公式执行。
fn csv_cell(value: &str) -> String {
    let guarded = if value.starts_with(['=', '+', '@', '\t', '\r']) { format!("'{value}") } else { value.to_string() };
    if guarded.contains([',', '"', '\n', '\r']) { format!("\"{}\"", guarded.replace('"', "\"\"")) } else { guarded }
}

pub(crate) fn csv_line(fields: &[String]) -> String {
    fields.iter().map(|f| csv_cell(f)).collect::<Vec<_>>().join(",")
}

/// 解析 CSV（RFC 4180：引号、`""` 转义、单元格里可以有换行；兼容 BOM 和 `\r\n`）。空行跳过。
pub(crate) fn parse_csv(text: &str) -> Result<Vec<Vec<String>>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let (mut row, mut cell, mut in_quotes, mut was_quoted) = (Vec::<String>::new(), String::new(), false, false);
    let mut chars = text.chars().peekable();
    let mut line = 1usize;
    let finish_row = |row: &mut Vec<String>, cell: &mut String, rows: &mut Vec<Vec<String>>, was_quoted: &mut bool| {
        row.push(std::mem::take(cell));
        *was_quoted = false;
        let blank = row.iter().all(|c| c.trim().is_empty());
        let done = std::mem::take(row);
        if !blank {
            rows.push(done);
        }
    };
    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    cell.push('"');
                    chars.next();
                }
                '"' => in_quotes = false,
                '\n' => {
                    line += 1;
                    cell.push('\n');
                }
                _ => cell.push(c),
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() && !was_quoted => {
                in_quotes = true;
                was_quoted = true;
            }
            ',' => {
                row.push(std::mem::take(&mut cell));
                was_quoted = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                line += 1;
                finish_row(&mut row, &mut cell, &mut rows, &mut was_quoted);
            }
            '\n' => {
                line += 1;
                finish_row(&mut row, &mut cell, &mut rows, &mut was_quoted);
            }
            _ => cell.push(c),
        }
    }
    if in_quotes {
        return Err(format!("第 {line} 行附近有一个引号没有闭合"));
    }
    if !cell.is_empty() || !row.is_empty() {
        finish_row(&mut row, &mut cell, &mut rows, &mut was_quoted);
    }
    Ok(rows)
}

/// 导出时补的防公式单引号，导入时去掉。
fn unguard(cell: &str) -> &str {
    match cell.strip_prefix('\'') {
        Some(rest) if rest.starts_with(['=', '+', '@', '\t', '\r']) => rest,
        _ => cell,
    }
}

fn lines_of(cell: &str) -> Vec<String> {
    unguard(cell).replace("\r\n", "\n").replace('\r', "\n").split('\n').map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

#[derive(Debug)]
pub(crate) struct CsvCase {
    pub code: String,
    pub title: String,
    pub targets: Vec<Target>,
    pub web_entry: Option<&'static str>,
    pub web_url: Option<String>,
    pub level: String,
    pub preconditions: Vec<String>,
    pub steps: Vec<String>,
    pub expected: Vec<String>,
}

/// 校验单条用例的全部字段（CSV 导入和单条在线新增/编辑共用同一套规则，保证口径完全一致）。
pub(crate) fn validate_case_fields(
    raw_code: &str,
    raw_title: &str,
    raw_targets: &[String],
    raw_entry: &str,
    raw_url: &str,
    raw_level: &str,
    raw_preconditions: &[String],
    raw_steps: &[String],
    raw_expected: &[String],
) -> Result<CsvCase, Vec<String>> {
    let code = raw_code.trim().to_string();
    let title = raw_title.trim().to_string();
    let mut problems = Vec::new();
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) || code.len() > 40 {
        problems.push("编号只能用字母、数字、- _ .，不超过 40 位，且不能为空".to_string());
    }
    if title.is_empty() || title.chars().count() > 200 {
        problems.push("标题不能为空，也不超过 200 个字".into());
    }
    let (targets, web_entry, web_url) = parse_ends(raw_targets, raw_entry, raw_url, &mut problems);
    let level = raw_level.trim().to_string();
    if level.chars().count() > 40 {
        problems.push("级别不超过 40 个字".into());
    }
    let clean = |items: &[String]| -> Vec<String> { items.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect() };
    let (preconditions, steps, expected) = (clean(raw_preconditions), clean(raw_steps), clean(raw_expected));
    if steps.is_empty() {
        problems.push("步骤不能为空（一行一步，单元格里换行）".into());
    }
    if expected.is_empty() {
        problems.push("预期不能为空（一行一条，评审员要逐条判定）".into());
    }
    // 规则 2：明文密码一律拒绝，错误里不回显值
    let all = [title.as_str(), web_url.as_deref().unwrap_or(""), &preconditions.join("\n"), &steps.join("\n"), &expected.join("\n")].join("\n");
    if plain_password_line(&all).is_some() {
        problems.push("里面有明文密码：账号密码只能写成 {{account.xxx}} 占位符（值未显示）".into());
    }
    if problems.is_empty() {
        Ok(CsvCase { code, title, targets, web_entry, web_url, level, preconditions, steps, expected })
    } else {
        Err(problems)
    }
}

/// 把 CSV 文本整个校验成用例；任何一行不合格就返回全部问题（带行号），一条都不导入。
pub(crate) fn parse_cases(text: &str) -> Result<Vec<CsvCase>, Vec<String>> {
    let rows = parse_csv(text).map_err(|e| vec![e])?;
    let mut rows = rows.into_iter();
    let Some(header) = rows.next() else { return Err(vec!["文件是空的：第一行要是表头（编号、标题、端、网页入口、级别、前置条件、步骤、预期）".into()]) };
    let column = |name: &str| header.iter().position(|h| h.trim() == name);
    let missing: Vec<&str> = ["编号", "标题", "步骤", "预期"].into_iter().filter(|n| column(n).is_none()).collect();
    if !missing.is_empty() {
        return Err(vec![format!("表头缺少这些列：{}。可以先「导出 CSV」拿到模板", missing.join("、"))]);
    }
    // 「运行环境」是以前的列名，照常认
    let (c_code, c_title, c_env, c_entry, c_level, c_pre, c_steps, c_exp) =
        (column("编号"), column("标题"), column("端").or_else(|| column("运行环境")), column("网页入口"), column("级别"), column("前置条件"), column("步骤"), column("预期"));
    fn get(row: &[String], col: Option<usize>) -> &str {
        col.and_then(|i| row.get(i)).map(|s| s.as_str()).unwrap_or("")
    }
    let body: Vec<Vec<String>> = rows.collect();
    if body.is_empty() {
        return Err(vec!["文件里只有表头，没有用例".into()]);
    }
    if body.len() > MAX_IMPORT_ROWS {
        return Err(vec![format!("一次最多导入 {MAX_IMPORT_ROWS} 条用例，这个文件有 {} 条", body.len())]);
    }
    let (mut cases, mut errors) = (Vec::new(), Vec::new());
    let mut seen = std::collections::HashSet::new();
    for (i, row) in body.iter().enumerate() {
        let line = i + 2; // 表头是第 1 行
        let code = get(row, c_code).trim().to_string();
        let title = unguard(get(row, c_title));
        let ends = words(get(row, c_env));
        let entry = unguard(get(row, c_entry));
        let level = unguard(get(row, c_level));
        let (preconditions, steps, expected) = (lines_of(get(row, c_pre)), lines_of(get(row, c_steps)), lines_of(get(row, c_exp)));
        let mut problems = match validate_case_fields(&code, title, &ends, entry, "", level, &preconditions, &steps, &expected) {
            Ok(validated) => {
                if !seen.insert(validated.code.clone()) {
                    vec![format!("编号 {} 在文件里重复了", validated.code)]
                } else {
                    cases.push(validated);
                    Vec::new()
                }
            }
            Err(mut errs) => {
                let code_ok = !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && code.len() <= 40;
                if code_ok && !seen.insert(code.clone()) {
                    errs.insert(0, format!("编号 {code} 在文件里重复了"));
                }
                errs
            }
        };
        if !problems.is_empty() {
            errors.extend(problems.drain(..).map(|p| format!("第 {line} 行：{p}")));
        }
    }
    if errors.is_empty() { Ok(cases) } else { Err(errors) }
}

pub(crate) async fn api_cases_csv(State(state): State<ApiState>, Path(id): Path<String>) -> Result<impl IntoResponse, ApiError> {
    let module = module_uuid(&id)?;
    let pool = state.app.pool();
    require_module(pool, module).await?;
    let rows = sqlx::query(
        "select c.id as case_id, c.code, c.title, c.level, c.platforms, c.web_entry, c.web_url, c.preconditions, c.steps, c.expected, c.review_status
         from test_cases c
         where c.module_id = $1 and c.status != 'archived' order by c.code",
    )
    .bind(module)
    .fetch_all(pool)
    .await
    .map_err(|e| internal("导出用例失败", e))?;
    let per_target = super::latest_runs_by_target(pool, module).await.map_err(|e| internal("导出用例失败", e))?;
    let strings = |v: serde_json::Value| -> Vec<String> { v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default() };
    let mut out = String::from('\u{feff}');
    out.push_str(&csv_line(&CSV_HEADER.iter().map(|s| s.to_string()).collect::<Vec<_>>()));
    out.push_str("\r\n");
    for r in &rows {
        let platforms: Vec<String> = r.get("platforms");
        let expected: Vec<String> = r.get::<serde_json::Value, _>("expected").as_array().map(|a| a.iter().filter_map(|e| e["text"].as_str().map(str::to_owned)).collect()).unwrap_or_default();
        let targets = protocol::targets::targets_of(&platforms);
        let entry = match (r.get::<Option<String>, _>("web_entry").as_deref(), r.get::<Option<String>, _>("web_url")) {
            (_, _) if !targets.iter().any(|t| t.is_web()) => String::new(),
            (Some(protocol::targets::WEB_URL), Some(url)) => url,
            (Some(protocol::targets::WEB_URL), None) => "链接".into(),
            _ => "App 内".into(),
        };
        let runs = per_target.get(&r.get::<Uuid, _>("case_id")).map(Vec::as_slice).unwrap_or(&[]);
        let result_of = |t: Target| {
            let run = runs.iter().find(|x| x.target == t.code()).map(|x| &x.run);
            result_text(run.and_then(|x| x.final_result.as_deref()), run.and_then(|x| x.blocked_reason.as_deref()), run.is_some())
        };
        // 只有一个端时只写结果；多个端分开写
        let results = match targets.as_slice() {
            [only] => result_of(*only),
            many => many.iter().map(|t| format!("{}：{}", t.label(), result_of(*t))).collect::<Vec<_>>().join("；"),
        };
        let line = [
            r.get::<String, _>("code"),
            r.get::<String, _>("title"),
            protocol::targets::labels(&targets),
            entry,
            r.get::<String, _>("level"),
            strings(r.get("preconditions")).join("\n"),
            strings(r.get("steps")).join("\n"),
            expected.join("\n"),
            review_text(&r.get::<String, _>("review_status")).to_string(),
            results,
        ];
        out.push_str(&csv_line(&line));
        out.push_str("\r\n");
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"cases.csv\"".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        out,
    ))
}

#[derive(Deserialize)]
pub(crate) struct ImportCsv {
    csv: String,
}

/// 导入 CSV：整体校验后写进这个模块；已有的编号（本模块的）按内容更新，别的模块的编号不能占用。
/// 导入的用例是人给的，直接是「已批准」；复核状态和最近结果两列只用于导出，导入时忽略。
pub(crate) async fn api_import_cases(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ImportCsv>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let module = module_uuid(&id)?;
    let Json(input) = body.map_err(|_| bad("请求格式无效，或文件太大（不超过 1MB）"))?;
    if input.csv.len() > MAX_IMPORT_BYTES {
        return Err(bad("CSV 文件太大（不超过 1MB）"));
    }
    let cases = parse_cases(&input.csv).map_err(|errors| {
        let shown: Vec<&String> = errors.iter().take(10).collect();
        let more = if errors.len() > shown.len() { format!("（还有 {} 处问题没列出）", errors.len() - shown.len()) } else { String::new() };
        bad(format!("CSV 里有问题，整个文件都没有导入：{}{more}", shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("；")))
    })?;
    writer(&state, &headers).await?;
    let pool = state.app.pool();
    let mut tx = pool.begin().await.map_err(|e| internal("导入用例失败", e))?;
    let project_id: Uuid = sqlx::query_scalar("select project_id from modules where id = $1 for update")
        .bind(module)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| internal("导入用例失败", e))?
        .ok_or((StatusCode::NOT_FOUND, "没有这个模块".to_string()))?;
    let (mut inserted, mut updated, mut unchanged) = (0u32, 0u32, 0u32);
    for c in &cases {
        let existing: Option<(Option<Uuid>, String)> = sqlx::query_as("select module_id, status from test_cases where project_id = $1 and code = $2")
            .bind(project_id)
            .bind(&c.code)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| internal("导入用例失败", e))?;
        if let Some((other, status)) = existing {
            if other != Some(module) {
                return Err(bad(format!("编号 {} 已经被别的模块（或不属于任何模块的老用例）占用了，请换一个编号", c.code)));
            }
            if status == "archived" {
                return Err(bad(format!("编号 {} 已经被归档，请换一个编号再导入", c.code)));
            }
        }
        let expected: Vec<serde_json::Value> = c.expected.iter().enumerate().map(|(i, t)| serde_json::json!({ "idx": i + 1, "text": t })).collect();
        let row = sqlx::query(
            "insert into test_cases (project_id, code, title, level, platforms, preconditions, steps, expected, should_fail, status, module_id, origin, review_status, web_entry, web_url)
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,'active',$10,'imported','approved',$11,$12)
             on conflict (project_id, code) do update set
               title = excluded.title, level = excluded.level, platforms = excluded.platforms,
               preconditions = excluded.preconditions, steps = excluded.steps, expected = excluded.expected,
               should_fail = excluded.should_fail, web_entry = excluded.web_entry, web_url = excluded.web_url, version = test_cases.version + 1, updated_at = now()
             where test_cases.module_id = excluded.module_id
               and (test_cases.title, test_cases.level, test_cases.platforms, test_cases.preconditions, test_cases.steps, test_cases.expected, test_cases.should_fail, test_cases.web_entry, test_cases.web_url)
                   is distinct from
                   (excluded.title, excluded.level, excluded.platforms, excluded.preconditions, excluded.steps, excluded.expected, excluded.should_fail, excluded.web_entry, excluded.web_url)
             returning (xmax = 0) as inserted",
        )
        .bind(project_id)
        .bind(&c.code)
        .bind(&c.title)
        .bind(&c.level)
        .bind(protocol::targets::codes(&c.targets))
        .bind(serde_json::json!(c.preconditions))
        .bind(serde_json::json!(c.steps))
        .bind(serde_json::Value::Array(expected))
        .bind(c.level == crate::cases::NEGATIVE_LEVEL)
        .bind(module)
        .bind(c.web_entry)
        .bind(&c.web_url)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| internal("导入用例失败", e))?;
        match row {
            Some(r) if r.get::<bool, _>("inserted") => inserted += 1,
            Some(_) => updated += 1,
            None => unchanged += 1,
        }
    }
    tx.commit().await.map_err(|e| internal("导入用例失败", e))?;
    Ok(Json(serde_json::json!({ "inserted": inserted, "updated": updated, "unchanged": unchanged })))
}

// ---------------------------------------------------------------- 单条用例在线增删改

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SingleCaseInput {
    code: String,
    title: String,
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    web_entry: Option<String>,
    #[serde(default)]
    web_url: Option<String>,
    #[serde(default)]
    level: String,
    #[serde(default)]
    preconditions: Vec<String>,
    steps: Vec<String>,
    expected: Vec<String>,
    /// 要用哪个用户类型的测试账号（参数配置「用户类型」里的编码）；空 = 不限身份
    #[serde(default)]
    account_identity: Option<String>,
    /// 起始状态：空 = 按账号要求（要账号就由前置准备登录好）；`logged_out` = 登录类用例，从未登录开始
    #[serde(default)]
    start_state: Option<String>,
    /// 公共流程：`login` / `logout` 表示这条用例的已获准脚本给其他用例的前置准备调用；空 = 普通用例
    #[serde(default)]
    shared_flow: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateCaseInput {
    title: String,
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    web_entry: Option<String>,
    #[serde(default)]
    web_url: Option<String>,
    #[serde(default)]
    level: String,
    #[serde(default)]
    preconditions: Vec<String>,
    steps: Vec<String>,
    expected: Vec<String>,
    #[serde(default)]
    account_identity: Option<String>,
    /// 起始状态：空 = 按账号要求（要账号就由前置准备登录好）；`logged_out` = 登录类用例，从未登录开始
    #[serde(default)]
    start_state: Option<String>,
    /// 公共流程：`login` / `logout` 表示这条用例的已获准脚本给其他用例的前置准备调用；空 = 普通用例
    #[serde(default)]
    shared_flow: Option<String>,
}

/// 校验起始状态：空白当作按账号要求，否则只能是 logged_out / logged_in。
fn checked_start_state(raw: &Option<String>) -> Result<Option<String>, ApiError> {
    match raw.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(state @ ("logged_out" | "logged_in")) => Ok(Some(state.to_string())),
        Some(_) => Err(bad("起始状态只能是 logged_out（登录类用例）或 logged_in")),
    }
}

/// 校验公共流程：空白当作普通用例，否则只能是 login / logout。
fn checked_shared_flow(raw: &Option<String>) -> Result<Option<String>, ApiError> {
    match raw.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(flow @ ("login" | "logout")) => Ok(Some(flow.to_string())),
        Some(_) => Err(bad("公共流程只能是 login（登录）或 logout（退出登录）")),
    }
}

/// 同一个项目里每种公共流程只能有一条用例
fn shared_flow_taken(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.constraint() == Some("test_cases_shared_flow_unique"))
}

/// 校验账号身份：空白当作不限；非空必须是参数配置「用户类型」里启用的配置项。
async fn checked_identity(tx: &mut sqlx::PgConnection, raw: &Option<String>) -> Result<Option<String>, ApiError> {
    let Some(identity) = raw.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if !crate::accounts::identity_exists(tx, identity).await.map_err(|e| internal("校验用户类型失败", e))? {
        return Err(bad("用户类型不在参数配置「用户类型」里，请先在参数配置里添加"));
    }
    Ok(Some(identity.to_string()))
}

/// 在模块下在线新增一条用例：人手工录入默认已批准，与 CSV 导入口径一致；同项目内编号唯一。
pub(crate) async fn api_create_case(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<SingleCaseInput>, JsonRejection>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let module = module_uuid(&id)?;
    let Json(input) = body.map_err(|_| bad("用例参数格式无效"))?;
    let case = validate_case_fields(&input.code, &input.title, &input.targets, input.web_entry.as_deref().unwrap_or(""), input.web_url.as_deref().unwrap_or(""), &input.level, &input.preconditions, &input.steps, &input.expected)
        .map_err(|errs| bad(errs.join("；")))?;
    writer(&state, &headers).await?;
    let pool = state.app.pool();
    let mut tx = pool.begin().await.map_err(|e| internal("新增用例失败", e))?;
    let project_id: Uuid = sqlx::query_scalar("select project_id from modules where id = $1 for update")
        .bind(module)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| internal("新增用例失败", e))?
        .ok_or((StatusCode::NOT_FOUND, "没有这个模块".to_string()))?;
    let existing: Option<String> = sqlx::query_scalar("select status from test_cases where project_id = $1 and code = $2")
        .bind(project_id)
        .bind(&case.code)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| internal("新增用例失败", e))?;
    if let Some(status) = existing {
        let msg = if status == "archived" {
            format!("编号 {} 曾经使用过（已归档），请换一个编号", case.code)
        } else {
            format!("编号 {} 已经存在，请换一个编号", case.code)
        };
        return Err((StatusCode::CONFLICT, msg));
    }
    let account_identity = checked_identity(&mut tx, &input.account_identity).await?;
    let start_state = checked_start_state(&input.start_state)?;
    let shared_flow = checked_shared_flow(&input.shared_flow)?;
    let expected: Vec<serde_json::Value> = case.expected.iter().enumerate().map(|(i, t)| serde_json::json!({ "idx": i + 1, "text": t })).collect();
    sqlx::query(
        "insert into test_cases (project_id, code, title, level, platforms, preconditions, steps, expected, should_fail, status, module_id, origin, review_status, account_identity, web_entry, web_url, start_state, shared_flow)
         values ($1,$2,$3,$4,$5,$6,$7,$8,$9,'active',$10,'imported','approved',$11,$12,$13,$14,$15)",
    )
    .bind(project_id)
    .bind(&case.code)
    .bind(&case.title)
    .bind(&case.level)
    .bind(protocol::targets::codes(&case.targets))
    .bind(serde_json::json!(case.preconditions))
    .bind(serde_json::json!(case.steps))
    .bind(serde_json::Value::Array(expected))
    .bind(case.level == crate::cases::NEGATIVE_LEVEL)
    .bind(module)
    .bind(&account_identity)
    .bind(case.web_entry)
    .bind(&case.web_url)
    .bind(&start_state)
    .bind(&shared_flow)
    .execute(&mut *tx)
    .await
    .map_err(|e| if shared_flow_taken(&e) { (StatusCode::CONFLICT, "这个项目里已经有一条用例是这种公共流程，先把那条改回普通用例".to_string()) } else { internal("新增用例失败", e) })?;
    tx.commit().await.map_err(|e| internal("新增用例失败", e))?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "code": case.code }))))
}

/// 在线编辑本模块单条用例：编号不变，内容真变了才把 version + 1（只改公共流程标记不算内容变化）。
pub(crate) async fn api_update_case(
    State(state): State<ApiState>,
    Path((id, code)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<UpdateCaseInput>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let module = module_uuid(&id)?;
    let Json(input) = body.map_err(|_| bad("用例参数格式无效"))?;
    let case = validate_case_fields(&code, &input.title, &input.targets, input.web_entry.as_deref().unwrap_or(""), input.web_url.as_deref().unwrap_or(""), &input.level, &input.preconditions, &input.steps, &input.expected)
        .map_err(|errs| bad(errs.join("；")))?;
    writer(&state, &headers).await?;
    let pool = state.app.pool();
    let mut tx = pool.begin().await.map_err(|e| internal("修改用例失败", e))?;
    let current: Option<(Uuid, i32)> = sqlx::query_as(
        "select id, version from test_cases where module_id = $1 and code = $2 and status != 'archived' for update",
    )
    .bind(module)
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| internal("修改用例失败", e))?;
    let Some((case_id, old_version)) = current else {
        return Err((StatusCode::NOT_FOUND, "这个模块里没有这条用例".to_string()));
    };
    let account_identity = checked_identity(&mut tx, &input.account_identity).await?;
    let start_state = checked_start_state(&input.start_state)?;
    let shared_flow = checked_shared_flow(&input.shared_flow)?;
    let expected: Vec<serde_json::Value> = case.expected.iter().enumerate().map(|(i, t)| serde_json::json!({ "idx": i + 1, "text": t })).collect();
    let new_version: Option<i32> = sqlx::query_scalar(
        "update test_cases set
           title = $2, level = $3, platforms = $4, preconditions = $5, steps = $6, expected = $7, should_fail = $8, account_identity = $9, web_entry = $10, web_url = $11, start_state = $12, shared_flow = $13,
           -- 公共流程标记只是用途，不是用例内容：只改它不升版本，不让已通过的执行和已获准的脚本被当成「用例已变更」
           version = version + case when (title, level, platforms, preconditions, steps, expected, should_fail, account_identity, web_entry, web_url, start_state)
                                         is distinct from ($2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) then 1 else 0 end,
           updated_at = now()
         where id = $1
           and (title, level, platforms, preconditions, steps, expected, should_fail, account_identity, web_entry, web_url, start_state, shared_flow)
               is distinct from ($2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         returning version",
    )
    .bind(case_id)
    .bind(&case.title)
    .bind(&case.level)
    .bind(protocol::targets::codes(&case.targets))
    .bind(serde_json::json!(case.preconditions))
    .bind(serde_json::json!(case.steps))
    .bind(serde_json::Value::Array(expected))
    .bind(case.level == crate::cases::NEGATIVE_LEVEL)
    .bind(&account_identity)
    .bind(case.web_entry)
    .bind(&case.web_url)
    .bind(&start_state)
    .bind(&shared_flow)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| if shared_flow_taken(&e) { (StatusCode::CONFLICT, "这个项目里已经有一条用例是这种公共流程，先把那条改回普通用例".to_string()) } else { internal("修改用例失败", e) })?;
    tx.commit().await.map_err(|e| internal("修改用例失败", e))?;
    Ok(Json(serde_json::json!({
        "updated": new_version.is_some(),
        "version": new_version.unwrap_or(old_version),
    })))
}

/// 删除本模块单条用例：没有历史执行和回归脚本时物理删除；已有历史记录时改为 `archived` 隐藏，保护历史证据和外键完整。
pub(crate) async fn api_delete_case(
    State(state): State<ApiState>,
    Path((id, code)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let module = module_uuid(&id)?;
    writer(&state, &headers).await?;
    let pool = state.app.pool();
    let mut tx = pool.begin().await.map_err(|e| internal("删除用例失败", e))?;
    let case_id: Option<Uuid> = sqlx::query_scalar(
        "select id from test_cases where module_id = $1 and code = $2 and status != 'archived' for update",
    )
    .bind(module)
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| internal("删除用例失败", e))?;
    let Some(case_id) = case_id else {
        return Err((StatusCode::NOT_FOUND, "这个模块里没有这条用例".to_string()));
    };
    let has_history: bool = sqlx::query_scalar(
        "select exists(select 1 from runs where case_id = $1) or exists(select 1 from scripts where case_id = $1)",
    )
    .bind(case_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| internal("删除用例失败", e))?;
    if has_history {
        sqlx::query("update test_cases set status = 'archived', updated_at = now() where id = $1")
            .bind(case_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| internal("归档用例失败", e))?;
    } else {
        sqlx::query("delete from test_cases where id = $1")
            .bind(case_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| internal("删除用例失败", e))?;
    }
    tx.commit().await.map_err(|e| internal("删除用例失败", e))?;
    Ok(Json(serde_json::json!({ "deleted": !has_history, "archived": has_history })))
}

// ---------------------------------------------------------------- 录屏

#[derive(Serialize)]
struct CaseRecording {
    seq: i32,
    url: String,
    duration_ms: Option<i64>,
    start_epoch_ms: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct CaseRecordings {
    code: String,
    title: String,
    run_id: Uuid,
    final_result: Option<String>,
    recordings: Vec<CaseRecording>,
    /// 签名地址的过期时间（Unix 秒），过期了刷新页面重新取
    expires_at: i64,
}

/// 这个模块各用例**最近一次**运行的录屏（签名地址，短期有效）。没跑过的用例不出现。
pub(crate) async fn api_module_recordings(State(state): State<ApiState>, Path(id): Path<String>) -> Result<Json<Vec<CaseRecordings>>, ApiError> {
    let module = module_uuid(&id)?;
    let pool = state.app.pool();
    require_module(pool, module).await?;
    let rows = sqlx::query(
        "select c.code, c.title, r.id as run_id, r.final_result
         from test_cases c
         join lateral (select * from runs x where x.case_id = c.id and x.blocked_reason is distinct from 'skipped' order by x.seq desc limit 1) r on true
         where c.module_id = $1 and c.status != 'archived' order by c.code",
    )
    .bind(module)
    .fetch_all(pool)
    .await
    .map_err(|e| internal("查询录屏失败", e))?;
    let expires_at = Utc::now().timestamp() + crate::evidence_sign::TTL_SECS;
    let mut conn = pool.acquire().await.map_err(|e| internal("查询录屏失败", e))?;
    let mut out = Vec::new();
    for r in &rows {
        let run_id: Uuid = r.get("run_id");
        let recordings = crate::files::recordings(&mut conn, run_id).await.map_err(|e| internal("查询录屏失败", e))?;
        out.push(CaseRecordings {
            code: r.get("code"),
            title: r.get("title"),
            run_id,
            final_result: r.get("final_result"),
            recordings: recordings
                .into_iter()
                .map(|rec| CaseRecording { seq: rec.seq, url: state.evidence_signer.url(run_id, &rec.name, expires_at), duration_ms: rec.duration_ms, start_epoch_ms: rec.start_epoch_ms })
                .collect(),
            expires_at,
        });
    }
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[&[&str]]) -> String {
        rows.iter().map(|r| csv_line(&r.iter().map(|s| s.to_string()).collect::<Vec<_>>())).collect::<Vec<_>>().join("\r\n")
    }

    #[test]
    fn csv_往返_引号逗号换行都不丢() {
        let rows = [vec!["a,b".to_string(), "说\"你好\"".to_string(), "第一行\n第二行".to_string(), "".to_string()]];
        let line = csv_line(&rows[0]);
        assert_eq!(parse_csv(&format!("\u{feff}{line}\r\n")).unwrap(), rows.to_vec());
        // 空行跳过；LF 和 CRLF 都行
        assert_eq!(parse_csv("a,b\n\nc,d\r\n").unwrap().len(), 2);
    }

    #[test]
    fn csv_公式开头加单引号_导入时去掉() {
        assert_eq!(csv_cell("=1+1"), "'=1+1");
        assert_eq!(unguard("'=1+1"), "=1+1");
        assert_eq!(unguard("'普通单引号"), "'普通单引号");
    }

    #[test]
    fn csv_引号没闭合要报错() {
        assert!(parse_csv("a,\"b\nc").unwrap_err().contains("没有闭合"));
    }

    #[test]
    fn 导入整体校验_缺列_重复_非法环境_空步骤_明文密码都带行号() {
        let head: &[&str] = &["编号", "标题", "运行环境", "步骤", "预期"];
        // 缺必需列
        assert!(parse_cases(&text(&[&["编号", "标题"], &["T1", "x"]])).unwrap_err()[0].contains("缺少这些列"));
        // 多种问题一起报，行号从表头算起
        let bad = text(&[
            head,
            &["T1", "好用例", "app", "点一下", "出现页面"],
            &["T1", "编号重复", "app", "点一下", "出现页面"],
            &["T3", "端不认识", "电视", "点一下", "出现页面"],
            &["T4", "没有步骤", "", "", "出现页面"],
            &["T5", "有密码", "", "输入密码：hunter2", "登录成功"],
        ]);
        let errors = parse_cases(&bad).unwrap_err().join("|");
        for want in ["第 3 行：编号 T1 在文件里重复", "第 4 行：端只能是", "第 5 行：步骤不能为空", "第 6 行：里面有明文密码"] {
            assert!(errors.contains(want), "{want} 不在 {errors}");
        }
        assert!(!errors.contains("hunter2"), "错误里不能回显密码");
        // 全部合格：环境留空按 app，一个单元格里换行就是多步
        let ok = text(&[head, &["T1", "好用例", "", "点入口\n点充值", "出现页面\n显示金额"], &["T2", "h5 用例", "h5", "打开链接", "能看到"]]);
        let cases = parse_cases(&ok).unwrap();
        assert_eq!((cases[0].targets.clone(), cases[0].steps.len(), cases[0].expected.len(), cases[1].targets.clone()), (vec![Target::AndroidApp], 2, 2, vec![Target::AndroidWeb]));
    }

    #[test]
    fn 端和网页入口的解析() {
        let ends = |t: &str, entry: &str| {
            let mut problems = vec![];
            let (targets, kind, url) = parse_ends(&words(t), entry, "", &mut problems);
            (protocol::targets::labels(&targets), kind, url, problems.len())
        };
        assert_eq!(ends("", ""), ("安卓 App".into(), None, None, 0));
        assert_eq!(ends("安卓 App、iOS App", "App 内"), ("安卓 App、iOS App".into(), None, None, 0), "没勾网页端，入口忽略");
        assert_eq!(ends("h5", ""), ("安卓网页".into(), Some("in_app"), None, 0));
        assert_eq!(ends("browser", ""), ("安卓网页".into(), Some("url"), None, 0));
        assert_eq!(ends("安卓网页,iOS 网页", "/act/1"), ("安卓网页、iOS 网页".into(), Some("url"), Some("/act/1".into()), 0));
        assert_eq!(ends("安卓网页", "链接"), ("安卓网页".into(), Some("url"), None, 0));
        assert_eq!(ends("安卓网页", "").3, 1, "新写法勾了网页端要写入口");
        assert_eq!(ends("安卓网页", "ftp://x").3, 1);
        assert_eq!(ends("安卓网页", "https://u:p@x.com/").3, 1);
        assert_eq!(ends("电视", "").3, 1);
    }

}
