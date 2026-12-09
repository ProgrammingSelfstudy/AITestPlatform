//! 最小验证：让 Gemini（agy）挂上设备 MCP 服务，只做一段**不需要账号密码**的导航，
//! 看它能不能看懂截图、操作手机，并给出耗时。不是平台功能，只是探针。
//!
//! 用法：cargo run -p agent --example agy_device_probe -- <设备序列号> <设备工具二进制> <模型名> <运行目录>
use std::collections::BTreeMap;
use std::time::Duration;

use agent::agy_cli::{self, AgyOpts, McpServer};
use agent::prompts::{build_task_prompt, generic_device_hints, AppKnowledge, DEVICE_TOOLS, SYSTEM_PROMPT};
use protocol::{CaseExpected, CaseSpec};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (serial, mcp_bin, model, run_dir) = (&args[1], &args[2], &args[3], &args[4]);
    std::fs::create_dir_all(run_dir).expect("创建运行目录");

    let env: BTreeMap<String, String> = [
        ("HAFA_SERIAL", serial.as_str()), ("HAFA_RUN_DIR", run_dir.as_str()), ("HAFA_CASE_ID", "PROBE"), ("HAFA_MAX_STEPS", "30"),
        ("HAFA_MODEL", model.as_str()), ("HAFA_APP_PACKAGE", "com.hafa.pikka"), ("HAFA_APP_ACTIVITY", "com.hafa.pikka.MainActivity"),
        ("HAFA_BOTTOM_SHIFT", "0"), ("HAFA_DEVICE_RETRY", "3"), ("HAFA_STUCK_N", "3"), ("HAFA_STUCK_KEEP", "6"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    let opts = AgyOpts {
        model: Some(model.clone()),
        mcp: vec![McpServer { name: "device".into(), command: mcp_bin.into(), env }],
        allowed_tools: DEVICE_TOOLS.iter().map(|t| ("device".to_string(), t.to_string())).collect(),
        total_timeout: Duration::from_secs(600),
        ..AgyOpts::default()
    };

    let case = CaseSpec {
        code: "PROBE".into(),
        title: "探针：从登录页进入邮箱登录页（不输入任何内容）".into(),
        preconditions: vec!["App 已启动，停在登录页（Welcome to Hafa）。".into()],
        steps: vec![
            "在登录页点击「Email Login」。".into(),
            "如果弹出「User agreement and privacy policy」，点击「I agree」。".into(),
            "确认进入「Email Login」页，看到「Enter your email」和「Password」输入框后，**不要输入任何内容**，调用 finish 结束。".into(),
        ],
        expected: vec![CaseExpected { idx: 1, text: "进入「Email Login」页，显示邮箱输入框、密码框和「Login」按钮。".into() }],
        data: serde_json::json!({}),
    };
    // agy 专用约束：它做完后会去读文件而不收尾，这里明确写死
    let agy_rules = "\n\n## 额外规则（必须遵守）\n- 你只能调用 device 服务里的工具，不能读文件、不能执行命令、不能访问网络。截图已经通过 observe 的返回内容给你了，不需要也不允许再去读取任何文件。\n- 做完最后一步、确认达到预期后，**必须调用 device/finish** 结束，不要再做别的事。";
    let prompt = format!("{SYSTEM_PROMPT}\n\n{}{agy_rules}", build_task_prompt(&case, &AppKnowledge::default(), &generic_device_hints(720, 1604, 0)));

    let out = agy_cli::run(&opts, &prompt).await;
    println!("耗时：{:.1} 秒", out.wall_s);
    println!("模型：{:?}", out.model);
    println!("失败：{:?}", out.failure);
    println!("违规：{:?}  被拒绝：{:?}", out.violations, out.denied);
    println!("工具调用（共 {} 次）：", out.tool_calls.len());
    for (i, c) in out.tool_calls.iter().enumerate() {
        println!("  {}. {}", i + 1, c.mcp.as_ref().map(|(s, t)| format!("{s}/{t}")).unwrap_or_else(|| c.tool.clone()));
    }
    println!("最后一句：{}", out.text.chars().take(300).collect::<String>());
}
