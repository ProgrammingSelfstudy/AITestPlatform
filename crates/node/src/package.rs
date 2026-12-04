//! 任务指定的安卓测试包：下载 APK、核对包名、**先卸载再安装**（用户 2026-12-04 决定）。
//!
//! - 同一台手机上一个任务只装一次；换了任务（带包的）会重新装。
//! - 卸载会清掉手机上被测应用的登录态和本地数据，所以动手前先确认下载到的包**就是节点配置的被测应用**，
//!   对不上或读不出包名时什么都不做。
//! - 下载地址的查询串可能是签名令牌，不进日志和上报。安装、卸载失败把 adb 的原始输出给人看（规则 7）。

use std::path::{Path, PathBuf};
use std::time::Duration;

use protocol::AppPackage;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

const MAX_APK_BYTES: u64 = 1024 * 1024 * 1024;
const DOWNLOAD_TRIES: u64 = 3;

pub struct Tools {
    pub adb: PathBuf,
    /// 读 APK 包名用；没有就不敢卸载
    pub aapt2: Option<PathBuf>,
}

impl Tools {
    pub fn from_env() -> Self {
        let adb = std::env::var_os("HAFA_ADB").map_or_else(|| "adb".into(), PathBuf::from);
        let aapt2 = std::env::var_os("HAFA_AAPT2").map(PathBuf::from).or_else(|| {
            let sdk = std::env::var_os("ANDROID_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Android/sdk")))?;
            let mut found: Vec<PathBuf> = std::fs::read_dir(sdk.join("build-tools")).ok()?.flatten().map(|e| e.path().join("aapt2")).filter(|p| p.is_file()).collect();
            found.sort();
            found.pop()
        });
        Self { adb, aapt2 }
    }
}

async fn output(program: &Path, args: &[&str], limit: Duration) -> Result<(bool, String), String> {
    let mut cmd = Command::new(program);
    cmd.args(args).kill_on_drop(true);
    let name = program.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let out = tokio::time::timeout(limit, cmd.output()).await.map_err(|_| format!("{name} 超时（{} 秒）", limit.as_secs()))?.map_err(|e| format!("无法运行 {name}：{e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text.trim().chars().take(600).collect()))
}

async fn download(url: &str, to: &Path) -> Result<(), String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(900)).build().map_err(|e| format!("无法准备下载：{e}"))?;
    let mut last = String::new();
    for attempt in 0..DOWNLOAD_TRIES {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        match fetch(&client, url, to).await {
            Ok(()) => return Ok(()),
            Err((retry, why)) => {
                let _ = std::fs::remove_file(to);
                if !retry {
                    return Err(why);
                }
                last = why;
            }
        }
    }
    Err(format!("{last}（已重试 {DOWNLOAD_TRIES} 次）"))
}

/// 错误里的布尔值：还值不值得重试
async fn fetch(client: &reqwest::Client, url: &str, to: &Path) -> Result<(), (bool, String)> {
    let mut response = client.get(url).send().await.map_err(|e| (true, format!("下载测试包失败：{}", e.without_url())))?;
    let status = response.status();
    if !status.is_success() {
        return Err((status.is_server_error(), format!("下载测试包失败：服务器返回 {status}")));
    }
    let mut file = tokio::fs::File::create(to).await.map_err(|e| (false, format!("无法写入测试包：{e}")))?;
    let mut size = 0u64;
    let mut head: Vec<u8> = vec![];
    while let Some(chunk) = response.chunk().await.map_err(|e| (true, format!("下载测试包中断：{}", e.without_url())))? {
        size += chunk.len() as u64;
        if size > MAX_APK_BYTES {
            return Err((false, "测试包超过 1 GB，已停止下载".into()));
        }
        if head.len() < 2 {
            head.extend(chunk.iter().take(2 - head.len()));
        }
        file.write_all(&chunk).await.map_err(|e| (false, format!("无法写入测试包：{e}")))?;
    }
    file.flush().await.map_err(|e| (false, format!("无法写入测试包：{e}")))?;
    if head != b"PK" {
        return Err((false, "下载到的不是 APK 文件：链接要能直接下载 .apk，不能是下载页面".into()));
    }
    Ok(())
}

/// 保证这台手机上装的是本任务的测试包。返回给执行日志的说明。
pub async fn ensure_installed(tools: &Tools, state_dir: &Path, work_dir: &Path, serial: &str, package: &AppPackage, app_package: &str) -> Result<String, String> {
    if app_package.is_empty() {
        return Err("节点没有配置被测应用的包名，不能安装测试包".into());
    }
    let safe: String = serial.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let marker = state_dir.join("installed-packages").join(safe);
    let task = package.task_id.to_string();
    if std::fs::read_to_string(&marker).is_ok_and(|t| t == task) {
        return Ok("本任务的测试包已经装过，不重复安装".into());
    }
    let Some(aapt2) = &tools.aapt2 else {
        return Err("找不到 aapt2（Android build-tools），读不出安装包的包名，不敢卸载手机上的应用。请装 build-tools 或设置 HAFA_AAPT2".into());
    };
    let dir = work_dir.join("packages");
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法准备下载目录：{e}"))?;
    let apk = dir.join(format!("{task}.apk"));
    if !apk.is_file() {
        // 先下到临时文件，下完整了才改名：别的手机同时在跑也不会读到半个包
        let part = dir.join(format!("{task}.{}.part", uuid::Uuid::new_v4()));
        download(&package.url, &part).await?;
        std::fs::rename(&part, &apk).map_err(|e| format!("无法保存测试包：{e}"))?;
    }
    let apk_text = apk.to_string_lossy().into_owned();
    let (ok, name) = output(aapt2, &["dump", "packagename", &apk_text], Duration::from_secs(60)).await?;
    if !ok {
        return Err(format!("读不出安装包的包名，没有卸载任何东西。原始输出：{name}"));
    }
    if name != app_package {
        return Err(format!("安装包的包名是 {name}，节点配置的被测应用是 {app_package}，没有卸载任何东西"));
    }
    let _ = std::fs::remove_file(&marker);
    let long = Duration::from_secs(600);
    let (_, path) = output(&tools.adb, &["-s", serial, "shell", "pm", "path", app_package], Duration::from_secs(60)).await?;
    if path.contains("package:") {
        let (ok, text) = output(&tools.adb, &["-s", serial, "uninstall", app_package], long).await?;
        if !ok || !text.contains("Success") {
            return Err(format!("卸载旧版本失败。原始输出：{text}"));
        }
    }
    let (ok, text) = output(&tools.adb, &["-s", serial, "install", "-t", &apk_text], long).await?;
    if !ok || !text.contains("Success") {
        return Err(format!("安装测试包失败（旧版本已卸载，手机上现在没有这个应用）。原始输出：{text}"));
    }
    std::fs::create_dir_all(marker.parent().expect("有上级目录")).and_then(|()| std::fs::write(&marker, &task)).map_err(|e| format!("记录安装状态失败：{e}"))?;
    Ok(format!("已卸载旧版本并安装本任务的测试包（{app_package}）"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    struct Env {
        dir: PathBuf,
        tools: Tools,
        pkg: AppPackage,
    }

    /// 假 adb 把每次调用记到文件里；APK 预先放在下载目录，测试不联网
    fn env(apk_name: &str, install_reply: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("pkg_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("packages")).unwrap();
        let log = dir.join("adb.log");
        let adb = script(&dir, "adb", &format!("echo \"$3 $4\" >> {}\ncase \"$3\" in shell) echo package:/data/app/x.apk;; uninstall) echo Success;; install) echo '{install_reply}';; esac", log.display()));
        let aapt2 = script(&dir, "aapt2", &format!("echo {apk_name}"));
        let pkg = AppPackage { task_id: uuid::Uuid::new_v4(), url: "http://127.0.0.1:1/app.apk?token=secret".into() };
        std::fs::write(dir.join("packages").join(format!("{}.apk", pkg.task_id)), b"PK..").unwrap();
        Env { tools: Tools { adb, aapt2: Some(aapt2) }, dir, pkg }
    }

    impl Env {
        async fn run(&self, app: &str) -> Result<String, String> {
            ensure_installed(&self.tools, &self.dir, &self.dir, "SER-1", &self.pkg, app).await
        }
        fn calls(&self) -> String {
            std::fs::read_to_string(self.dir.join("adb.log")).unwrap_or_default()
        }
    }

    #[tokio::test]
    async fn 先卸载再安装_同一个任务只装一次() {
        let e = env("com.demo", "Success");
        assert!(e.run("com.demo").await.unwrap().contains("已卸载旧版本并安装"));
        let calls = e.calls();
        assert!(calls.find("uninstall com.demo").unwrap() < calls.find("install -t").unwrap(), "{calls}");
        assert!(e.run("com.demo").await.unwrap().contains("已经装过"));
        assert_eq!(e.calls(), calls, "第二次不碰手机");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[tokio::test]
    async fn 包名对不上或读不出_什么都不卸载() {
        let e = env("com.other", "Success");
        assert!(e.run("com.demo").await.unwrap_err().contains("没有卸载任何东西"));
        assert!(e.calls().is_empty());
        let mut no_tool = env("com.demo", "Success");
        no_tool.tools.aapt2 = None;
        assert!(no_tool.run("com.demo").await.unwrap_err().contains("aapt2"));
        assert!(no_tool.calls().is_empty());
        for e in [e, no_tool] {
            let _ = std::fs::remove_dir_all(&e.dir);
        }
    }

    #[tokio::test]
    async fn 安装失败给出原始输出_下次会重试安装() {
        let e = env("com.demo", "Failure [INSTALL_FAILED_X]");
        let why = e.run("com.demo").await.unwrap_err();
        assert!(why.contains("INSTALL_FAILED_X") && why.contains("现在没有这个应用") && !why.contains("secret"), "{why}");
        assert!(e.run("com.demo").await.is_err(), "没装成不能记成装过");
        let _ = std::fs::remove_dir_all(&e.dir);
    }
}
