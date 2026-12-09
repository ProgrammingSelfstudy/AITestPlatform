//! agy 执行员的端到端测试：用假 agy 脚本（只会按剧本吐流式事件）跑完整的 `run_executor`。
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use agent::agy_exec::{run_executor, AgyExecOpts};
use serde_json::{json, Value};

struct Fake {
    dir: PathBuf,
    opts: AgyExecOpts,
}

impl Fake {
    fn new(name: &str, events: &[Value]) -> Self {
        let dir = std::env::temp_dir().join(format!("hafa-agyexec-{}-{name}", std::process::id()));
        let real_home = dir.join("real_home");
        fs::create_dir_all(real_home.join(".gemini/antigravity-cli")).unwrap();
        fs::write(real_home.join(".gemini/antigravity-cli/marker"), "状态").unwrap();
        fs::create_dir_all(dir.join("run")).unwrap();
        let text: String = events.iter().map(|e| format!("{e}\n")).collect();
        fs::write(dir.join("events.jsonl"), text).unwrap();
        let script = dir.join("agy.sh");
        fs::write(&script, "set -u\ncat > \"$0.stdin\"\ncat \"$(dirname \"$0\")/events.jsonl\"\n").unwrap();
        let secrets = dir.join("run").join(".secrets").join("r.json");
        let env: BTreeMap<String, String> = [("HAFA_SECRETS_FILE".to_string(), secrets.to_string_lossy().into_owned())].into();
        let mut opts = AgyExecOpts::new(Some("假模型".into()), "/opt/mcp-device".into(), env, Duration::from_secs(20));
        opts.agy.bin = "/bin/sh".into();
        opts.agy.pre_args = vec![script.to_string_lossy().into()];
        opts.agy.real_home = Some(real_home);
        opts.secrets_json = Some(r#"[["明文密码","{{account.password}}"]]"#.into());
        Self { dir, opts }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn init() -> Value {
    json!({"event": "init", "init": {"model": "假命令行报告的模型", "cwd": "/x", "tools": ["call_mcp_tool"], "permission_mode": "request-review"}})
}
fn tool(index: i64, name: &str, server: &str, tool: &str) -> Value {
    json!({"event": "step_update", "step_update": {"conversation_id": "c1", "step_index": index, "state": "DONE", "step_type": "tool", "tool_name": name, "tool_info": {"name": name, "parameters": {"ServerName": server, "ToolName": tool}}}})
}
fn read_file(index: i64) -> Value {
    json!({"event": "step_update", "step_update": {"conversation_id": "c1", "step_index": index, "state": "DONE", "step_type": "tool", "tool_name": "read_file", "tool_info": {"name": "read_file", "parameters": {"AbsolutePath": "/etc/hosts"}}}})
}
fn result(status: &str, denied: &[&str]) -> Value {
    let mut r = json!({"conversation_id": "c1", "status": status, "response": "完成", "usage": {"input_tokens": 100, "output_tokens": 20, "total_tokens": 150}});
    if !denied.is_empty() {
        r["denied_actions"] = json!(denied.iter().map(|a| json!({"action": a})).collect::<Vec<_>>());
    }
    json!({"event": "result", "result": r})
}

#[tokio::test]
async fn 正常收尾_摘要完整_提示词带约束_脱敏清单用完即清_日志只记工具名() {
    let fake = Fake::new("ok", &[init(), tool(1, "call_mcp_tool", "device", "observe"), tool(2, "call_mcp_tool", "device", "tap"), tool(3, "call_mcp_tool", "device", "finish"), result("SUCCESS", &[])]);
    let run_dir = fake.dir.join("run");
    let s = run_executor(&fake.opts, "## 用例 X\n点一下", &run_dir).await;
    assert_eq!((s.tool_calls, s.error.clone(), s.quota_exhausted, s.timed_out), (3, None, false, false), "{s:?}");
    assert_eq!(s.model.as_deref(), Some("假命令行报告的模型"));
    assert_eq!(s.tokens.as_ref().map(|t| (t.input, t.output)), Some((100, 20)));
    // 提示词走标准输入：带执行员系统提示词、任务和 agy 专用约束
    let stdin = fs::read_to_string(fake.dir.join("agy.sh.stdin")).unwrap();
    assert!(stdin.contains("## 用例 X") && stdin.contains("必须调用 device/finish") && stdin.contains("测试执行员"), "{stdin}");
    // 脱敏清单执行前写了、结束后不留明文
    assert!(!run_dir.join(".secrets").join("r.json").exists());
    assert!(!stdin.contains("明文密码"), "明文不能进提示词");
    let log = fs::read_to_string(run_dir.join("agent_log.jsonl")).unwrap();
    assert!(log.contains("device/observe") && log.contains("device/finish") && !log.contains("明文密码"));
}

#[tokio::test]
async fn 越权调用和被拒绝的动作如实记进错误() {
    let fake = Fake::new("violation", &[init(), tool(1, "call_mcp_tool", "device", "observe"), read_file(2), result("SUCCESS", &["read_file"])]);
    let s = run_executor(&fake.opts, "任务", &fake.dir.join("run")).await;
    let err = s.error.expect("必须记错误");
    assert!(err.contains("越出白名单") && err.contains("read_file") && err.contains("被拒绝的动作"), "{err}");
    assert_eq!(s.tool_calls, 2);
}

#[tokio::test]
async fn 额度用完单独标出来() {
    let fake = Fake::new("quota", &[init(), json!({"event": "result", "result": {"conversation_id": "c1", "status": "ERROR", "error": "RESOURCE_EXHAUSTED: usage limit"}})]);
    let s = run_executor(&fake.opts, "任务", &fake.dir.join("run")).await;
    assert!(s.quota_exhausted, "{s:?}");
}
