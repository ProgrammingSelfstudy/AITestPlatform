//! Gemini（agy）当执行员：挂上设备 MCP 服务，按用例步骤操作真机。
//!
//! 和 Codex 执行员（[`crate::codex_exec`]）的分工一样：**卡住检测、步数上限、高危拦截、轨迹都在设备服务里**，
//! 这里只负责拉起 agy、限制它只能调设备工具、把结果整理成同样的 [`Summary`]，让节点后面的判定流程不用区分来源。
//!
//! 和 Codex 的差别：
//! - agy 没有逐条事件的卡住信号（`agy_cli` 只有总时限），所以这里没有「卡住后续跑」，只有整体超时；
//!   设备服务自己的卡住检测（重复动作）和步数上限照常生效。
//! - agy 做完容易不收尾、去读文件，提示词里写死「只能用 device 工具、必须 finish」（[`AGY_RULES`]）。
//! - 白名单之外的调用（含被 agy 自己拒绝的）都记进错误里，执行员的结论不能当作可信证据。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use crate::agy_cli::{self, AgyOpts, Failure, McpServer, Outcome};
use crate::codex_exec::command::SECRETS_ENV;
use crate::codex_exec::events::{Summary, Tokens};
use crate::prompts::{DEVICE_TOOLS, SYSTEM_PROMPT};

/// agy 专用约束：它做完最后一步后会去读文件而不收尾（实测），这里明确写死。
pub const AGY_RULES: &str = "\n\n## 额外规则（必须遵守）\n- 你只能调用 device 服务里的工具，不能读文件、不能执行命令、不能访问网络。截图已经通过 observe 的返回内容给你了，不需要也不允许再去读取任何文件。\n- 做完最后一步、确认达到预期后，**必须调用 device/finish** 结束，不要再做别的事。";

pub struct AgyExecOpts {
    /// agy 的调用参数：模型、挂的 MCP 服务、白名单、总时限
    pub agy: AgyOpts,
    /// 脱敏清单的内容（JSON）。设备服务读完就删文件，所以执行前由这里用内存里的内容写一份（0600），结束后删掉
    pub secrets_json: Option<String>,
}

impl AgyExecOpts {
    /// `mcp_env` 是设备服务的环境变量（序列号、轨迹目录、步数上限、脱敏清单路径等）。
    pub fn new(model: Option<String>, mcp_command: PathBuf, mcp_env: BTreeMap<String, String>, timeout: Duration) -> Self {
        Self {
            agy: AgyOpts {
                model,
                mcp: vec![McpServer { name: "device".into(), command: mcp_command, env: mcp_env }],
                allowed_tools: DEVICE_TOOLS.iter().map(|t| ("device".to_string(), t.to_string())).collect(),
                total_timeout: timeout,
                ..AgyOpts::default()
            },
            secrets_json: None,
        }
    }

    fn secrets_path(&self) -> Option<PathBuf> {
        self.agy.mcp.iter().find_map(|m| m.env.get(SECRETS_ENV)).map(PathBuf::from)
    }

    /// 启动 agy 前把脱敏清单文件写出来（设备服务读完即删，所以每次执行前都要补）。
    fn refresh_secrets(&self) -> std::io::Result<()> {
        use std::io::Write as _;
        let (Some(path), Some(json)) = (self.secrets_path(), &self.secrets_json) else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
            f.write_all(json.as_bytes())?;
        }
        #[cfg(not(unix))]
        std::fs::write(&path, json)?;
        Ok(())
    }

    /// 执行结束后清掉可能还留着的脱敏清单（比如 agy 没来得及拉起设备服务）。
    fn remove_secrets(&self) {
        if let Some(path) = self.secrets_path() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 给 agy 的完整提示词：执行员系统提示词 + 任务提示词 + agy 专用约束。
pub fn compose_prompt(task_prompt: &str) -> String {
    format!("{SYSTEM_PROMPT}\n\n{task_prompt}{AGY_RULES}")
}

/// 把 agy 的一次调用结果整理成和 Codex 执行员同样的 [`Summary`]。
pub fn summarize(out: &Outcome) -> Summary {
    let mut s = Summary {
        model: out.model.clone(),
        effort: None, // agy 的模型名里已经带推理强度
        tool_calls: u32::try_from(out.tool_calls.len()).unwrap_or(u32::MAX),
        wall_s: (out.wall_s * 10.0).round() / 10.0,
        tokens: out.usage.as_ref().map(|u| Tokens { input: u.input_tokens, output: u.output_tokens, cache_read: 0, reasoning_output: 0 }),
        ..Summary::default()
    };
    let mut problems: Vec<String> = vec![];
    match &out.failure {
        None => {}
        Some(Failure::Quota(m)) => {
            s.quota_exhausted = true;
            problems.push(m.clone());
        }
        Some(Failure::Timeout { secs }) => {
            s.timed_out = true;
            problems.push(format!("整体超时（{secs}s）"));
        }
        Some(Failure::Exit { code }) => {
            s.exit_code = *code;
            problems.push(format!("agy 异常退出（退出码 {}）", code.map_or_else(|| "未知".to_string(), |c| c.to_string())));
        }
        Some(Failure::Auth(m) | Failure::Spawn(m) | Failure::Result(m)) => problems.push(m.clone()),
        Some(Failure::NoResult) => problems.push("agy 正常结束但没有给出 result 事件".into()),
    }
    if !out.violations.is_empty() {
        problems.push(format!("越出白名单：{}", out.violations.join("；")));
    }
    if !out.denied.is_empty() {
        problems.push(format!("被拒绝的动作：{}", out.denied.join("、")));
    }
    if !problems.is_empty() {
        s.error = Some(problems.join("；"));
    }
    s
}

/// 跑一次 agy 执行员。结果以设备服务写的 `trace.json` 为准；这里的 [`Summary`] 只记用量、耗时和错误。
pub async fn run_executor(o: &AgyExecOpts, task_prompt: &str, run_dir: &Path) -> Summary {
    if let Err(e) = o.refresh_secrets() {
        return Summary { error: Some(format!("写脱敏清单失败：{e}")), ..Summary::default() };
    }
    let out = agy_cli::run(&o.agy, &compose_prompt(task_prompt)).await;
    o.remove_secrets();
    let s = summarize(&out);
    // 和 Codex 执行员一样留一份 agent_log.jsonl：只记工具名，不记参数（参数里可能有路径或用例内容）
    let calls: Vec<String> = out.tool_calls.iter().map(|c| c.mcp.as_ref().map_or_else(|| c.tool.clone(), |(srv, t)| format!("{srv}/{t}"))).collect();
    let line = json!({ "t": s.wall_s, "kind": "agy_result", "model": s.model, "tool_calls": calls, "conversation_id": out.conversation_id, "error": s.error });
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(run_dir.join("agent_log.jsonl")) {
        use std::io::Write as _;
        let _ = writeln!(f, "{line}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agy_cli::{ToolCall, Usage};

    fn call(tool: &str) -> ToolCall {
        ToolCall { tool: "call_mcp_tool".into(), mcp: Some(("device".into(), tool.into())) }
    }

    #[test]
    fn 正常结束_整理成和_codex_一样的摘要() {
        let out = Outcome {
            model: Some("gemini-4-neon-high".into()),
            tool_calls: vec![call("observe"), call("tap"), call("finish")],
            usage: Some(Usage { input_tokens: 10, output_tokens: 5, total_tokens: 15 }),
            wall_s: 116.94,
            ..Outcome::default()
        };
        let s = summarize(&out);
        assert_eq!((s.tool_calls, s.wall_s, s.error.clone(), s.quota_exhausted, s.timed_out), (3, 116.9, None, false, false));
        assert_eq!(s.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(s.tokens, Some(Tokens { input: 10, output: 5, cache_read: 0, reasoning_output: 0 }));
    }

    #[test]
    fn 额度用完和超时单独标出来_原始原因不丢() {
        let quota = summarize(&Outcome { failure: Some(Failure::Quota("agy 的额度用完或被限流".into())), ..Outcome::default() });
        assert!(quota.quota_exhausted && quota.error.as_deref() == Some("agy 的额度用完或被限流"));
        let timeout = summarize(&Outcome { failure: Some(Failure::Timeout { secs: 600 }), ..Outcome::default() });
        assert!(timeout.timed_out && timeout.error.as_deref().unwrap().contains("600"));
        let exit = summarize(&Outcome { failure: Some(Failure::Exit { code: Some(2) }), ..Outcome::default() });
        assert_eq!(exit.exit_code, Some(2));
    }

    #[test]
    fn 白名单之外的调用和被拒绝的动作都写进错误() {
        let out = Outcome {
            tool_calls: vec![ToolCall { tool: "read_file".into(), mcp: None }],
            violations: vec!["调用了不在白名单内的工具 read_file".into()],
            denied: vec!["read_file".into()],
            ..Outcome::default()
        };
        let err = summarize(&out).error.unwrap();
        assert!(err.contains("越出白名单") && err.contains("read_file") && err.contains("被拒绝的动作"));
    }

    #[test]
    fn 提示词带专用约束_只放行设备工具() {
        let p = compose_prompt("## 用例 X");
        assert!(p.contains("必须调用 device/finish") && p.contains("不能读文件") && p.contains("## 用例 X"));
        let o = AgyExecOpts::new(Some("m".into()), "/bin/true".into(), BTreeMap::new(), Duration::from_secs(60));
        assert_eq!(o.agy.allowed_tools.len(), DEVICE_TOOLS.len());
        assert!(o.agy.allowed_tools.iter().all(|(srv, _)| srv == "device"));
        assert!(o.agy.allowed_tools.iter().any(|(_, t)| t == "finish"));
    }

    #[test]
    fn 脱敏清单被设备服务读完删掉后_执行前能补回来_结束后清掉() {
        let dir = std::env::temp_dir().join(format!("hafa-agy-sec-{}", std::process::id()));
        let path = dir.join(".secrets").join("run.json");
        let env: BTreeMap<String, String> = [(SECRETS_ENV.to_string(), path.to_string_lossy().into_owned())].into();
        let mut o = AgyExecOpts::new(None, "/bin/true".into(), env, Duration::from_secs(60));
        o.secrets_json = Some(r#"[["v","{{account.password}}"]]"#.to_string());
        o.refresh_secrets().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"[["v","{{account.password}}"]]"#);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "只有本人可读");
        }
        std::fs::remove_file(&path).unwrap();
        o.refresh_secrets().unwrap();
        assert!(path.exists());
        o.remove_secrets();
        assert!(!path.exists(), "执行结束后不留明文");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
