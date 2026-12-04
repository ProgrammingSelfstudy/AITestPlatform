//! 模块群聊：群、成员、消息、动作、档案。群聊全量存库，但永远不整段喂给模型（见 [`context`]）。
//!
//! - [`context`]：给某个成员拼一轮发言的输入包（按预算裁剪）。
//! - [`scheduler`]：数据库状态机，决定下一个谁说话；每次只有一个 AI 在发言。
//! - 发言用建群人自己节点上的角色（会员来源，规则 9），或服务端角色（OpenAI API，按发起人记账）。

pub(crate) mod api;
pub mod context;
pub mod engine;
pub mod scheduler;

#[cfg(test)]
mod engine_tests;

#[cfg(test)]
mod tests;

/// 岗位的中文名（给模型和页面看）。
pub fn post_label(post: &str) -> &'static str {
    match post {
        "chair" => "主席",
        "director" => "测试总监",
        "lead" => "组长",
        "login_tester" => "登录测试员",
        "biz_tester" => "业务测试员",
        "reviewer" => "评审员",
        _ => "成员",
    }
}

/// 这个岗位能用哪些动作：裁决和改档案只有组长、总监能用。
pub fn allowed_actions(post: &str) -> &'static [&'static str] {
    match post {
        "lead" | "director" => &["ask_chairman", "rebut", "rule", "update_dossier"],
        _ => &["ask_chairman", "rebut"],
    }
}
