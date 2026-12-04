//! 节点侧用例生成：领取页面发起的生成请求，用本节点「测试用例」角色的模型根据文档和截图生成用例，回报给服务端。
//!
//! - **谁发起谁付额度（规则 9）**：只领**本节点**的请求（节点身份由令牌和 node_id 确认），模型调用用本机会员登录。
//! - 角色和模型来自本机 `roles.json`（规则 3），请求里没指定角色就用第一个「测试用例」角色；
//!   一个都没有就如实回报「没有配置」，不悄悄换成别的角色或来源。
//! - 额度用完立即回报失败并说明，不重试、不换计费方式（规则 1）。
//! - **逐条生成**：先让模型出大纲（只列标题），再一条一条生成；每生成一条就**立刻**回报给服务端入库，
//!   不用等整批结束。每一步（出大纲、生成一条用例）各自计时，上一步用多久不影响下一步，时限来自参数配置。
//! - 中途失败（超时、额度用完、模型没输出…）就停下并如实回报：已经生成的保留；用户点「继续生成」后，
//!   节点只生成大纲里还没生成的几条，不会重新生成已有的。
//! - 服务端是用例格式的唯一裁判：这里只回报模型的原始输出，某一条不合格只影响那一条。
//! - 生成成功后，用本机「判定员」角色当评审员复核（只看文档和用例文字，没有任何工具）。评审员只给意见，
//!   **通过不等于能执行**，要人确认；评审员没跑成（没有角色、额度用完、输出不是合法 JSON）时，如实回报，
//!   服务端把用例一律转待人工确认（规则 5）。
//! - 日志和回报说明里不放文档和截图内容，只放错误类型。

use std::future::Future;
use std::pin::Pin;
use std::path::PathBuf;
use std::time::Duration;

use agent::casegen::{self, Image, Input};
use anyhow::{bail, Context};
use base64::Engine as _;
use protocol::{ModelSource, RoleSlot};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::roles::{real_probe, RoleStore};

pub struct CasegenConfig {
    pub platform_http: Url,
    pub node_token: String,
    pub node_id: Uuid,
    /// 本机状态目录（角色配置在这里）
    pub state_dir: PathBuf,
}

#[derive(Deserialize)]
struct Shot {
    content_type: String,
    data_b64: String,
}

#[derive(Deserialize)]
struct Claimed {
    id: Uuid,
    project: String,
    module: String,
    doc: String,
    ui_links: Vec<String>,
    screenshots: Vec<Shot>,
    writer_role: Option<String>,
    #[serde(default)]
    reviewer_role: Option<String>,
    /// 群里分工出用例时的范围和模块档案事实
    #[serde(default)]
    focus: String,
    /// 需求文档按标题拆出的条目
    #[serde(default)]
    reqs: Vec<casegen::ReqItem>,
    /// 这次生成要覆盖的端
    #[serde(default)]
    targets: Vec<protocol::Target>,
    /// 测试用例角色是 OpenAI API 时的调用授权
    #[serde(default)]
    openai_grant: Option<Uuid>,
    /// 继续生成时带着已有的大纲（每条有 no/title/scope/shots/status）；第一次领到是 null
    #[serde(default)]
    outline: Option<serde_json::Value>,
}

#[derive(Deserialize, Clone)]
struct OutlineEntry {
    no: usize,
    title: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    shots: Vec<u32>,
    #[serde(default)]
    reqs: Vec<String>,
    #[serde(default)]
    status: String,
}

/// 一次请求这趟跑下来的结果：是否整体顺利、说明、这趟新生成并入库的用例摘要（评审员据此复核）。
struct RunResult {
    ok: bool,
    detail: String,
    briefs: Vec<casegen::CaseBrief>,
}

/// 服务端保存一条用例后回的摘要，评审员据此复核。
#[derive(Deserialize)]
struct BriefReply {
    code: String,
    title: String,
    #[serde(default)]
    preconditions: Vec<String>,
    steps: Vec<String>,
    expected: Vec<String>,
}

fn authed(cfg: &CasegenConfig, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    crate::with_node_secret(request.bearer_auth(&cfg.node_token).header("X-Node-Id", cfg.node_id.to_string()))
}

fn url(cfg: &CasegenConfig, segments: &[&str]) -> anyhow::Result<Url> {
    let mut url = cfg.platform_http.clone();
    url.path_segments_mut().map_err(|_| anyhow::anyhow!("平台地址不能带路径"))?.pop_if_empty().extend(segments);
    Ok(url)
}

/// 生成函数（出大纲、生成一条用例各调一次）：来源、模型、强度、这一步的总时限、系统提示词、提示词、图片 → 结果。
/// 默认调真实命令行，测试里换成假的。
pub type Generate = Box<dyn for<'a> Fn(ModelSource, Option<String>, Option<String>, Duration, &'a str, &'a str, &'a [Image]) -> Pin<Box<dyn Future<Output = casegen::Outcome> + Send + 'a>> + Send + Sync>;

pub fn real_generate() -> Generate {
    Box::new(|source, model, effort, timeout, system, prompt, images| Box::pin(casegen::generate_step(source, model, effort, timeout, system, prompt, images)))
}

/// 复核函数：来源、模型、强度、文档、用例 → 结果。默认调真实命令行，测试里换成假的。
pub type Review = Box<dyn for<'a> Fn(ModelSource, Option<String>, Option<String>, &'a str, &'a [casegen::CaseBrief]) -> Pin<Box<dyn Future<Output = casegen::Outcome> + Send + 'a>> + Send + Sync>;

pub fn real_review() -> Review {
    Box::new(|source, model, effort, doc, cases| Box::pin(casegen::review(source, model, effort, doc, cases)))
}

/// 领一个请求并处理完，返回是否处理了一个。
pub async fn poll_once(cfg: &CasegenConfig, generate: &Generate, review: &Review) -> anyhow::Result<bool> {
    let client = crate::platform_client(Duration::from_secs(60))?;
    let response = authed(cfg, client.put(url(cfg, &["api", "node", "casegen-requests", "claim"])?)).send().await.context("连不上平台服务端")?;
    let claimed: Claimed = match response.status() {
        StatusCode::NO_CONTENT => return Ok(false),
        StatusCode::OK => response.json().await.context("平台返回的生成请求格式不对")?,
        other => bail!("领取生成请求失败：平台返回 {other}"),
    };
    tracing::info!("领到用例生成请求 {}：{} / {}", claimed.id, claimed.project, claimed.module);

    let result = run_request(cfg, &client, &claimed, generate).await;
    // 最终状态由服务端按大纲里的完成情况定：全部完成、部分完成（已生成的保留）、或失败
    report(cfg, &client, claimed.id, result.ok, &result.detail).await?;
    // 这趟新生成的用例（哪怕中途失败了）都让评审员复核；评审员没跑成会如实回报，服务端转待人工确认（规则 5）
    if !result.briefs.is_empty() {
        let (review_ok, review_detail, reviews) = match run_review(cfg, &claimed, &result.briefs, review).await {
            Ok((items, note)) => (true, note, items),
            Err(reason) => (false, reason, vec![]),
        };
        report_review(cfg, &client, claimed.id, review_ok, &review_detail, &reviews).await?;
    }
    Ok(true)
}

/// 评审员复核：用本机判定员角色（请求指定了就用它，没有就用第一个），不退回别的。
async fn run_review(cfg: &CasegenConfig, claimed: &Claimed, briefs: &[casegen::CaseBrief], review: &Review) -> Result<(Vec<casegen::ReviewItem>, String), String> {
    let roles = RoleStore::open(&cfg.state_dir, real_probe()).configs();
    let role = roles
        .iter()
        .find(|r| r.slot == RoleSlot::Judge && claimed.reviewer_role.as_deref().is_none_or(|id| r.id == id))
        .ok_or_else(|| "这个节点没有配置「判定员」角色（或请求指定的评审员角色不存在），没有评审员复核".to_string())?;
    let basis = format!("{}{}", claimed.doc, casegen::focus_block(&claimed.focus));
    let outcome = review(role.source, Some(role.default.model.clone()), role.default.effort.clone(), &basis, briefs).await;
    if outcome.quota_exhausted {
        tracing::warn!("评审员角色额度用完，已停止，不换计费方式");
    }
    if let Some(reason) = outcome.failure {
        return Err(format!("评审员「{}」没有跑成：{reason}", role.name));
    }
    let items = casegen::parse_reviews(&outcome.text).map_err(|e| format!("评审员「{}」：{e}", role.name))?;
    Ok((items, format!("评审员「{}」复核完成，用时 {:.0} 秒", role.name, outcome.wall_s)))
}

/// 逐条生成：出大纲（继续生成时沿用已有的）→ 对每条还没生成的用例单独调一次模型 → 每条立刻回报入库。
/// 一步失败（超时、额度用完、没输出）就停下并如实回报，已经入库的保留。
async fn run_request(cfg: &CasegenConfig, client: &reqwest::Client, claimed: &Claimed, generate: &Generate) -> RunResult {
    let fail = |detail: String, briefs: Vec<casegen::CaseBrief>| RunResult { ok: false, detail, briefs };
    // 每次领到都重新读本机角色配置：用户刚在页面里改过就用新的
    let roles = RoleStore::open(&cfg.state_dir, real_probe()).configs();
    let Some(role) = roles.iter().find(|r| r.slot == RoleSlot::CaseWriter && claimed.writer_role.as_deref().is_none_or(|id| r.id == id)) else {
        return fail("这个节点没有配置「测试用例」角色（或请求指定的角色不存在），请先在「角色与模型」页配置并检测".into(), vec![]);
    };
    let mut images = vec![];
    for (i, shot) in claimed.screenshots.iter().enumerate() {
        match base64::engine::general_purpose::STANDARD.decode(&shot.data_b64) {
            Ok(bytes) => images.push(Image { media_type: shot.content_type.clone(), bytes }),
            Err(_) => return fail(format!("第 {} 张截图解码失败", i + 1), vec![]),
        }
    }
    if images.is_empty() {
        return fail("请求里没有截图".into(), vec![]);
    }
    let input = Input { module: &claimed.module, doc: &claimed.doc, ui_links: &claimed.ui_links, images: &images, focus: &claimed.focus, reqs: &claimed.reqs, targets: &claimed.targets };
    let started = std::time::Instant::now();
    let id = claimed.id.to_string();
    let gateway = claimed.openai_grant.map(|grant| crate::openai_gateway(&cfg.platform_http, &cfg.node_token, cfg.node_id, grant));
    if role.source == ModelSource::OpenAiApi && gateway.is_none() {
        return fail(crate::NO_GRANT.into(), vec![]);
    }
    let call = |system: &'static str, prompt: String, imgs: Vec<Image>| {
        // 每一步各自计时：上一步用了多久不影响这一步；时限每次现读，参数配置改了下一步就生效
        let timeout = crate::params::casegen_timeout();
        let (source, model, effort) = (role.source, Some(role.default.model.clone()), role.default.effort.clone());
        let gateway = gateway.clone().filter(|_| source == ModelSource::OpenAiApi);
        async move {
            match gateway {
                Some(gateway) => gateway.text(system, &prompt, &imgs, timeout).await,
                None => generate(source, model, effort, timeout, system, &prompt, &imgs).await,
            }
        }
    };

    // 1. 大纲：继续生成时沿用服务端已有的，不重新出
    let mut outline: Vec<OutlineEntry> = claimed.outline.as_ref().and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    if outline.is_empty() {
        let outcome = call(casegen::outline_system(&claimed.targets), casegen::build_outline_prompt(&input), images.clone()).await;
        if outcome.quota_exhausted {
            tracing::warn!("测试用例角色额度用完，已停止，不换计费方式");
        }
        if let Some(reason) = outcome.failure {
            return fail(format!("出大纲失败：{reason}"), vec![]);
        }
        let items = match casegen::parse_outline(&outcome.text) {
            Ok(items) => items,
            Err(reason) => return fail(format!("出大纲失败：{reason}"), vec![]),
        };
        let body = json!({ "items": items.iter().map(|i| json!({"title": i.title, "scope": i.scope, "shots": i.shots, "reqs": i.reqs})).collect::<Vec<_>>() });
        if let Err(e) = put_json(cfg, client, &["api", "casegen-requests", &id, "outline"], &body, "大纲").await {
            return fail(format!("{e:#}"), vec![]);
        }
        outline = items.into_iter().enumerate().map(|(i, it)| OutlineEntry { no: i + 1, title: it.title, scope: it.scope, shots: it.shots, reqs: it.reqs, status: "pending".into() }).collect();
    }
    let titles: Vec<casegen::OutlineItem> = outline.iter().map(|e| casegen::OutlineItem { title: e.title.clone(), scope: e.scope.clone(), shots: e.shots.clone(), reqs: e.reqs.clone() }).collect();

    // 2. 一条一条生成，每条生成完立刻入库
    let (mut saved, mut rejected, mut full_doc) = (0usize, 0usize, 0usize);
    let mut briefs = vec![];
    for entry in outline.iter().filter(|e| e.status != "done") {
        let shot_nos: Vec<u32> = if entry.shots.is_empty() { (1..=images.len() as u32).collect() } else { entry.shots.iter().copied().filter(|n| *n >= 1 && (*n as usize) <= images.len()).collect() };
        let shot_nos = if shot_nos.is_empty() { (1..=images.len() as u32).collect() } else { shot_nos };
        let subset: Vec<Image> = shot_nos.iter().map(|n| images[*n as usize - 1].clone()).collect();
        if !claimed.reqs.is_empty() && casegen::pick_reqs(&entry.reqs, &claimed.reqs).is_empty() {
            full_doc += 1;
            tracing::info!("第 {} 条大纲没给出有效的需求编号，这一条按整份文档生成", entry.no);
        }
        let outcome = call(casegen::case_system(&claimed.targets), casegen::build_case_prompt(&input, &titles, entry.no, &shot_nos), subset).await;
        if outcome.quota_exhausted {
            tracing::warn!("测试用例角色额度用完，已停止，不换计费方式");
        }
        if let Some(reason) = outcome.failure {
            return fail(format!("第 {} 条「{}」：{reason}", entry.no, entry.title), briefs);
        }
        let path_no = entry.no.to_string();
        match put_json(cfg, client, &["api", "casegen-requests", &id, "cases", &path_no], &json!({ "text": outcome.text }), "用例").await {
            Ok(reply) => {
                if reply["saved"] == true {
                    saved += 1;
                    if let Ok(b) = serde_json::from_value::<BriefReply>(reply["case"].clone()) {
                        briefs.push(casegen::CaseBrief { code: b.code, title: b.title, preconditions: b.preconditions, steps: b.steps, expected: b.expected });
                    }
                } else {
                    // 这一条没通过服务端校验：记在大纲里，继续下一条
                    rejected += 1;
                    tracing::warn!("第 {} 条没通过校验：{}", entry.no, reply["reason"].as_str().unwrap_or(""));
                }
            }
            Err(e) => return fail(format!("第 {} 条「{}」回报失败：{e:#}", entry.no, entry.title), briefs),
        }
    }
    let whole = if full_doc > 0 { format!("，{full_doc} 条没给出需求编号、按整份文档生成") } else { String::new() };
    let note = format!("角色「{}」逐条生成完成：入库 {saved} 条{}{whole}，用时 {:.0} 秒", role.name, if rejected > 0 { format!("，{rejected} 条没通过校验") } else { String::new() }, started.elapsed().as_secs_f64());
    RunResult { ok: true, detail: note, briefs }
}

/// 回报生成结果。瞬时的网络错误和 5xx 重试（最多 3 次，间隔 1 秒、2 秒）；服务端明确拒绝不重试。返回服务端的回复正文。
async fn report(cfg: &CasegenConfig, client: &reqwest::Client, id: Uuid, ok: bool, detail: &str) -> anyhow::Result<serde_json::Value> {
    put_json(cfg, client, &["api", "casegen-requests", &id.to_string(), "result"], &json!({"ok": ok, "detail": detail}), "生成结果").await
}

async fn report_review(cfg: &CasegenConfig, client: &reqwest::Client, id: Uuid, ok: bool, detail: &str, reviews: &[casegen::ReviewItem]) -> anyhow::Result<()> {
    put_json(cfg, client, &["api", "casegen-requests", &id.to_string(), "review"], &json!({"ok": ok, "detail": detail, "reviews": reviews}), "复核意见").await.map(|_| ())
}

async fn put_json(cfg: &CasegenConfig, client: &reqwest::Client, segments: &[&str], body: &serde_json::Value, what: &str) -> anyhow::Result<serde_json::Value> {
    let target = url(cfg, segments)?;
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        match authed(cfg, client.put(target.clone())).json(body).send().await {
            Ok(response) if response.status() == StatusCode::OK => return Ok(response.json().await.unwrap_or(serde_json::Value::Null)),
            Ok(response) if response.status().is_server_error() => last = format!("平台返回 {}", response.status()),
            Ok(response) => bail!("回报{what}被平台拒绝：{}（{}）", response.status(), response.text().await.unwrap_or_default()),
            Err(error) => last = format!("连不上平台服务端：{error}"),
        }
    }
    bail!("回报{what}失败（已重试 3 次）：{last}")
}

/// 一直轮询。出错只记日志、下一轮再试，不退出。
pub async fn serve(cfg: CasegenConfig, interval: Duration) {
    let (generate, review) = (real_generate(), real_review());
    loop {
        match poll_once(&cfg, &generate, &review).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => tracing::warn!("处理用例生成请求出错：{error:#}"),
        }
        tokio::time::sleep(interval).await;
    }
}
