use std::path::PathBuf;

use anyhow::{bail, Context};
use node::real::{RealConfig, RealExecutor, SetupMode};
use node::{run, AdbDevices, NoExecutor, NodeConfig, Only};
use reqwest::Url;
use tracing_subscriber::EnvFilter;

/// `node gen-script <run编号> [--app-info <app_info.yaml>]`：为本节点上一次通过的执行生成回归脚本候选并上传归档。
/// 显式触发而不是每次通过都自动跑：它会花发起人的 Claude 会员额度（规则 9），由人决定哪次值得固化。
async fn gen_script(args: &[String]) -> anyhow::Result<()> {
    const USAGE: &str = "用法：node gen-script <run编号> [--app-info <app_info.yaml>] [--fix-from <被拒绝的脚本编号>]";
    let (run, mut rest) = args.split_first().context(USAGE)?;
    let run_id: uuid::Uuid = run.parse().context("run 编号必须是 UUID")?;
    let mut fix_from = None;
    if let [head @ .., flag, id] = rest && flag == "--fix-from" {
        fix_from = Some(id.parse::<uuid::Uuid>().context("--fix-from 的脚本编号必须是 UUID")?);
        rest = head;
    }
    let ui_map = match rest {
        [] => serde_json::Value::Null,
        [flag, file] if flag == "--app-info" => {
            let text = std::fs::read_to_string(file).with_context(|| format!("无法读取应用知识 {file}"))?;
            let yaml: serde_json::Value = serde_yaml_ng::from_str(&text).context("应用知识不是有效的 YAML")?;
            yaml.get("ui_map").cloned().unwrap_or(serde_json::Value::Null)
        }
        _ => bail!("{USAGE}"),
    };
    let token = std::env::var("NODE_TOKEN").unwrap_or_default();
    if token.is_empty() {
        bail!("请先设置环境变量 NODE_TOKEN（和服务端一致的节点接入令牌）");
    }
    let ws = std::env::var("PLATFORM_WS").unwrap_or_else(|_| "ws://127.0.0.1:8080/ws/node".into());
    let state_dir = PathBuf::from(std::env::var("NODE_STATE_DIR").unwrap_or_else(|_| "data/node".into()));
    let node_id = node::load_node_id(&state_dir).context("没有找到本节点的 node_id：节点还没有连过服务端，或 NODE_STATE_DIR 不对")?;
    node::load_node_secret(&state_dir);
    let cfg = node::scriptgen_run::GenConfig {
        platform_http: platform_http(&ws, std::env::var("NODE_ALLOW_INSECURE").is_ok_and(|v| v == "1"))?,
        node_token: token,
        node_id,
        runs_dir: std::env::var("HAFA_RUNS_DIR").unwrap_or_else(|_| "data/runs".into()).into(),
        claude: agent::claude_cli::ClaudeOpts::default(),
        ui_map,
        fix_from,
    };
    match node::scriptgen_run::generate_and_upload(&cfg, run_id).await? {
        node::scriptgen_run::Outcome::Created { id, version } => {
            println!("已归档为版本 {version}（脚本 {id}，状态：候选）。候选还要自检通过才能获准，目前还没有自动自检");
        }
        node::scriptgen_run::Outcome::Existing { id, version } => {
            println!("同样内容之前已经归档为版本 {version}（脚本 {id}），没有新增");
        }
    }
    Ok(())
}

/// 自检和回归共用的配置：真实执行配置加上要用的那台设备。
/// 序列号取 `--serial`，没给就取 `HAFA_DEVICE_ALLOW`（只有一台时）。
fn check_config(serial: Option<String>) -> anyhow::Result<node::selfcheck_run::CheckConfig> {
    let allow: Vec<String> = std::env::var("HAFA_DEVICE_ALLOW").unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let serial = match serial {
        Some(serial) => serial,
        None if allow.len() == 1 => allow[0].clone(),
        None => bail!("没有指定设备：加 --serial，或让 HAFA_DEVICE_ALLOW 只含一台设备"),
    };
    let token = std::env::var("NODE_TOKEN").unwrap_or_default();
    if token.is_empty() {
        bail!("请先设置环境变量 NODE_TOKEN（和服务端一致的节点接入令牌）");
    }
    let ws = std::env::var("PLATFORM_WS").unwrap_or_else(|_| "ws://127.0.0.1:8080/ws/node".into());
    let state_dir = PathBuf::from(std::env::var("NODE_STATE_DIR").unwrap_or_else(|_| "data/node".into()));
    let node_id = node::load_node_id(&state_dir).context("没有找到本节点的 node_id：节点还没有连过服务端，或 NODE_STATE_DIR 不对")?;
    node::load_node_secret(&state_dir);
    let real = real_config(&NodeConfig::new(ws, token, state_dir))?.context("需要 HAFA_PYTHON 等真实执行配置")?;
    Ok(node::selfcheck_run::CheckConfig {
        platform_http: real.platform_http.clone(),
        node_token: real.node_token.clone(),
        node_id,
        python: real.python.clone(),
        automation_dir: real.automation_dir.clone(),
        audio_dir: real.audio_dir.clone(),
        state_dir: real.state_dir.clone(),
        package: real.package.clone(),
        activity: real.activity.clone(),
        bottom_shift: real.bottom_shift.get(&serial).copied().unwrap_or(0),
        serial,
        timeout: std::time::Duration::from_secs(15 * 60),
        work_dir: std::env::temp_dir().join("hafa_selfcheck"),
    })
}

/// 试跑的配置：真实执行配置，手机不固定（每次用领到的那台），带上设备白名单和各手机的底部偏移。
fn trial_config() -> anyhow::Result<node::trial_poll::TrialConfig> {
    let allow: Vec<String> = std::env::var("HAFA_DEVICE_ALLOW").unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let token = std::env::var("NODE_TOKEN").unwrap_or_default();
    if token.is_empty() {
        bail!("请先设置环境变量 NODE_TOKEN（和服务端一致的节点接入令牌）");
    }
    let ws = std::env::var("PLATFORM_WS").unwrap_or_else(|_| "ws://127.0.0.1:8080/ws/node".into());
    let state_dir = PathBuf::from(std::env::var("NODE_STATE_DIR").unwrap_or_else(|_| "data/node".into()));
    let node_id = node::load_node_id(&state_dir).context("还没有 node_id：节点还没有连过服务端")?;
    node::load_node_secret(&state_dir);
    let real = real_config(&NodeConfig::new(ws, token, state_dir))?.context("需要 HAFA_PYTHON 等真实执行配置")?;
    Ok(node::trial_poll::TrialConfig {
        platform_http: real.platform_http.clone(),
        node_token: real.node_token.clone(),
        node_id,
        python: real.python.clone(),
        automation_dir: real.automation_dir.clone(),
        audio_dir: real.audio_dir.clone(),
        state_dir: real.state_dir.clone(),
        package: real.package.clone(),
        activity: real.activity.clone(),
        bottom_shift: real.bottom_shift.clone().into_iter().collect(),
        allow,
        timeout: std::time::Duration::from_secs(15 * 60),
        work_dir: std::env::temp_dir().join("hafa_trial"),
    })
}

/// `node self-check <脚本编号> [--serial <设备序列号>]`：在本节点的真机上自检一条候选脚本。
/// 不花模型额度，但会占用这台手机：先确认节点没有正在这台手机上跑任务。
/// 没有账号租约，手机上要已经登录好目标账号。
async fn self_check(args: &[String]) -> anyhow::Result<()> {
    const USAGE: &str = "用法：node self-check <脚本编号> [--serial <设备序列号>]";
    let (script, rest) = args.split_first().context(USAGE)?;
    let script_id: uuid::Uuid = script.parse().context("脚本编号必须是 UUID")?;
    let serial = match rest {
        [flag, serial] if flag == "--serial" => Some(serial.clone()),
        [] => None,
        _ => bail!("{USAGE}"),
    };
    let cfg = check_config(serial)?;
    println!("开始在设备 {} 上自检，会占用这台手机，请确认节点没有在它上面跑任务", cfg.serial);
    let (outcome, detail) = node::selfcheck_run::self_check(&cfg, script_id).await?;
    match outcome {
        node::selfcheck_run::Outcome::Passed => println!("自检通过：{detail}\n脚本状态已改为「自检通过」，获准要由人来决定"),
        node::selfcheck_run::Outcome::Rejected => println!("自检失败，脚本已标记为「已拒绝」。原始输出：\n{detail}"),
    }
    Ok(())
}

/// `node heal <脚本编号> [--serial <设备序列号>] [--app-info <app_info.yaml>]`：已获准脚本回归失败后做自愈分诊。
/// 会花发起人的 Claude 会员额度，也会占用这台手机重跑一遍脚本取新证据，所以显式触发。
async fn heal(args: &[String]) -> anyhow::Result<()> {
    const USAGE: &str = "用法：node heal <脚本编号> [--serial <设备序列号>] [--app-info <app_info.yaml>]";
    let (script, mut rest) = args.split_first().context(USAGE)?;
    let script_id: uuid::Uuid = script.parse().context("脚本编号必须是 UUID")?;
    let (mut serial, mut ui_map) = (None, serde_json::Value::Null);
    while let [flag, value, tail @ ..] = rest {
        match flag.as_str() {
            "--serial" => serial = Some(value.clone()),
            "--app-info" => {
                let text = std::fs::read_to_string(value).with_context(|| format!("无法读取应用知识 {value}"))?;
                let yaml: serde_json::Value = serde_yaml_ng::from_str(&text).context("应用知识不是有效的 YAML")?;
                ui_map = yaml.get("ui_map").cloned().unwrap_or(serde_json::Value::Null);
            }
            _ => bail!("{USAGE}"),
        }
        rest = tail;
    }
    if !rest.is_empty() {
        bail!("{USAGE}");
    }
    let cfg = node::heal_run::HealConfig {
        check: check_config(serial)?,
        runs_dir: std::env::var("HAFA_RUNS_DIR").unwrap_or_else(|_| "data/runs".into()).into(),
        claude: agent::claude_cli::ClaudeOpts::default(),
        ui_map,
    };
    println!("开始自愈分诊脚本 {script_id}：会在设备 {} 上重跑一遍取新证据，并调用 Claude 会员命令行", cfg.check.serial);
    let report = node::heal_run::heal_script(&cfg, script_id).await?;
    match (report.verdict, report.healed) {
        (agent::scriptgen::HealVerdict::LocatorBroken, Some((id, version))) => {
            println!("定位失效：已归档修复候选版本 {version}（脚本 {id}）。原获准版本没有动；候选要自检通过、再由人获准（先下线旧版本）才会被回归使用。\n依据：{}", report.reason);
        }
        (agent::scriptgen::HealVerdict::BusinessBug, _) => println!("业务行为错误：脚本没有改，失败的回归记录保留，请按缺陷处理。\n依据：{}", report.reason),
        _ => println!("分不清，交人工判断：脚本没有改，失败的回归记录保留。\n原因：{}", report.reason),
    }
    Ok(())
}

/// `node regress <用例编号> [--project <项目>] [--target <端>] [--serial <设备序列号>]`：用该用例当前已获准的脚本版本在本节点真机上回归，
/// 结果记到平台。失败是回归的结论，如实记录，不改脚本状态。会占用这台手机。
async fn regress(args: &[String]) -> anyhow::Result<()> {
    const USAGE: &str = "用法：node regress <用例编号> [--project <项目，默认 hafa>] [--target <端，默认 android_app；iOS 网页是 ios_web>] [--serial <设备序列号>]";
    let (case_code, mut rest) = args.split_first().context(USAGE)?;
    let (mut project, mut serial, mut target) = ("hafa".to_string(), None, "android_app".to_string());
    while let [flag, value, tail @ ..] = rest {
        match flag.as_str() {
            "--project" => project = value.clone(),
            "--target" => target = value.clone(),
            "--serial" => serial = Some(value.clone()),
            _ => bail!("{USAGE}"),
        }
        rest = tail;
    }
    if !rest.is_empty() {
        bail!("{USAGE}");
    }
    let cfg = check_config(serial)?;
    println!("开始在设备 {} 上回归 {project} 的 {case_code}，会占用这台手机，请确认节点没有在它上面跑任务", cfg.serial);
    let outcome = node::regress_run::regress(&cfg, &project, case_code, &target).await?;
    if outcome.passed {
        println!("回归通过（脚本版本 {}）：{}", outcome.version, outcome.detail);
    } else {
        println!("回归失败（脚本版本 {}），已如实记录。可能是产品退化，也可能是脚本随界面改版失效，需要人判断。原始输出：\n{}", outcome.version, outcome.detail);
        std::process::exit(1);
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("gen-script") {
        return gen_script(&args[1..]).await;
    }
    if args.first().map(String::as_str) == Some("self-check") {
        return self_check(&args[1..]).await;
    }
    if args.first().map(String::as_str) == Some("heal") {
        return heal(&args[1..]).await;
    }
    if args.first().map(String::as_str) == Some("regress") {
        return regress(&args[1..]).await;
    }

    // 令牌必须显式给出；不写日志
    let token = std::env::var("NODE_TOKEN").unwrap_or_default();
    if token.is_empty() {
        bail!("请先设置环境变量 NODE_TOKEN（和服务端一致的节点接入令牌）");
    }
    let url = std::env::var("PLATFORM_WS").unwrap_or_else(|_| "ws://127.0.0.1:8080/ws/node".into());
    let state_dir = PathBuf::from(std::env::var("NODE_STATE_DIR").unwrap_or_else(|_| "data/node".into()));

    tracing::info!("执行节点启动，连接 {url}");
    let cfg = NodeConfig::new(url, token, state_dir);
    // HAFA_DEVICE_ALLOW=序列号,序列号：只让这些设备参与（账号不能同时登在两台手机上时用）
    let allow: Vec<String> = std::env::var("HAFA_DEVICE_ALLOW").unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if !allow.is_empty() {
        tracing::info!("设备白名单：{allow:?}");
    }
    // 用例生成不需要设备：只要连得上平台就接页面发起的生成请求，用本机「测试用例」角色的模型生成
    {
        let (ws, state_dir, token) = (cfg.url.clone(), cfg.state_dir.clone(), cfg.token.clone());
        let allow_insecure = std::env::var("NODE_ALLOW_INSECURE").is_ok_and(|v| v == "1");
        tokio::spawn(async move {
            // node_id 要等节点第一次连上服务端才有，所以拿不到时隔几秒重试
            let (platform, node_id) = loop {
                let attempt = platform_http(&ws, allow_insecure)
                    .and_then(|url| node::load_node_id(&state_dir).map(|id| (url, id)).context("还没有 node_id"));
                match attempt {
                    Ok(found) => break found,
                    Err(error) => {
                        tracing::info!("暂时不能接收用例生成请求，稍后重试：{error:#}");
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            };
            node::load_node_secret(&state_dir);
            tracing::info!("接收页面发起的用例生成请求");
            node::casegen_run::serve(node::casegen_run::CasegenConfig { platform_http: platform, node_token: token, node_id, state_dir }, std::time::Duration::from_secs(5)).await;
        });
    }
    // 配了 HAFA_PYTHON（Hafa 定制脚本）或 HAFA_MCP_BIN（通用纯 Rust 模式）即具备真实执行能力；否则领到任务只会如实报受阻
    match real_config(&cfg)? {
        Some(rc) => {
            tracing::info!("真实执行器已启用（模式：{:?}，应用：{}/{}）", rc.setup_mode, rc.package, rc.activity);
            // 配置了 Python 自动化脚本就接页面发起的试跑（录制用例）：手机由页面指定，不要求只有一台
            if !rc.python.is_empty() {
                tokio::spawn(async {
                    let trial = loop {
                        match trial_config() {
                            Ok(trial) => break trial,
                            Err(error) => {
                                tracing::info!("暂时不能接收页面发起的试跑，稍后重试：{error:#}");
                                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                            }
                        }
                    };
                    tracing::info!("接收页面发起的试跑（录制用例）");
                    node::trial_poll::serve(trial, std::time::Duration::from_secs(3)).await;
                });
            }
            // 配置了 Python 自动化脚本就接页面发起的回归：每台在线设备（adb 手机、已启动的 iOS 模拟器）各开一个轮询，
            // 服务端只把这台设备能跑的端（以及指定了这台设备的请求）派给它。设了 HAFA_DEVICE_ALLOW 时只用名单里的设备（安卓和模拟器一样）。
            // 设备拔掉或模拟器关掉后停掉它的轮询；连续两轮都看不到才停，列设备出错的那轮不算，免得一次抖动打断正在跑的回归
            if !rc.python.is_empty() {
                let allow = allow.clone();
                tokio::spawn(async move {
                    let allowed = |s: &String| allow.is_empty() || allow.contains(s);
                    let mut polling: std::collections::HashMap<String, (tokio::task::JoinHandle<()>, u8)> = std::collections::HashMap::new();
                    loop {
                        let android = match device::list_devices().await {
                            Ok(list) => Some(list.into_iter().filter(|d| d.state == "device").map(|d| d.serial).filter(|s| allowed(s)).collect::<Vec<_>>()),
                            Err(e) => {
                                tracing::warn!("列设备失败：{e}");
                                None
                            }
                        };
                        let complete = android.is_some();
                        let mut serials = android.unwrap_or_default();
                        serials.extend(device::ios_sim::list_booted().await.into_iter().map(|s| s.udid).filter(|s| allowed(s)));
                        if complete {
                            polling.retain(|serial, (handle, misses)| {
                                if serials.contains(serial) {
                                    *misses = 0;
                                    return true;
                                }
                                *misses += 1;
                                if *misses < 2 {
                                    return true;
                                }
                                tracing::info!("设备 {serial} 已不在线，停止接收它的回归");
                                handle.abort();
                                false
                            });
                        }
                        for serial in serials {
                            if polling.contains_key(&serial) {
                                continue;
                            }
                            match check_config(Some(serial.clone())) {
                                Ok(check) => {
                                    tracing::info!("接收页面发起的回归，设备 {serial}");
                                    let handle = tokio::spawn(node::regress_poll::serve(check, std::time::Duration::from_secs(5)));
                                    polling.insert(serial, (handle, 0));
                                }
                                // node_id 要等节点第一次连上服务端才有：下一轮再试
                                Err(error) => tracing::info!("暂时不能接收页面发起的回归，稍后重试：{error:#}"),
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    }
                });
            } else {
                tracing::info!("未配置 HAFA_PYTHON（通用模式），不接收页面发起的 pytest 脚本回归");
            }
            tokio::select! {
                r = run(cfg, Only { inner: AdbDevices::default(), serials: allow }, RealExecutor(rc)) => r?,
                _ = tokio::signal::ctrl_c() => tracing::info!("收到退出信号，节点停止"),
            }
        }
        None => {
            tracing::warn!("没有配置 HAFA_PYTHON 或 HAFA_MCP_BIN，节点没有执行能力");
            tokio::select! {
                r = run(cfg, Only { inner: AdbDevices::default(), serials: allow }, NoExecutor) => r?,
                _ = tokio::signal::ctrl_c() => tracing::info!("收到退出信号，节点停止"),
            }
        }
    }
    Ok(())
}

/// 是否回环地址（本机直连，明文不出机器）。
fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// 由节点连接地址推导平台 HTTP 基址。`wss://` → `https://`。
/// 明文 `ws://` 只允许回环地址：令牌、节点密钥和账号明文都走这条链路，跨机必须加密；
/// 确有内网明文需求时显式设 `NODE_ALLOW_INSECURE=1`。
fn platform_http(ws: &str, allow_insecure: bool) -> anyhow::Result<Url> {
    let mut url = Url::parse(ws).context("PLATFORM_WS 不是合法的地址")?;
    if !matches!(url.scheme(), "ws" | "wss") || url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
        bail!("PLATFORM_WS 必须是无用户信息的 ws:// 或 wss:// 地址");
    }
    if url.scheme() == "ws" && !is_loopback(&url) && !allow_insecure {
        bail!("PLATFORM_WS 不是本机地址，必须用 wss://（令牌和账号凭证会经过这条连接）；内网确需明文请设置 NODE_ALLOW_INSECURE=1");
    }
    let http = if url.scheme() == "wss" { "https" } else { "http" };
    url.set_scheme(http).map_err(|_| anyhow::anyhow!("无法推导平台 HTTP 地址"))?;
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// 解析屏幕分辨率 `宽x高`（如 `1080x2400`）。
fn parse_screen(raw: &str) -> anyhow::Result<(i32, i32)> {
    let (w, h) = raw.trim().split_once(['x', 'X']).ok_or_else(|| anyhow::anyhow!("HAFA_SCREEN 格式是 宽x高（如 1080x2400）"))?;
    let (w, h): (i32, i32) = (w.trim().parse().context("HAFA_SCREEN 宽度必须是正整数")?, h.trim().parse().context("HAFA_SCREEN 高度必须是正整数")?);
    if w <= 0 || h <= 0 {
        bail!("HAFA_SCREEN 宽高必须大于 0");
    }
    Ok((w, h))
}

/// 环境变量：
/// - 通用模式：设 `HAFA_MCP_BIN`（可选 `HAFA_SETUP_MODE=generic`、`HAFA_APP_PACKAGE`、`HAFA_APP_ACTIVITY`、`HAFA_SCREEN`、`HAFA_APP_INFO`、`HAFA_HINTS=0`），
///   无需 Python 和测试音频即可跑任意 Android App；
/// - Hafa 脚本模式：设 `HAFA_PYTHON`、`HAFA_AUTOMATION_DIR`、`HAFA_MCP_BIN`（`HAFA_AUDIO_DIR` 可不配：不配就跳过测试音频和音乐库）；
/// - 公共：设 `HAFA_RUNS_DIR`、`HAFA_BOTTOM_SHIFTS`（如 `15064060=-84`）、`HAFA_EVIDENCE_BIN`（配置后启用独立判定）。
fn real_config(node: &NodeConfig) -> anyhow::Result<Option<RealConfig>> {
    real_config_with(node, |k| std::env::var(k).ok().filter(|v| !v.is_empty()), |p| std::fs::read_to_string(p))
}

fn real_config_with(
    node: &NodeConfig,
    get: impl Fn(&str) -> Option<String>,
    read_file: impl Fn(&str) -> std::io::Result<String>,
) -> anyhow::Result<Option<RealConfig>> {
    let python = get("HAFA_PYTHON");
    let mcp_bin = get("HAFA_MCP_BIN");
    let mode = match get("HAFA_SETUP_MODE").as_deref().map(str::to_lowercase).as_deref() {
        Some("generic") => SetupMode::Generic,
        Some("hafa") | None if python.is_some() => SetupMode::HafaScript,
        None if mcp_bin.is_some() => SetupMode::Generic,
        None => return Ok(None),
        Some("hafa") => bail!("HAFA_SETUP_MODE=hafa 必须同时设置 HAFA_PYTHON"),
        Some(other) => bail!("未知的 HAFA_SETUP_MODE：{other}（只能是 generic 或 hafa）"),
    };
    let need = |k: &str| get(k).ok_or_else(|| anyhow::anyhow!("启用真实执行必须设置 {k}"));
    let mcp_bin = PathBuf::from(need("HAFA_MCP_BIN")?);
    let (python, automation_dir, audio_dir) = match mode {
        SetupMode::HafaScript => (
            need("HAFA_PYTHON")?,
            PathBuf::from(need("HAFA_AUTOMATION_DIR")?),
            // 音频目录可以不配：不配就不推测试音频、不准备音乐库，登录和开播照常做
            get("HAFA_AUDIO_DIR").map(PathBuf::from).unwrap_or_default(),
        ),
        SetupMode::Generic => (
            python.unwrap_or_default(),
            get("HAFA_AUTOMATION_DIR").map(PathBuf::from).unwrap_or_default(),
            get("HAFA_AUDIO_DIR").map(PathBuf::from).unwrap_or_default(),
        ),
    };
    let app_info = match get("HAFA_APP_INFO") {
        Some(path) => read_file(&path).with_context(|| format!("读取 HAFA_APP_INFO 失败：{path}"))?,
        None => String::new(),
    };
    let package = get("HAFA_APP_PACKAGE").unwrap_or_else(|| "com.hafa.pikka".into());
    let activity = get("HAFA_APP_ACTIVITY").unwrap_or_else(|| "com.hafa.pikka.MainActivity".into());
    let screen = match get("HAFA_SCREEN") {
        Some(raw) => parse_screen(&raw)?,
        None => (720, 1600),
    };
    let hafa_hints = match get("HAFA_HINTS").as_deref() {
        Some("0" | "false" | "FALSE") => false,
        Some("1" | "true" | "TRUE") => true,
        _ => package == "com.hafa.pikka",
    };
    let mut shifts = std::collections::HashMap::new();
    for kv in get("HAFA_BOTTOM_SHIFTS").unwrap_or_default().split(',').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').ok_or_else(|| anyhow::anyhow!("HAFA_BOTTOM_SHIFTS 格式是 序列号=偏移,..."))?;
        shifts.insert(k.trim().to_string(), v.trim().parse()?);
    }
    Ok(Some(RealConfig {
        codex_enabled: false,
        platform_http: platform_http(&node.url, get("NODE_ALLOW_INSECURE").is_some_and(|v| v == "1"))?,
        node_token: node.token.clone(),
        setup_mode: mode,
        hafa_hints,
        python,
        automation_dir,
        audio_dir,
        state_dir: std::env::temp_dir().join("hafa_node_state"),
        runs_dir: get("HAFA_RUNS_DIR").unwrap_or_else(|| "data/runs".into()).into(),
        mcp_bin,
        evidence_bin: get("HAFA_EVIDENCE_BIN").unwrap_or_default().into(),
        package,
        activity,
        bottom_shift: shifts,
        screen,
        app_info,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 从节点连接地址推导平台_http_基址() {
        let base = platform_http("ws://127.0.0.1:9000/ws/node?param=value", false).unwrap();
        assert_eq!(base.as_str(), "http://127.0.0.1:9000/");
    }

    #[test]
    fn wss_推导为_https() {
        assert_eq!(platform_http("wss://ci.example.com/ws/node", false).unwrap().as_str(), "https://ci.example.com/");
    }

    #[test]
    fn 跨机明文被拒绝_本机和显式放行除外() {
        assert!(platform_http("ws://192.168.1.5:8080/ws/node", false).is_err());
        assert!(platform_http("ws://ci.example.com/ws/node", false).is_err());
        assert!(platform_http("ws://localhost:8080/ws/node", false).is_ok());
        assert!(platform_http("ws://[::1]:8080/ws/node", false).is_ok());
        assert!(platform_http("ws://192.168.1.5:8080/ws/node", true).is_ok(), "显式放行");
        assert!(platform_http("http://127.0.0.1/ws/node", false).is_err());
    }

    #[test]
    fn 通用模式不依赖python和音频且支持自定义包名和屏幕() {
        let node = NodeConfig::new("ws://127.0.0.1:8080/ws/node".into(), "tok".into(), PathBuf::from("data/node"));
        let env = std::collections::HashMap::from([
            ("HAFA_MCP_BIN", "/bin/mcp-device"),
            ("HAFA_APP_PACKAGE", "com.example.shop"),
            ("HAFA_APP_ACTIVITY", ".MainActivity"),
            ("HAFA_SCREEN", "1080x2400"),
        ]);
        let cfg = real_config_with(&node, |k| env.get(k).map(|v| (*v).to_string()), |_| Ok(String::new())).unwrap().unwrap();
        assert_eq!(cfg.setup_mode, SetupMode::Generic);
        assert_eq!((cfg.package.as_str(), cfg.activity.as_str()), ("com.example.shop", ".MainActivity"));
        assert_eq!(cfg.screen, (1080, 2400));
        assert!(!cfg.hafa_hints, "非 Hafa 包名默认不注入 Hafa 房间坐标");
        assert!(cfg.python.is_empty() && cfg.app_info.is_empty());
    }

    #[test]
    fn 屏幕分辨率解析校验() {
        assert_eq!(parse_screen("1080x2400").unwrap(), (1080, 2400));
        assert!(parse_screen("0x1600").is_err());
        assert!(parse_screen("bad").is_err());
    }
}
