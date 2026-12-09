//! 群里的提议：生成用例、发起测试。取代原来的「旧版管理员」。
//!
//! - AI（组长）只能**提议**：平台按库里的数据核对（模块在不在、用例是不是已批准的），核对不过就丢掉并说明；
//!   通过的存成 `pending`，在群里和「待你决定」里等建群人（主席）确认。**AI 自己什么也不会做**。
//! - 组长只能提本群模块；新建模块由人在网页上做。
//! - 主席点确认时再核对一遍（防止过期），然后服务端用主席的身份执行：
//!   `run_tests` 在在线节点上用检测通过的执行员和判定员发起测试；
//!   `generate_cases` 要 UI 链接和截图，AI 拿不到，所以确认后只是让页面打开预填好的生成表单。

use protocol::{CheckStatus, RoleModel, RoleSlot};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::AppState;
use crate::runs::{self, NewTask};

/// 一次最多发起这么多条用例。
pub const MAX_CASES: usize = 50;

pub fn is_proposal(kind: &str) -> bool {
    agent::group::PROPOSALS.contains(&kind)
}

/// 给人看的提议说明。
pub fn describe(kind: &str, args: &Value) -> String {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    match kind {
        "generate_cases" => format!("给模块「{}」生成用例", s("module")),
        "run_tests" => {
            let codes: Vec<&str> = args.get("case_codes").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            format!("对模块「{}」的 {} 条用例发起测试：{}", s("module"), codes.len(), codes.join("、"))
        }
        other => other.to_string(),
    }
}

fn name_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// 群所在的项目名和群的模块名。
async fn scope(conn: &mut PgConnection, group: Uuid) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
    let row = sqlx::query("select p.name as project, m.name as module from groups g join projects p on p.id = g.project_id left join modules m on m.id = g.module_id where g.id = $1")
        .bind(group)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(|r| (r.get("project"), r.get("module"))))
}

/// 按库里的数据核对一条提议。`Ok(Ok(args))` 通过（参数可能被改写，比如去掉了不存在或没批准的用例）；`Ok(Err(原因))` 丢掉。
/// AI 说的模块名、用例编号都不能信：必须真的存在，发起测试的用例还必须已批准、可执行。
pub async fn check(conn: &mut PgConnection, group: Uuid, kind: &str, args: &Value) -> Result<Result<Value, String>, sqlx::Error> {
    let Some((project, own)) = scope(conn, group).await? else { return Ok(Err("没有这个群".into())) };
    let module_id = async |conn: &mut PgConnection, name: &str| -> Result<Option<Uuid>, sqlx::Error> {
        sqlx::query_scalar("select m.id from modules m join projects p on p.id = m.project_id where p.name = $1 and m.name = $2").bind(&project).bind(name).fetch_optional(conn).await
    };
    // 模块群只能提本群模块
    let in_scope = |name: &str| match &own {
        Some(own) if own != name => Err(format!("模块群只能提本群模块「{own}」，不能提「{name}」")),
        _ => Ok(()),
    };
    Ok(match kind {
        "generate_cases" => {
            let Some(name) = name_arg(args, "module").and_then(|n| crate::modules::check_module_name(&n).ok()) else { return Ok(Err("生成用例：模块名不合格".into())) };
            if let Err(why) = in_scope(&name) {
                return Ok(Err(why));
            }
            // 模块可以还不存在：生成表单里可以直接新建
            Ok(json!({ "module": name }))
        }
        "run_tests" => {
            let Some(name) = name_arg(args, "module") else { return Ok(Err("发起测试：没有写模块".into())) };
            if let Err(why) = in_scope(&name) {
                return Ok(Err(why));
            }
            let Some(mid) = module_id(conn, &name).await? else { return Ok(Err(format!("发起测试：没有模块「{name}」"))) };
            let wanted: Vec<String> = args.get("case_codes").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).collect()).unwrap_or_default();
            if wanted.len() > MAX_CASES {
                return Ok(Err(format!("发起测试：一次最多 {MAX_CASES} 条用例")));
            }
            let ok: Vec<String> = sqlx::query_scalar("select code from test_cases where module_id = $1 and review_status = 'approved' and status = 'active' and code = any($2) order by code")
                .bind(mid)
                .bind(&wanted)
                .fetch_all(conn)
                .await?;
            if ok.is_empty() {
                return Ok(Err(format!("发起测试：模块「{name}」里没有提到的已批准用例（编号不存在或还没批准）")));
            }
            Ok(json!({ "module": name, "case_codes": ok }))
        }
        other => Err(format!("不认识的提议类型 {other}")),
    })
}

/// 主席确认后执行。返回给人看的结果，以及页面下一步（打开预填的生成表单，或任务编号）。
pub async fn execute(app: &AppState, group: Uuid, kind: &str, args: &Value, user: Uuid) -> Result<(String, Value), String> {
    let pool = app.pool();
    let mut conn = pool.acquire().await.map_err(|e| format!("核对提议失败：{e}"))?;
    // 再核对一遍：这段时间里模块、用例可能变了
    let args = match check(&mut conn, group, kind, args).await.map_err(|e| format!("核对提议失败：{e}"))? {
        Ok(args) => args,
        Err(why) => return Err(format!("提议已经过期，没有执行：{why}")),
    };
    let project = scope(&mut conn, group).await.map_err(|e| format!("核对提议失败：{e}"))?.map(|s| s.0).unwrap_or_default();
    drop(conn);
    match kind {
        "generate_cases" => {
            let module = name_arg(&args, "module").unwrap_or_default();
            Ok((format!("请在表单里补上「{module}」的 UI 链接和区域截图后提交"), json!({ "open_generate": { "module": module } })))
        }
        "run_tests" => {
            let (node, executor, judge) = task_roles(app, pool).await?;
            let codes: Vec<String> = args.get("case_codes").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let task = NewTask { project, node_id: node, case_codes: codes, executor, judge };
            let mut created = runs::create_task_by(pool, &task, &[], Some(user), &runs::TaskOptions::default()).await.map_err(|e| e.to_string())?;
            let no_account = runs::skip_account_runs(pool, created.task_id).await.map_err(|e| e.to_string())?;
            created.skipped.extend(no_account);
            let mut result = format!("已发起测试：{} 条，任务 {}", created.run_ids.len(), &created.task_id.to_string()[..8]);
            if !created.skipped.is_empty() {
                let why: Vec<String> = created.skipped.iter().map(|s| format!("{}：{}", s.code, s.reason)).collect();
                result.push_str(&format!("；跳过 {} 条（{}）", created.skipped.len(), why.join("；")));
            }
            Ok((result, json!({ "task_id": created.task_id })))
        }
        other => Err(format!("不认识的提议类型 {other}")),
    }
}

/// 发起测试用的节点和角色：第一个在线、并且有检测通过的执行员和判定员的节点。来源和模型按角色配置（规则 3），不写死。
async fn task_roles(app: &AppState, pool: &PgPool) -> Result<(Uuid, RoleModel, RoleModel), String> {
    let nodes: Vec<Uuid> = sqlx::query_scalar("select id from nodes order by id").fetch_all(pool).await.map_err(|e| format!("查节点失败：{e}"))?;
    let mut why = "没有在线的节点，没法发起测试".to_string();
    for node in nodes {
        if !app.node_connected(node).await {
            continue;
        }
        let Some(report) = app.roles_report(node) else {
            why = "节点还没有上报角色，请先在「角色与模型」页配置并检测".into();
            continue;
        };
        let pick = |slot: RoleSlot| {
            report
                .roles
                .iter()
                .find(|r| r.config.slot == slot && r.check.status == CheckStatus::Ok && crate::api::source_supported(&r.config))
                .map(|r| RoleModel { source: r.config.source, model: Some(r.config.default.model.clone()), effort: r.config.default.effort.clone() })
        };
        match (pick(RoleSlot::Executor), pick(RoleSlot::Judge)) {
            (Some(executor), Some(judge)) => return Ok((node, executor, judge)),
            _ => why = "节点上没有检测通过、能用来跑测试的执行员和判定员角色，请先在「角色与模型」页配置并检测".into(),
        }
    }
    Err(why)
}
