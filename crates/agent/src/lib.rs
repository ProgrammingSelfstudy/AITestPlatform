//! 模型调用层。本机会员走命令行子进程；API Key 路径只有 [`openai_api`]（服务端调用）和以后的 DeepSeek（规则 1）：
//! - Claude：`claude` 命令行（本机 Claude 会员登录）→ [`claude_cli`]
//! - GPT：`codex exec`（本机 ChatGPT 登录）→ 后续接入
//!
//! 共同约束：启动子进程前必须剔除会绕过会员登录的环境变量；额度用完要暂停并如实上报，
//! 不自动换计费方式；卡住要能被检测并杀掉，不依赖模型自觉。

pub mod admin;
pub mod group;
pub mod agy_cli;
pub mod agy_exec;
pub mod apps;
pub mod casegen;
pub mod claude_cli;
pub mod codex_exec;
pub mod judge;
pub mod openai_api;
pub mod openai_exec;
pub mod openai_node;
pub mod probe;
pub mod prompts;
pub mod scriptcheck;
pub mod scriptgen;
