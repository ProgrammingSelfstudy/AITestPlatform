//! 手机走查：群成员申请 → 在**建群人自己节点**的手机上跑一个 `walkthrough` run → 流程记录发回群里。
//!
//! - 和正式执行走同一条链路（设备护栏、卡住检测、步数上限、账号租约和脱敏），只是没有用例、不经过 Judge。
//! - 次数有单独预算，没设就不能走查；一个群同时只有一个走查，进行中群里不自动推进。
//! - 走查受阻、被取消、或碰到需要人工的页面（含高危拦截）：@主席并停住群，不重试（规则 6、7）。

use protocol::{CaseSpec, CheckStatus, ModelSource, RoleModel, RoleSlot};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::engine::{self, advance};
use crate::AppState;
use crate::reviews::Redactor;

/// 走查的步数和时限（不按用例步数算）
pub const MAX_STEPS: u32 = 60;
pub const TIMEOUT_S: u32 = 1800;
/// 流程记录的字数上限
const RECORD_CHARS: usize = 5000;
const LABELS_PER_STEP: usize = 6;
const NOT_DONE: &str = "('queued','assigned','running','judging','node_lost')";

/// 能跑走查的地方：建群人在线节点上检测通过的执行员。
#[derive(Debug, Clone)]
pub struct Host {
    pub node: Uuid,
    pub executor: RoleModel,
}

pub async fn find_host(app: &AppState) -> Result<Result<Host, String>, sqlx::Error> {
    let nodes: Vec<Uuid> = sqlx::query_scalar("select id from nodes order by id").fetch_all(app.pool()).await?;
    for node in nodes {
        if !app.node_connected(node).await {
            continue;
        }
        let executor = app.roles_report(node).and_then(|r| {
            r.roles.into_iter().find(|r| r.config.slot == RoleSlot::Executor && r.check.status == CheckStatus::Ok && matches!(r.config.source, ModelSource::Agy | ModelSource::OpenAiApi))
        });
        if let Some(r) = executor {
            let executor = RoleModel { source: r.config.source, model: Some(r.config.default.model), effort: r.config.default.effort };
            return Ok(Ok(Host { node, executor }));
        }
    }
    Ok(Err("没有在线且执行员角色检测通过的节点，走查没法跑".into()))
}

/// 群里有没有还没结束的走查。
pub async fn active(conn: &mut PgConnection, group: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select exists(select 1 from walkthroughs w join runs r on r.id = w.run_id where w.group_id = $1 and r.status in {NOT_DONE})")))
        .bind(group)
        .fetch_one(conn)
        .await
}

pub enum Refused {
    /// 这次申请不合格，记原因，群继续
    Bad(String),
    /// 需要主席处理（没预算、没节点），记原因并停住群
    Stop(String),
}

pub struct Created {
    pub run_id: Uuid,
    pub self_login: bool,
    pub goal: String,
}

/// 建一个排队的走查 run 并扣一次预算。参数形状已经查过。
pub async fn create(conn: &mut PgConnection, group: Uuid, args: &Value, host: &Result<Host, String>, has_accounts: bool) -> Result<Result<Created, Refused>, sqlx::Error> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let goal = text("goal").unwrap_or_default().to_string();
    let account = text("account").unwrap_or("setup");
    let identity = text("identity").filter(|_| account != "none").map(str::to_string);
    let open_room = args.get("open_room").and_then(Value::as_bool).unwrap_or(false);
    let g = sqlx::query("select project_id, budget_walkthroughs, used_walkthroughs from groups where id = $1 for update").bind(group).fetch_one(&mut *conn).await?;
    let project: Uuid = g.get("project_id");
    let (budget, used): (i32, i32) = (g.get("budget_walkthroughs"), g.get("used_walkthroughs"));
    if active(conn, group).await? {
        return Ok(Err(Refused::Bad("走查：已经有一个走查在进行".into())));
    }
    if used >= budget {
        return Ok(Err(Refused::Stop(if budget == 0 { "有人申请手机走查，但还没给走查次数预算".into() } else { format!("走查次数到上限（{used}/{budget}），需要主席决定是否追加") })));
    }
    let host = match host {
        Ok(h) => h,
        Err(why) => return Ok(Err(Refused::Stop(why.clone()))),
    };
    if account != "none" {
        if !has_accounts {
            return Ok(Err(Refused::Stop("走查要用测试账号，但平台还没有配置账号池".into())));
        }
        if let Some(id) = &identity {
            let known: bool = sqlx::query_scalar("select exists(select 1 from test_accounts where project_id = $1 and $2 = any(identities))").bind(project).bind(id).fetch_one(&mut *conn).await?;
            if !known {
                return Ok(Err(Refused::Bad(format!("走查：账号池里没有用户类型「{id}」的账号"))));
            }
        }
    }
    let mut preconditions = vec![];
    match account {
        "setup" => {
            preconditions.push("本次分配的测试账号是 {{account.username}}".to_string());
            if open_room {
                // 这句话决定 setup 会先开播（见节点的 needs_own_room）
                preconditions.push("已登录并进入本人房间".to_string());
            }
        }
        "self" => preconditions.push(
            "登录由你自己完成并记录流程：手机上如果已经登录了别的账号先退出；账号和密码只能用占位符 {{account.username}} / {{account.password}} 输入".to_string(),
        ),
        _ => preconditions.push("本次不分配账号，不要登录".to_string()),
    }
    let run_code = Uuid::new_v4().simple().to_string()[..8].to_uppercase();
    let spec = CaseSpec {
        code: format!("WALK-{run_code}"),
        title: format!("走查：{}", goal.chars().take(80).collect::<String>()),
        preconditions,
        steps: vec![goal.clone()],
        expected: vec![],
        data: json!({}),
    };
    let executor = serde_json::to_value(&host.executor).expect("可序列化");
    // 走查不判定；任务表要求有判定员字段，放执行员的配置占位，节点不会用它
    let task: Uuid = sqlx::query_scalar("insert into tasks (project_id, node_id, executor, judge, created_by) values ($1,$2,$3,$3,(select creator_user_id from groups where id = $4)) returning id").bind(project).bind(host.node).bind(executor).bind(group).fetch_one(&mut *conn).await?;
    let run_id: Uuid = sqlx::query_scalar("insert into runs (task_id, kind, case_version, case_spec, node_id, account_identity) values ($1,'walkthrough',0,$2,$3,$4) returning id")
        .bind(task)
        .bind(serde_json::to_value(&spec).expect("可序列化"))
        .bind(host.node)
        .bind(identity)
        .fetch_one(&mut *conn)
        .await?;
    sqlx::query("update groups set used_walkthroughs = used_walkthroughs + 1 where id = $1").bind(group).execute(conn).await?;
    Ok(Ok(Created { run_id, self_login: account == "self", goal }))
}

/// 把已经结束、还没发回群里的走查发回去。节点上报结束后和后台定时都会调，重复调只发一次。
pub async fn report_finished(app: &AppState) -> Result<(), sqlx::Error> {
    let done: Vec<Uuid> = sqlx::query_scalar("select w.run_id from walkthroughs w join runs r on r.id = w.run_id where w.reported_at is null and r.status in ('finished','blocked','cancelled') order by w.created_at")
        .fetch_all(app.pool())
        .await?;
    for run in done {
        if let Some((group, stop)) = report(app, run).await? {
            match stop {
                Some(reason) => engine::pause(app, group, &reason).await?,
                None => {
                    advance(app.clone(), group).await?;
                }
            }
        }
    }
    Ok(())
}

/// 写流程记录。返回群和「要不要停住」。
async fn report(app: &AppState, run: Uuid) -> Result<Option<(Uuid, Option<String>)>, sqlx::Error> {
    let mut tx = app.pool().begin().await?;
    let claimed = sqlx::query("update walkthroughs set reported_at = clock_timestamp() where run_id = $1 and reported_at is null returning group_id, requested_by, action_id, goal")
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(w) = claimed else { return Ok(None) };
    let group: Uuid = w.get("group_id");
    let r = sqlx::query("select status, executor_result, executor_reason, blocked_reason from runs where id = $1").bind(run).fetch_one(&mut *tx).await?;
    let status: String = r.get("status");
    let reason: String = r.get::<Option<String>, _>("executor_reason").unwrap_or_default();
    let steps = sqlx::query("select idx, tool, args, result, file_ref from run_steps where run_id = $1 order by idx").bind(run).fetch_all(&mut *tx).await?;
    let needs_human = steps.iter().any(|s| matches!(s.get::<String, _>("tool").as_str(), "need_human" | "risk_blocked"));
    let outcome = match (status.as_str(), r.get::<Option<String>, _>("executor_result").as_deref()) {
        ("cancelled", _) => "被取消".to_string(),
        ("blocked", _) => format!("受阻（{}）", r.get::<Option<String>, _>("blocked_reason").unwrap_or_default()),
        (_, Some("passed")) => "走到了目标".to_string(),
        (_, Some("failed")) => "没有走到目标".to_string(),
        _ => "不确定是否走到目标".to_string(),
    };
    let mut record = format!("【走查记录】run {run}\n目标：{}\n结果：{outcome}\n", w.get::<String, _>("goal"));
    if !reason.is_empty() {
        record.push_str(&format!("走查员说明：{}\n", reason.chars().take(1500).collect::<String>()));
    }
    record.push_str(&format!("共 {} 步：\n", steps.len()));
    let mut shots = vec![];
    for (i, s) in steps.iter().enumerate() {
        let (args, result): (Value, Value) = (s.get("args"), s.get("result"));
        let mut line = format!("步骤{} {}", s.get::<i32, _>("idx"), s.get::<String, _>("tool"));
        for key in ["target", "value"] {
            if let Some(v) = args.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()) {
                line.push_str(&format!("「{}」", v.chars().take(60).collect::<String>()));
            }
        }
        let labels: Vec<String> = result.get("new_labels").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).take(LABELS_PER_STEP).map(|l| l.chars().take(30).collect()).collect()).unwrap_or_default();
        if !labels.is_empty() {
            line.push_str(&format!(" → 新出现：{}", labels.join("、")));
        }
        if let Some(shot) = s.get::<Option<String>, _>("file_ref") {
            shots.push(json!({ "step": s.get::<i32, _>("idx"), "file": shot }));
        }
        if record.chars().count() + line.chars().count() > RECORD_CHARS {
            record.push_str(&format!("…后面还有 {} 步没列出，看执行详情\n", steps.len() - i));
            break;
        }
        record.push_str(&line);
        record.push('\n');
    }
    let stop = if needs_human {
        Some("走查碰到需要人工处理的页面（高危动作会被直接拒绝），请主席看走查记录".to_string())
    } else if status != "finished" {
        Some(format!("手机走查{outcome}，没有自动重试"))
    } else {
        None
    };
    let redactor = Redactor::load(app, &mut tx).await.map_err(|(_, why)| sqlx::Error::Protocol(why.into()))?;
    let record = engine::clean_with(&redactor, &record);
    // 叫申请人和组长看记录；要人处理时连主席一起叫
    let mentions: Vec<Uuid> = sqlx::query_scalar("select id from group_members where group_id = $1 and (id = $2 or post = 'lead' or ($3 and post = 'chair'))")
        .bind(group)
        .bind(w.get::<Option<Uuid>, _>("requested_by"))
        .bind(stop.is_some())
        .fetch_all(&mut *tx)
        .await?;
    sqlx::query("insert into group_messages (group_id, author_kind, text, mentions, evidence) values ($1,'system',$2,$3,$4)")
        .bind(group)
        .bind(record)
        .bind(mentions)
        .bind(json!([{ "run_id": run, "shots": shots }]))
        .execute(&mut *tx)
        .await?;
    sqlx::query("update group_actions set status = $2, result = $3, decided_at = clock_timestamp() where id = $1")
        .bind(w.get::<Option<Uuid>, _>("action_id"))
        .bind(if status == "finished" { "confirmed" } else { "failed" })
        .bind(&outcome)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some((group, stop)))
}
