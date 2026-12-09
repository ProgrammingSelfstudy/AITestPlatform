//! 设备 MCP 服务的可执行文件：经标准输入输出和 MCP 客户端（`claude` 命令行等）通信。
//! 注意：**stdout 是协议通道，日志只能写 stderr**。

use std::sync::Arc;

use anyhow::{bail, Context};
use device::api::DeviceApi;
use device::ios_sim::IosSim;
use device::Android;
use mcp_device::{DeviceServer, ServerConfig};
use rmcp::transport::stdio;
use rmcp::ServiceExt;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    // 操作哪台手机必须显式给出，不默认选第一台：两台手机并行时选错会装包 / 点错到别的设备上
    let serial = std::env::var("HAFA_SERIAL").unwrap_or_default();
    if serial.is_empty() {
        bail!("请设置环境变量 HAFA_SERIAL（要操作的设备序列号）");
    }
    let cfg = ServerConfig::from_env().map_err(anyhow::Error::msg)?;
    // 设备命令重试次数来自参数配置，由节点通过环境变量传进来；没给就用默认，写多大都不超过 3 次
    if let Some(n) = std::env::var("HAFA_DEVICE_RETRY").ok().and_then(|v| v.parse().ok()) {
        device::set_max_attempts(n);
    }
    tracing::info!(%serial, case = %cfg.case_id, max_steps = cfg.max_steps, "设备 MCP 服务启动");

    // HAFA_PLATFORM=ios_sim：HAFA_SERIAL 是模拟器的 udid，经 Appium 操作；其余都是 adb 上的安卓设备
    let dev: Arc<dyn DeviceApi> = if cfg.platform == "ios_sim" { Arc::new(IosSim::new(serial)) } else { Arc::new(Android::new(serial)) };
    let server = DeviceServer::new(dev, cfg).context("初始化轨迹目录失败")?;
    let service = server.serve(stdio()).await.context("MCP 服务启动失败")?;
    service.waiting().await.context("MCP 服务异常退出")?;
    Ok(())
}
