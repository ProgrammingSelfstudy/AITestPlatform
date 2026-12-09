use std::time::Duration;

use protocol::GroupLine;
use sqlx::PgPool;
use uuid::Uuid;

use super::context::{self, trim_recent};
use super::scheduler::{self, Decision};
use crate::test_support::test_state;
use crate::{AppState, Config};

fn config() -> Config {
    Config { node_token: "t".into(), hello_timeout: Duration::from_secs(1), heartbeat_s: 1, lost_grace: Duration::from_secs(120) }
}

pub(crate) struct World {
    pub state: AppState,
    pub group: Uuid,
    pub user: Uuid,
    pub chair: Uuid,
    pub lead: Uuid,
    pub login: Uuid,
    pub reviewer: Uuid,
}

async fn member(pool: &PgPool, group: Uuid, name: &str, post: &str, bound: bool) -> Uuid {
    sqlx::query_scalar("insert into group_members (group_id, kind, name, post, duty, node_role_id) values ($1,'ai',$2,$3,$4,$5) returning id")
        .bind(group)
        .bind(name)
        .bind(post)
        .bind(format!("{name}的职责"))
        .bind(bound.then(|| format!("role-{name}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// 一个模块群：主席（真人）+ 组长、登录测试员、评审员（都绑了节点角色），预算 10 轮。
pub(crate) async fn world() -> World {
    let state = test_state(config()).await;
    let pool = state.pool();
    let project: Uuid = sqlx::query_scalar("insert into projects (name) values ('g') returning id").fetch_one(pool).await.unwrap();
    let module: Uuid = sqlx::query_scalar("insert into modules (project_id, name) values ($1,'语聊房') returning id").bind(project).fetch_one(pool).await.unwrap();
    let user: Uuid = sqlx::query_scalar("insert into users (name) values ('主席甲') returning id").fetch_one(pool).await.unwrap();
    let group: Uuid = sqlx::query_scalar("insert into groups (project_id, module_id, creator_user_id, budget_turns) values ($1,$2,$3,10) returning id").bind(project).bind(module).bind(user).fetch_one(pool).await.unwrap();
    let chair: Uuid = sqlx::query_scalar("insert into group_members (group_id, kind, user_id, name, post) values ($1,'human',$2,'主席甲','chair') returning id").bind(group).bind(user).fetch_one(pool).await.unwrap();
    let lead = member(pool, group, "老张", "lead", true).await;
    let login = member(pool, group, "小王", "login_tester", true).await;
    let reviewer = member(pool, group, "小李", "reviewer", true).await;
    World { state, group, user, chair, lead, login, reviewer }
}

pub(crate) async fn say(pool: &PgPool, group: Uuid, author: Uuid, kind: &str, text: &str, mentions: &[Uuid]) -> Uuid {
    sqlx::query_scalar("insert into group_messages (group_id, author_kind, author_id, text, mentions) values ($1,$2,$3,$4,$5) returning id")
        .bind(group)
        .bind(kind)
        .bind(author)
        .bind(text)
        .bind(mentions)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn line(text: &str) -> GroupLine {
    GroupLine { id: Uuid::new_v4(), author: "甲".into(), text: text.into() }
}

#[test]
fn 最近消息超预算先丢最旧的_至少留最新一条() {
    let lines = vec![line(&"旧".repeat(50)), line(&"中".repeat(50)), line("新")];
    let kept = trim_recent(lines.clone(), 40);
    assert_eq!(kept.iter().map(|l| l.text.chars().next().unwrap()).collect::<String>(), "新");
    let kept = trim_recent(lines.clone(), 60);
    assert_eq!(kept.len(), 2);
    assert_eq!(trim_recent(lines.clone(), 100_000).len(), 3);
    // 单条就超预算，也留着最新这一条
    assert_eq!(trim_recent(vec![line(&"长".repeat(500))], 10).len(), 1);
}

#[tokio::test]
async fn 输入包有岗位卡_档案_被at的消息_最近消息有上限() {
    let w = world().await;
    let pool = w.state.pool();
    sqlx::query("insert into dossier_versions (group_id, version, content, disputed) values ($1,1,'{\"登录流程\":\"邮箱登录\"}','{\"登录流程\":\"m\"}')").bind(w.group).execute(pool).await.unwrap();
    sqlx::query("insert into stage_summaries (group_id, stage, text) values ($1,'discover','摸底完成')").bind(w.group).execute(pool).await.unwrap();
    // 40 条旧消息 + 一条 @小王 的消息 + 一条没 @ 的
    for i in 0..40 {
        say(pool, w.group, w.chair, "human", &format!("闲聊{i}"), &[]).await;
    }
    let at = say(pool, w.group, w.lead, "ai", "小王你去走查登录", &[w.login]).await;
    say(pool, w.group, w.lead, "ai", "我先看需求", &[]).await;

    let members = context::members(pool, w.group).await.unwrap();
    let login = members.iter().find(|m| m.id == w.login).unwrap();
    let packet = context::build(pool, w.group, login).await.unwrap();
    let t = &packet.text;
    assert!(t.contains("你是：小王（登录测试员）") && t.contains("职责：小王的职责") && t.contains("上级：主席"));
    assert!(t.contains("模块「语聊房」") && t.contains("你能用的动作：ask_chairman、rebut、read_req、search_chat、read_case、request_walkthrough、finish_task、escalate\n"), "登录测试员不能裁决和改档案：{t}");
    assert!(t.contains("【档案当前版 v1】") && t.contains("邮箱登录") && t.contains("有争议的字段：登录流程"));
    assert!(t.contains("【阶段纪要】") && t.contains("摸底完成"));
    assert!(t.contains(&format!("[{at}] 老张（组长）：小王你去走查登录")));
    // 最近消息最多 20 条，且是最新的 20 条
    assert_eq!(packet.recent.len() as i64, context::RECENT_N);
    assert_eq!(packet.recent.last().unwrap().text, "我先看需求");
    assert!(!packet.recent.iter().any(|l| l.text == "闲聊0"));
    // 组长能用全部四个动作
    let lead = members.iter().find(|m| m.id == w.lead).unwrap();
    assert!(context::build(pool, w.group, lead).await.unwrap().text.contains("rule、update_dossier、close_stage"));
}

#[tokio::test]
async fn 输入包大小不随聊天记录增长() {
    let w = world().await;
    let pool = w.state.pool();
    let members = context::members(pool, w.group).await.unwrap();
    let lead = members.iter().find(|m| m.id == w.lead).unwrap();
    for i in 0..30 {
        say(pool, w.group, w.chair, "human", &format!("{i}{}", "字".repeat(1500)), &[]).await;
    }
    let p1 = context::build(pool, w.group, lead).await.unwrap();
    for i in 0..300 {
        say(pool, w.group, w.chair, "human", &format!("{i}{}", "字".repeat(1500)), &[]).await;
    }
    let p2 = context::build(pool, w.group, lead).await.unwrap();
    let size = |p: &context::Packet| p.text.chars().count() + p.recent.iter().map(|l| l.text.chars().count()).sum::<usize>();
    assert!(size(&p2) <= size(&p1) + 100, "{} vs {}", size(&p1), size(&p2));
    assert!(p2.recent.iter().map(|l| l.text.chars().count()).sum::<usize>() <= context::RECENT_CHARS + 2000);
}

#[tokio::test]
async fn 调度_预算和暂停和阻塞问题先于一切() {
    let w = world().await;
    let pool = w.state.pool();
    say(pool, w.group, w.chair, "human", "开始吧", &[w.lead]).await;
    assert_eq!(scheduler::next(pool, w.group).await.unwrap(), Decision::Speak(w.lead));

    sqlx::query("update groups set budget_turns = 0 where id = $1").bind(w.group).execute(pool).await.unwrap();
    assert!(matches!(scheduler::next(pool, w.group).await.unwrap(), Decision::Stop(r) if r.contains("还没设")));
    sqlx::query("update groups set budget_turns = 3, used_turns = 3 where id = $1").bind(w.group).execute(pool).await.unwrap();
    assert!(matches!(scheduler::next(pool, w.group).await.unwrap(), Decision::Stop(r) if r.contains("3/3")));
    sqlx::query("update groups set budget_turns = 10, status = 'paused', pause_reason = '节点断线' where id = $1").bind(w.group).execute(pool).await.unwrap();
    assert_eq!(scheduler::next(pool, w.group).await.unwrap(), Decision::Stop("节点断线".into()));
    sqlx::query("update groups set status = 'active' where id = $1").bind(w.group).execute(pool).await.unwrap();

    // 阻塞问题没回答前，谁都不说话；非阻塞问题不挡
    let m = say(pool, w.group, w.login, "ai", "要问主席", &[w.chair]).await;
    sqlx::query("insert into group_actions (group_id, message_id, member_id, kind, args) values ($1,$2,$3,'ask_chairman','{\"question\":\"q\",\"blocking\":false}')").bind(w.group).bind(m).bind(w.login).execute(pool).await.unwrap();
    assert_ne!(scheduler::next(pool, w.group).await.unwrap(), Decision::Wait("有阻塞问题在等主席回答".into()));
    sqlx::query("insert into group_actions (group_id, message_id, member_id, kind, args) values ($1,$2,$3,'ask_chairman','{\"question\":\"q\",\"blocking\":true}')").bind(w.group).bind(m).bind(w.login).execute(pool).await.unwrap();
    assert_eq!(scheduler::next(pool, w.group).await.unwrap(), Decision::Wait("有阻塞问题在等主席回答".into()));
}

#[tokio::test]
async fn 调度_先回被at的人_再轮到阶段负责人_没新消息就等() {
    let w = world().await;
    let pool = w.state.pool();
    // 没有任何消息：不会自己开口
    assert!(matches!(scheduler::next(pool, w.group).await.unwrap(), Decision::Wait(_)));

    // 主席说话没点名：discover 阶段由组长主持，组长有新消息可回
    say(pool, w.group, w.chair, "human", "先摸清登录", &[]).await;
    assert_eq!(scheduler::next(pool, w.group).await.unwrap(), Decision::Speak(w.lead));
    // 组长回完，没新消息了 → 等
    say(pool, w.group, w.lead, "ai", "收到", &[]).await;
    assert!(matches!(scheduler::next(pool, w.group).await.unwrap(), Decision::Wait(_)));

    // 组长 @小王 和 @小李：谁先被 @ 谁先说（同一条消息按成员建立顺序，小王在前）；小王回完轮到小李
    say(pool, w.group, w.lead, "ai", "小王小李各看一下", &[w.reviewer, w.login]).await;
    let first = scheduler::next(pool, w.group).await.unwrap();
    assert!(matches!(first, Decision::Speak(id) if id == w.login || id == w.reviewer));
    let Decision::Speak(first) = first else { unreachable!() };
    say(pool, w.group, first, "ai", "我看了", &[]).await;
    let second = if first == w.login { w.reviewer } else { w.login };
    assert_eq!(scheduler::next(pool, w.group).await.unwrap(), Decision::Speak(second));
    say(pool, w.group, second, "ai", "我也看了", &[]).await;
    // 被 @ 的都回过了；组长有新消息（两人的回复）→ 组长说
    assert_eq!(scheduler::next(pool, w.group).await.unwrap(), Decision::Speak(w.lead));
}

#[tokio::test]
async fn 调度_没绑模型的成员不会被点到_阶段负责岗位没人就等() {
    let w = world().await;
    let pool = w.state.pool();
    let unbound = member(pool, w.group, "小赵", "biz_tester", false).await;
    say(pool, w.group, w.chair, "human", "小赵看看", &[unbound]).await;
    // 小赵没绑模型：不能叫他；改由阶段负责人（组长）接
    assert_eq!(scheduler::next(pool, w.group).await.unwrap(), Decision::Speak(w.lead));
    // 阶段换到 execute，业务测试员只有未绑定的小赵 → 如实说没人
    sqlx::query("update groups set stage = 'execute' where id = $1").bind(w.group).execute(pool).await.unwrap();
    assert!(matches!(scheduler::next(pool, w.group).await.unwrap(), Decision::Wait(r) if r.contains("没有绑好模型")));
}

#[test]
fn 编制模板编码认岗位和第二个同岗位() {
    assert_eq!(super::roster_post("biz_tester"), Some("biz_tester"));
    assert_eq!(super::roster_post("biz_tester_2"), Some("biz_tester"));
    assert_eq!(super::roster_post("login_tester"), Some("login_tester"));
    assert_eq!((super::roster_post("chair"), super::roster_post("lead_x"), super::roster_post("lead_")), (None, None, None));
}

#[tokio::test]
async fn 组群成员按编制模板_停用的不建_模块群一定有组长且排最前() {
    let w = world().await;
    let pool = w.state.pool();
    sqlx::query("insert into config_items (type_id, name, code, value, sort) select id, '业务测试员乙', 'biz_tester_2', '负责异常流程', 0 from config_types where code = 'group_roster'").execute(pool).await.unwrap();
    sqlx::query("update config_items set status = 'disabled' where code in ('lead', 'reviewer')").execute(pool).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let module: Vec<(&str, String)> = super::api::roster(&mut conn).await.unwrap().into_iter().map(|(p, n, _)| (p, n)).collect();
    assert_eq!(module[0], ("lead", "组长".to_string()));
    assert_eq!(module.iter().map(|(p, _)| *p).collect::<Vec<_>>(), ["lead", "biz_tester", "login_tester", "biz_tester", "analyst", "analyst", "analyst"]);
    assert_eq!(module[4..].iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["前置条件分析员", "需求拆解员", "反向思维员"]);
    assert_eq!(super::roster_post("analyst_3"), Some("analyst"));
    assert_eq!(super::roster_post("director"), None, "没有总监岗位了");
    assert!(!super::allowed_actions("analyst").contains(&"ask_chairman"), "分析员的问题交组长汇总");
}
