//! 用例生成的端到端测试：进程内起真实服务端和数据库，模型调用用假的生成函数（不花额度、不碰真实命令行）。

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent::casegen::Outcome;
use base64::Engine as _;
use node::casegen_run::{poll_once, CasegenConfig, Generate, Review};
use node::roles::{real_probe, RoleStore};
use protocol::{ModelSource, RoleConfig, RoleDefault, RoleModelOption, RoleSet, RoleSlot};
use server::modules::{create_request, validate, CasegenInput, ShotInput};
use server::test_support::test_state;
use server::{app, AppState, Config};
use serde_json::json;
use uuid::Uuid;

const TOKEN: &str = "casegen-run-token";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nxxxx";

struct World {
    st: AppState,
    node: Uuid,
    user: Uuid,
    cfg: CasegenConfig,
    dir: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn world() -> World {
    let st = test_state(Config { node_token: TOKEN.into(), hello_timeout: Duration::from_secs(1), heartbeat_s: 1, lost_grace: Duration::from_secs(120) }).await;
    let node = Uuid::new_v4();
    sqlx::query("insert into nodes (id, caps, online) values ($1, '{}'::jsonb, true)").bind(node).execute(st.pool()).await.unwrap();
    let user: Uuid = sqlx::query_scalar("insert into users (name, token_hash) values ($1, 'x') returning id").bind(format!("u-{node}")).fetch_one(st.pool()).await.unwrap();
    sqlx::query("insert into projects (name) values ('p')").execute(st.pool()).await.unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let router = app(st.clone());
    tokio::spawn(async move {
        let _ = axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), router).await;
    });
    let dir = std::env::temp_dir().join(format!("node_casegen_{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let cfg = CasegenConfig { platform_http: format!("http://{addr}/").parse().unwrap(), node_token: TOKEN.into(), node_id: node, state_dir: dir.clone() };
    World { st, node, user, cfg, dir }
}

fn writer_role(id: &str, source: ModelSource) -> RoleSet {
    RoleSet {
        config: RoleConfig {
            id: id.into(),
            slot: RoleSlot::CaseWriter,
            name: format!("测试用例·{id}"),
            source,
            default: RoleDefault { model: "角色指定的模型".into(), effort: Some("high".into()) },
            models: vec![RoleModelOption { model: "角色指定的模型".into(), efforts: vec!["high".into()] }],
        },
        api_key: None,
    }
}

fn enqueue_input(world: &World, module: &str, writer_role: Option<&str>, shots: usize) -> CasegenInput {
    CasegenInput {
        module: module.into(),
        doc: "# 需求\n用户可以进入语聊房。账号 {{account.username}}。".into(),
        ui_links: vec!["https://example.com/design/1".into()],
        screenshots: (0..shots).map(|i| ShotInput { data_b64: base64::engine::general_purpose::STANDARD.encode([PNG, &[i as u8]].concat()) }).collect(),
        node_id: world.node,
        writer_role: writer_role.map(str::to_owned),
        reviewer_role: None,
        targets: vec![protocol::Target::AndroidApp],
    }
}

async fn enqueue(world: &World, module: &str, writer_role: Option<&str>) -> Uuid {
    enqueue_shots(world, module, writer_role, 1).await
}

async fn enqueue_shots(world: &World, module: &str, writer_role: Option<&str>, shots: usize) -> Uuid {
    let input = enqueue_input(world, module, writer_role, shots);
    let valid = validate(&input).unwrap();
    create_request(world.st.pool(), "p", world.user, &input, &valid).await.unwrap().request_id
}

/// 假模型每次被调用的记录：是出大纲还是生成一条、角色配置、这一步的时限、附了几张图、提示词。
#[derive(Clone, Debug)]
struct Call {
    outline: bool,
    source: ModelSource,
    model: Option<String>,
    effort: Option<String>,
    timeout: Duration,
    images: usize,
    prompt: String,
}

#[derive(Default, Clone)]
struct Seen(Arc<Mutex<Vec<Call>>>);

impl Seen {
    fn calls(&self) -> Vec<Call> {
        self.0.lock().unwrap().clone()
    }
    /// 生成过哪几条（按调用顺序）
    fn case_nos(&self) -> Vec<usize> {
        self.calls().iter().filter(|c| !c.outline).map(|c| case_no(&c.prompt)).collect()
    }
}

/// 从单条提示词里读出「只设计大纲里第 N 条」的 N。
fn case_no(prompt: &str) -> usize {
    let rest = prompt.split("只设计大纲里第 ").nth(1).expect("提示词里要写明是第几条");
    rest.split(' ').next().unwrap().parse().unwrap()
}

fn case_yaml(no: usize) -> String {
    format!("id: G{no}\ntitle: 用例{no}\nlevel: 简单流程\nplatform: [android]\nsteps:\n  - 点击第{no}个入口\nexpected:\n  - 出现第{no}个页面\n")
}

fn outline_outcome(titles: &[&str]) -> Outcome {
    let cases: Vec<_> = titles.iter().map(|t| json!({"title": t, "scope": format!("覆盖{t}"), "shots": []})).collect();
    Outcome { text: json!({"cases": cases}).to_string(), wall_s: 1.0, ..Default::default() }
}

/// 按调用内容回答的假模型：出大纲返回 `outline()`，生成第 N 条返回 `case(N)`。
fn scripted(seen: &Seen, outline: impl Fn() -> Outcome + Send + Sync + 'static, case: impl Fn(usize) -> Outcome + Send + Sync + 'static) -> Generate {
    let seen = seen.clone();
    Box::new(move |source, model, effort, timeout, system, prompt, images| {
        let is_outline = system == agent::casegen::OUTLINE_SYSTEM;
        seen.0.lock().unwrap().push(Call { outline: is_outline, source, model, effort, timeout, images: images.len(), prompt: prompt.to_string() });
        let out = if is_outline { outline() } else { case(case_no(prompt)) };
        Box::pin(async move { out })
    })
}

/// 大纲 N 条、每条都能正常生成的假模型。
fn all_good(seen: &Seen, titles: &'static [&'static str]) -> Generate {
    scripted(seen, move || outline_outcome(titles), |no| Outcome { text: case_yaml(no), wall_s: 2.0, ..Default::default() })
}

/// 假复核函数：记下收到的文档和用例，返回指定输出。
fn fake_review(seen: &Arc<Mutex<Vec<(ModelSource, Option<String>, String, Vec<String>)>>>, outcome: impl Fn() -> Outcome + Send + Sync + 'static) -> Review {
    let seen = seen.clone();
    Box::new(move |source, model, _effort, doc, cases| {
        seen.lock().unwrap().push((source, model, doc.to_string(), cases.iter().map(|c| c.code.clone()).collect()));
        let outcome = outcome();
        Box::pin(async move { outcome })
    })
}

fn no_review() -> Review {
    Box::new(|_, _, _, _, _| Box::pin(async { Outcome { failure: Some("本测试不应调用评审员".into()), ..Default::default() } }))
}

fn judge_role(id: &str, source: ModelSource) -> RoleSet {
    let mut r = writer_role(id, source);
    r.config.slot = RoleSlot::Judge;
    r.config.default = RoleDefault { model: "评审员指定的模型".into(), effort: None };
    r.config.models = vec![RoleModelOption { model: "评审员指定的模型".into(), efforts: vec![] }];
    r
}

async fn status_of(world: &World, id: Uuid) -> (String, String) {
    sqlx::query_as("select status, detail from casegen_requests where id = $1").bind(id).fetch_one(world.st.pool()).await.unwrap()
}

async fn generated_codes(w: &World) -> Vec<String> {
    sqlx::query_scalar("select code from test_cases where origin = 'generated' order by code").fetch_all(w.st.pool()).await.unwrap()
}

#[tokio::test]
async fn 生成单条时只带大纲点到的需求条目_没点到就按整份文档并写进说明() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::ClaudeCli)]).unwrap();
    let mut input = enqueue_input(&w, "语聊房", None, 1);
    input.doc = "## 进入\n进入规则甲\n## 退出\n退出规则乙\n".into();
    let valid = validate(&input).unwrap();
    let id = create_request(w.st.pool(), "p", w.user, &input, &valid).await.unwrap().request_id;
    let seen = Seen::default();
    let generate = scripted(
        &seen,
        || Outcome { text: json!({"cases": [{"title": "退出", "reqs": ["REQ-02"]}, {"title": "进入"}]}).to_string(), wall_s: 1.0, ..Default::default() },
        |no| Outcome { text: case_yaml(no), wall_s: 1.0, ..Default::default() },
    );
    assert!(poll_once(&w.cfg, &generate, &no_review()).await.unwrap());
    let calls = seen.calls();
    assert!(calls[0].prompt.contains("【REQ-01】进入") && calls[0].prompt.contains("退出规则乙"), "{}", calls[0].prompt);
    assert!(calls[1].prompt.contains("退出规则乙") && !calls[1].prompt.contains("进入规则甲"), "{}", calls[1].prompt);
    assert!(calls[2].prompt.contains("进入规则甲") && calls[2].prompt.contains("退出规则乙"), "没给编号的按整份文档：{}", calls[2].prompt);
    let (status, detail) = status_of(&w, id).await;
    assert!(status == "finished" && detail.contains("1 条没给出需求编号"), "{status} {detail}");
}

#[tokio::test]
async fn 先出大纲再逐条生成_每条各自计时_没有评审员时用例转待人工确认() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::ClaudeCli)]).unwrap();
    let id = enqueue(&w, "语聊房", None).await;
    let seen = Seen::default();
    let generate = all_good(&seen, &["进入语聊房", "退出语聊房"]);
    assert!(poll_once(&w.cfg, &generate, &no_review()).await.unwrap(), "应该领到并处理了一个请求");
    assert!(!poll_once(&w.cfg, &generate, &no_review()).await.unwrap(), "没有请求了");
    // 一次出大纲 + 每条用例各调一次模型；用的是角色配置里的来源、模型和强度；每一步的时限都是参数配置里的单步时限
    let calls = seen.calls();
    assert_eq!(calls.iter().map(|c| c.outline).collect::<Vec<_>>(), [true, false, false]);
    assert_eq!(seen.case_nos(), [1, 2]);
    for c in &calls {
        assert_eq!((c.source, c.model.as_deref(), c.effort.as_deref(), c.timeout), (ModelSource::ClaudeCli, Some("角色指定的模型"), Some("high"), Duration::from_secs(1800)));
    }
    assert!(calls[0].prompt.contains("语聊房") && calls[1].prompt.contains("1. 进入语聊房") && calls[1].prompt.contains("2. 退出语聊房"));
    let (status, detail) = status_of(&w, id).await;
    assert_eq!(status, "finished", "{detail}");
    let rows: Vec<(String, String, String)> = sqlx::query_as("select code, origin, review_status from test_cases where module_id is not null order by code").fetch_all(w.st.pool()).await.unwrap();
    assert_eq!(rows.len(), 2);
    // 这个测试只配了测试用例角色、没配评审员：用例入库后没人复核，如实转待人工确认（不是通过，也不能执行）
    assert!(rows.iter().all(|r| r.0.starts_with("GEN-") && r.1 == "generated" && r.2 == "needs_human"), "{rows:?}");
}

#[tokio::test]
async fn 每条用例只附大纲指定的截图_没指定就附全部() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::CodexExec)]).unwrap();
    enqueue_shots(&w, "语聊房", None, 3).await;
    let seen = Seen::default();
    // 第 1 条指定第 2 张；第 2 条没指定；第 3 条指定的编号越界（只有 3 张）
    let outline = || Outcome {
        text: json!({"cases": [{"title": "A", "shots": [2]}, {"title": "B"}, {"title": "C", "shots": [9]}]}).to_string(),
        ..Default::default()
    };
    let generate = scripted(&seen, outline, |no| Outcome { text: case_yaml(no), ..Default::default() });
    assert!(poll_once(&w.cfg, &generate, &no_review()).await.unwrap());
    let calls = seen.calls();
    assert_eq!(calls[0].images, 3, "出大纲看全部截图");
    assert_eq!(calls.iter().skip(1).map(|c| c.images).collect::<Vec<_>>(), [1, 3, 3]);
    assert!(calls[1].prompt.contains("第 2 号"), "{}", calls[1].prompt);
    assert!(calls[2].prompt.contains("第 1、2、3 号"), "{}", calls[2].prompt);
}

#[tokio::test]
async fn 没有测试用例角色时如实报失败_不换别的角色() {
    let w = world().await;
    // 只配了一个执行员角色：不能拿来当测试用例角色
    let mut exec = writer_role("e", ModelSource::CodexExec);
    exec.config.slot = RoleSlot::Executor;
    RoleStore::open(&w.dir, real_probe()).set(vec![exec]).unwrap();
    let id = enqueue(&w, "语聊房", None).await;
    let seen = Seen::default();
    assert!(poll_once(&w.cfg, &all_good(&seen, &["A"]), &no_review()).await.unwrap());
    assert!(seen.calls().is_empty(), "没有角色时不能调模型");
    let (status, detail) = status_of(&w, id).await;
    assert_eq!(status, "failed");
    assert!(detail.contains("没有配置「测试用例」角色"), "{detail}");
}

#[tokio::test]
async fn 请求指定的角色不存在时不退回别的角色() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::ClaudeCli)]).unwrap();
    let id = enqueue(&w, "语聊房", Some("不存在的角色")).await;
    let seen = Seen::default();
    assert!(poll_once(&w.cfg, &all_good(&seen, &["A"]), &no_review()).await.unwrap());
    assert!(seen.calls().is_empty());
    assert_eq!(status_of(&w, id).await.0, "failed");
}

#[tokio::test]
async fn 出大纲就额度用完_如实回报_一条都没入库() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::CodexExec)]).unwrap();
    let id = enqueue(&w, "语聊房", None).await;
    let seen = Seen::default();
    let generate = scripted(&seen, || Outcome { failure: Some("Codex 额度用完或被限流：limit".into()), quota_exhausted: true, ..Default::default() }, |_| Outcome::default());
    assert!(poll_once(&w.cfg, &generate, &no_review()).await.unwrap());
    let (status, detail) = status_of(&w, id).await;
    assert_eq!((status.as_str(), detail.contains("出大纲失败") && detail.contains("额度用完")), ("failed", true), "{detail}");
    assert_eq!(seen.calls().len(), 1, "额度用完立即停，不再试别的");
    assert!(generated_codes(&w).await.is_empty());
}

#[tokio::test]
async fn 中途失败保留已生成的_继续生成只生成没生成的() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::CodexExec)]).unwrap();
    let id = enqueue(&w, "语聊房", None).await;
    // 第一趟：大纲 3 条，第 1 条正常，第 2 条超时
    let seen1 = Seen::default();
    let first = scripted(
        &seen1,
        || outline_outcome(&["A", "B", "C"]),
        |no| if no == 2 { Outcome { failure: Some("codex exec 超时（总时限 1800 秒）".into()), ..Default::default() } } else { Outcome { text: case_yaml(no), ..Default::default() } },
    );
    assert!(poll_once(&w.cfg, &first, &no_review()).await.unwrap());
    assert_eq!(seen1.case_nos(), [1, 2], "第 2 条失败后停下，不再生成第 3 条");
    let (status, detail) = status_of(&w, id).await;
    assert_eq!(status, "partial", "{detail}");
    assert!(detail.contains("已生成 1/3 条") && detail.contains("第 2 条「B」") && detail.contains("超时"), "{detail}");
    let kept = generated_codes(&w).await;
    assert_eq!(kept.len(), 1, "已经生成的那条保留");
    // 用户点「继续生成」：请求重新排队
    server::modules::resume(w.st.pool(), w.user, id).await.unwrap();
    // 第二趟：不再出大纲、不再生成第 1 条，只生成 2 和 3
    let seen2 = Seen::default();
    let second = all_good(&seen2, &["不会被调用"]);
    assert!(poll_once(&w.cfg, &second, &no_review()).await.unwrap());
    assert_eq!(seen2.calls().iter().filter(|c| c.outline).count(), 0, "继续时沿用已有的大纲");
    assert_eq!(seen2.case_nos(), [2, 3], "只生成还没生成的");
    assert_eq!(status_of(&w, id).await.0, "finished");
    let all = generated_codes(&w).await;
    assert_eq!(all.len(), 3, "三条各一份，没有重复生成：{all:?}");
    assert!(all.contains(&kept[0]));
}

#[tokio::test]
async fn 某一条不合格只影响这一条_其余照常入库_密码不回显() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::ClaudeCli)]).unwrap();
    let id = enqueue(&w, "语聊房", None).await;
    let bad = "id: G2\ntitle: 登录\nsteps:\n  - 输入密码：hunter2\nexpected:\n  - 登录成功\n";
    let generate = scripted(&Seen::default(), || outline_outcome(&["A", "B", "C"]), move |no| Outcome { text: if no == 2 { bad.into() } else { case_yaml(no) }, ..Default::default() });
    assert!(poll_once(&w.cfg, &generate, &no_review()).await.unwrap());
    let (status, detail) = status_of(&w, id).await;
    assert_eq!(status, "partial", "{detail}");
    assert!(detail.contains("已生成 2/3 条") && detail.contains("没通过校验") && !detail.contains("hunter2"), "{detail}");
    assert_eq!(generated_codes(&w).await.len(), 2, "合格的两条照常入库");
}

async fn case_states(w: &World) -> Vec<(String, String, String)> {
    sqlx::query_as("select code, review_status, review_note from test_cases where origin = 'generated' order by code").fetch_all(w.st.pool()).await.unwrap()
}

#[tokio::test]
async fn 生成成功后评审员复核_意见入库但不能直接执行() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::ClaudeCli), judge_role("j1", ModelSource::ClaudeCli)]).unwrap();
    enqueue(&w, "语聊房", None).await;
    let reviews = Arc::new(Mutex::new(vec![]));
    let generate = all_good(&Seen::default(), &["进入语聊房", "退出语聊房"]);
    // 编号由平台分配，先问一下平台里将会是什么：请求 id 前 6 位
    let id: Uuid = sqlx::query_scalar("select id from casegen_requests order by requested_at desc limit 1").fetch_one(w.st.pool()).await.unwrap();
    let short = &id.simple().to_string()[..6];
    let (a, b) = (format!("GEN-{short}-01"), format!("GEN-{short}-02"));
    // 评审员：第一条通过，第二条有疑问；输出带围栏和说明也能解析
    let text = format!("结果：\n```json\n{{\"reviews\":[{{\"code\":\"{a}\",\"verdict\":\"ok\",\"reason\":\"对得上文档\"}},{{\"code\":\"{b}\",\"verdict\":\"needs_human\",\"reason\":\"退出后去哪没写\"}}]}}\n```");
    let review = fake_review(&reviews, move || Outcome { text: text.clone(), wall_s: 2.0, ..Default::default() });
    assert!(poll_once(&w.cfg, &generate, &review).await.unwrap());
    // 评审员收到的是这次生成的两条用例和文档，用的是判定员角色指定的模型
    let seen = reviews.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].0, seen[0].1.as_deref()), (ModelSource::ClaudeCli, Some("评审员指定的模型")));
    assert!(seen[0].2.contains("语聊房") && seen[0].3 == [a.clone(), b.clone()]);
    let states = case_states(&w).await;
    assert_eq!((states[0].1.as_str(), states[0].2.as_str()), ("reviewed_ok", "对得上文档"));
    assert_eq!((states[1].1.as_str(), states[1].2.as_str()), ("needs_human", "退出后去哪没写"));
    let detail: String = sqlx::query_scalar("select review_detail from casegen_requests where id = $1").bind(id).fetch_one(w.st.pool()).await.unwrap();
    assert!(detail.contains("复核完成"), "{detail}");
}

#[tokio::test]
async fn 中途失败后已生成的照样交给评审员复核() {
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::CodexExec), judge_role("j1", ModelSource::ClaudeCli)]).unwrap();
    let id = enqueue(&w, "语聊房", None).await;
    let reviews = Arc::new(Mutex::new(vec![]));
    let generate = scripted(&Seen::default(), || outline_outcome(&["A", "B"]), |no| if no == 2 { Outcome { failure: Some("超时".into()), ..Default::default() } } else { Outcome { text: case_yaml(no), ..Default::default() } });
    let review = fake_review(&reviews, || Outcome { text: "{\"reviews\":[]}".into(), ..Default::default() });
    assert!(poll_once(&w.cfg, &generate, &review).await.unwrap());
    assert_eq!(status_of(&w, id).await.0, "partial");
    assert_eq!(reviews.lock().unwrap().len(), 1, "已生成的那条要复核");
    assert_eq!(reviews.lock().unwrap()[0].3.len(), 1);
}

#[tokio::test]
async fn 评审员没跑成_没有角色_输出不是json_都转待人工确认() {
    // 没有判定员角色
    let w = world().await;
    RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::ClaudeCli)]).unwrap();
    enqueue(&w, "语聊房", None).await;
    let reviews = Arc::new(Mutex::new(vec![]));
    let generate = all_good(&Seen::default(), &["A", "B"]);
    assert!(poll_once(&w.cfg, &generate, &fake_review(&reviews, Outcome::default)).await.unwrap());
    assert!(reviews.lock().unwrap().is_empty(), "没有判定员角色时不能调模型");
    let states = case_states(&w).await;
    assert!(states.iter().all(|s| s.1 == "needs_human" && s.2.contains("没有配置「判定员」角色")), "{states:?}");

    // 有角色但输出不是 JSON / 额度用完：同样转待人工确认，不当通过
    for (outcome, expect) in [
        (Outcome { text: "全部通过".into(), ..Default::default() }, "没有 JSON"),
        (Outcome { failure: Some("Claude 会员额度用完或被限流".into()), quota_exhausted: true, ..Default::default() }, "额度用完"),
    ] {
        let w = world().await;
        RoleStore::open(&w.dir, real_probe()).set(vec![writer_role("w1", ModelSource::ClaudeCli), judge_role("j1", ModelSource::ClaudeCli)]).unwrap();
        enqueue(&w, "语聊房", None).await;
        let (text, failure, quota) = (outcome.text.clone(), outcome.failure.clone(), outcome.quota_exhausted);
        let review = fake_review(&Arc::new(Mutex::new(vec![])), move || Outcome { text: text.clone(), failure: failure.clone(), quota_exhausted: quota, ..Default::default() });
        assert!(poll_once(&w.cfg, &generate, &review).await.unwrap());
        let states = case_states(&w).await;
        assert!(!states.is_empty() && states.iter().all(|s| s.1 == "needs_human" && s.2.contains(expect)), "{expect}：{states:?}");
    }
}
