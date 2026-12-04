//! OpenAI API 执行员：节点自己跑工具循环，模型要什么设备工具就调本机的设备 MCP 服务。
//!
//! 卡住检测、步数上限、轨迹、高危动作拦截都在设备 MCP 服务里（规则 4、6），这里只是转手。
//! 账号密码仍然只有占位符经过模型。结果以设备服务写的 `trace.json` 为准。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};

use crate::codex_exec::events::{Summary, Tokens};
use crate::openai_node::Gateway;
use crate::prompts::{DEVICE_TOOLS, SYSTEM_PROMPT};

/// 历史里最多保留这么多张截图，更早的换成一句说明（控制费用）
const KEEP_IMAGES: usize = 2;
const OLD_IMAGE: &str = "（更早的截图已省略，需要时重新 observe）";

pub struct OpenAiExecOpts {
    pub gateway: Gateway,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mcp_command: PathBuf,
    pub mcp_env: BTreeMap<String, String>,
    pub max_turns: u32,
    pub timeout: Duration,
}

/// 把 MCP 的工具结果改成接口要的片段。
fn result_parts(result: &Value) -> Value {
    let parts: Vec<Value> = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| match c["type"].as_str() {
            Some("text") => Some(json!({ "type": "input_text", "text": c["text"] })),
            Some("image") => {
                let (mime, data) = (c["mimeType"].as_str()?, c["data"].as_str()?);
                Some(json!({ "type": "input_image", "image_url": format!("data:{mime};base64,{data}") }))
            }
            _ => None,
        })
        .collect();
    if parts.is_empty() { json!("（工具没有返回内容）") } else { Value::Array(parts) }
}

/// 只留最近几张截图。
fn drop_old_images(items: &mut [Value]) {
    let mut kept = 0;
    for item in items.iter_mut().rev() {
        let Some(parts) = item.get_mut("output").and_then(Value::as_array_mut) else { continue };
        for part in parts.iter_mut().rev() {
            if part["type"] == "input_image" {
                kept += 1;
                if kept > KEEP_IMAGES {
                    *part = json!({ "type": "input_text", "text": OLD_IMAGE });
                }
            }
        }
    }
}

fn function_tool(tool: &Value) -> Value {
    json!({ "type": "function", "name": tool["name"], "description": tool["description"], "parameters": tool["inputSchema"], "strict": false })
}

fn log_line(run_dir: &Path, line: &Value) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(run_dir.join("agent_log.jsonl")) {
        use std::io::Write as _;
        let _ = writeln!(f, "{line}");
    }
}

pub async fn run_executor(o: &OpenAiExecOpts, task_prompt: &str, run_dir: &Path) -> Summary {
    let started = Instant::now();
    let mut summary = Summary { model: o.model.clone(), effort: o.effort.clone(), ..Summary::default() };
    let mut tokens = Tokens { input: 0, output: 0, cache_read: 0, reasoning_output: 0 };
    let mut cost = 0.0;
    match tokio::time::timeout(o.timeout, drive(o, task_prompt, run_dir, &mut summary, &mut tokens, &mut cost)).await {
        Ok(Ok(())) => {}
        Ok(Err(why)) => summary.error = Some(why),
        Err(_) => {
            summary.timed_out = true;
            summary.error = Some(format!("超过时限 {} 秒", o.timeout.as_secs()));
        }
    }
    summary.tokens = Some(tokens);
    summary.wall_s = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    log_line(run_dir, &json!({ "t": summary.wall_s, "kind": "openai_result", "model": summary.model, "turns": summary.num_turns, "tool_calls": summary.tool_calls, "cost_usd": cost, "error": summary.error }));
    summary
}

async fn drive(o: &OpenAiExecOpts, task_prompt: &str, run_dir: &Path, summary: &mut Summary, tokens: &mut Tokens, cost: &mut f64) -> Result<(), String> {
    let mut command = tokio::process::Command::new(&o.mcp_command);
    command.envs(&o.mcp_env).kill_on_drop(true);
    let transport = TokioChildProcess::new(command).map_err(|e| format!("启动设备服务失败：{e}"))?;
    let device = ().serve(transport).await.map_err(|e| format!("连接设备服务失败：{e}"))?;
    let listed = device.list_all_tools().await.map_err(|e| format!("读取设备工具失败：{e}"))?;
    let tools: Vec<Value> = listed
        .iter()
        .filter(|t| DEVICE_TOOLS.contains(&t.name.as_ref()))
        .map(|t| function_tool(&serde_json::to_value(t).expect("可序列化")))
        .collect();
    let mut items = vec![json!({ "role": "user", "content": task_prompt })];
    let mut nudged = false;
    while summary.num_turns < o.max_turns {
        summary.num_turns += 1;
        drop_old_images(&mut items);
        let reply = o.gateway.turn(SYSTEM_PROMPT, &items, &tools).await.map_err(|e| {
            summary.quota_exhausted = e.out_of_quota();
            e.to_string()
        })?;
        tokens.input += reply["usage"]["input_tokens"].as_u64().unwrap_or(0);
        tokens.output += reply["usage"]["output_tokens"].as_u64().unwrap_or(0);
        *cost += reply["cost_usd"].as_f64().unwrap_or(0.0);
        let output = reply["output"].as_array().cloned().unwrap_or_default();
        let calls: Vec<Value> = output.iter().filter(|i| i["type"] == "function_call").cloned().collect();
        items.extend(output);
        if calls.is_empty() {
            if nudged {
                return Err("模型没有调用工具就停了，用例没有正常结束".into());
            }
            nudged = true;
            items.push(json!({ "role": "user", "content": "请继续用设备工具完成用例，结束时必须调用 finish。" }));
            continue;
        }
        for call in calls {
            let name = call["name"].as_str().unwrap_or_default().to_string();
            let call_id = call["call_id"].clone();
            if !DEVICE_TOOLS.contains(&name.as_str()) {
                return Err(format!("模型调用了不在白名单内的工具 {name}"));
            }
            summary.tool_calls += 1;
            log_line(run_dir, &json!({ "kind": "openai_tool", "tool": name }));
            let result = match serde_json::from_str::<serde_json::Map<String, Value>>(call["arguments"].as_str().unwrap_or("{}")) {
                Err(_) => json!("参数不是合法的 JSON 对象"),
                Ok(arguments) => {
                    let result = device
                        .call_tool(CallToolRequestParams::new(name.clone()).with_arguments(arguments))
                        .await
                        .map_err(|e| format!("设备工具 {name} 调用失败：{e}"))?;
                    let result = serde_json::to_value(result).expect("可序列化");
                    if result["content"].as_array().into_iter().flatten().any(|c| c["type"] == "image") {
                        summary.image_results += 1;
                    }
                    result_parts(&result)
                }
            };
            let finished = name == "finish" && result[0]["text"].as_str().is_some_and(|t| t.starts_with("已结束"));
            items.push(json!({ "type": "function_call_output", "call_id": call_id, "output": result }));
            if finished {
                let _ = device.cancel().await;
                return Ok(());
            }
        }
    }
    Err(format!("模型来回超过 {} 轮仍没有结束", o.max_turns))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 只保留最近两张截图_工具结果转成接口片段() {
        let shot = result_parts(&json!({ "content": [{ "type": "text", "text": "页面" }, { "type": "image", "mimeType": "image/jpeg", "data": "AA==" }] }));
        assert_eq!(shot[1]["image_url"], "data:image/jpeg;base64,AA==");
        let mut items: Vec<Value> = (0..4).map(|i| json!({ "type": "function_call_output", "call_id": i.to_string(), "output": shot })).collect();
        drop_old_images(&mut items);
        let images: Vec<bool> = items.iter().map(|i| i["output"][1]["type"] == "input_image").collect();
        assert_eq!(images, [false, false, true, true]);
        assert_eq!(items[0]["output"][0]["text"], "页面", "文字保留");
    }
}
