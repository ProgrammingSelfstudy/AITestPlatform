//! 模块群聊：群、成员、消息、动作、档案。群聊全量存库，但永远不整段喂给模型（见 [`context`]）。
//!
//! - [`context`]：给某个成员拼一轮发言的输入包（按预算裁剪）。
//! - [`scheduler`]：数据库状态机，决定下一个谁说话；每次只有一个 AI 在发言。
//! - 发言用建群人自己节点上的角色（会员来源，规则 9），或服务端角色（OpenAI API，按发起人记账）。

pub(crate) mod api;
pub mod context;
pub mod engine;
pub mod reporting;
pub mod proposals;
pub mod requirements;
pub mod scheduler;
pub mod tasks;
pub mod walkthrough;

#[cfg(test)]
mod engine_tests;

#[cfg(test)]
pub(crate) mod tests;

/// 岗位的中文名（给模型和页面看）。
pub fn post_label(post: &str) -> &'static str {
    match post {
        "chair" => "主席",
        "lead" => "组长",
        "login_tester" => "登录测试员",
        "biz_tester" => "业务测试员",
        "reviewer" => "评审员",
        "analyst" => "需求分析员",
        _ => "成员",
    }
}

/// 编制模板配置项的编码 → 岗位。`biz_tester`、`biz_tester_2` 都是业务测试员。
pub fn roster_post(code: &str) -> Option<&'static str> {
    let base = match code.rsplit_once('_') {
        Some((base, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => base,
        _ => code,
    };
    ["lead", "login_tester", "biz_tester", "reviewer", "analyst"].into_iter().find(|p| *p == base)
}

/// 查东西的动作：结果带进这个成员的下一轮输入包。
pub const LOOKUPS: [&str; 3] = ["read_req", "search_chat", "read_case"];

/// 这个岗位能用哪些动作：分工、裁决、改档案、结束阶段只有组长能用；评审员不派活也不走查。
pub fn allowed_actions(post: &str) -> &'static [&'static str] {
    match post {
        // 提议（主席确认才执行）：组长提本群模块的生成用例、发起测试
        "lead" => &["ask_chairman", "rebut", "read_req", "search_chat", "read_case", "rule", "update_dossier", "close_stage", "request_walkthrough", "assign", "finish_task", "report", "escalate", "generate_cases", "run_tests"],
        "login_tester" | "biz_tester" => &["ask_chairman", "rebut", "read_req", "search_chat", "read_case", "request_walkthrough", "finish_task", "escalate"],
        // 需求分析员只提问题，问主席由组长汇总后统一问，免得一人一个阻塞问题把群卡住
        "analyst" => &["rebut", "read_req", "search_chat", "read_case"],
        _ => &["ask_chairman", "rebut", "read_req", "search_chat", "read_case", "escalate"],
    }
}

pub const STAGES: [&str; 8] = ["discover", "walkthrough", "questions", "assign", "review", "approve", "execute", "report"];

pub fn stage_label(stage: &str) -> &'static str {
    match stage {
        "discover" => "摸底",
        "walkthrough" => "走查",
        "questions" => "疑问清单",
        "assign" => "分工出用例",
        "review" => "互审",
        "approve" => "批准",
        "execute" => "执行",
        "report" => "汇报",
        _ => "未知阶段",
    }
}
