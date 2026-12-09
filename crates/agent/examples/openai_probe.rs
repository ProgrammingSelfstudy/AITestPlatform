//! 用平台自己的客户端真调一次 OpenAI（或中转）接口，看 Key、地址、模型能不能用。会花很少的额度。
//! 用法：cargo run -p agent --example openai_probe -- <模型名> [推理强度]
//! Key 和地址从 ~/.config/hafa/ 读；不输出 Key。

use std::time::{Duration, Instant};

use agent::openai_api::{respond, Ask, OpenAiKey, DEFAULT_BASE_URL};

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let model = args.next().expect("要给模型名");
    let effort = args.next();
    let dir = std::path::PathBuf::from(std::env::var_os("HOME").expect("没有 HOME")).join(".config/hafa");
    let key = OpenAiKey::new(&std::fs::read_to_string(dir.join("openai.key")).expect("读不到 openai.key")).expect("Key 内容不对");
    let url = std::fs::read_to_string(dir.join("openai.base_url")).map_or_else(|_| DEFAULT_BASE_URL.to_string(), |u| u.trim().to_string());
    assert!(url.starts_with("https://"), "接口地址必须是 https");
    println!("地址 {url}  模型 {model}  强度 {}", effort.as_deref().unwrap_or("默认"));
    let ask = Ask { model: &model, effort: effort.as_deref(), instructions: "这是连通性测试。", input: "1+1 等于几？只回答数字。", max_output_tokens: 4000 };
    let started = Instant::now();
    match respond(&url, &key, &ask, Duration::from_secs(300)).await {
        Ok(r) => println!("成功，用时 {:.1} 秒\n回答：{}\n用量：输入 {}，输出 {}", started.elapsed().as_secs_f64(), r.text.trim(), r.usage.input_tokens, r.usage.output_tokens),
        Err(f) => println!("失败，用时 {:.1} 秒\n类别 {:?}，计费 {:?}\n{}", started.elapsed().as_secs_f64(), f.kind, f.billing, f.detail),
    }
}
