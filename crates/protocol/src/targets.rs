//! 用例运行在哪一端。库里 `test_cases.platforms`、`runs.target` 存的就是这里的编码。

use serde::{Deserialize, Serialize};

/// 网页端的入口：App 里内嵌的网页，或手机浏览器打开链接。
pub const WEB_IN_APP: &str = "in_app";
pub const WEB_URL: &str = "url";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    AndroidApp,
    IosApp,
    AndroidWeb,
    IosWeb,
}

impl Target {
    pub const ALL: [Target; 4] = [Target::AndroidApp, Target::IosApp, Target::AndroidWeb, Target::IosWeb];

    pub fn code(self) -> &'static str {
        match self {
            Target::AndroidApp => "android_app",
            Target::IosApp => "ios_app",
            Target::AndroidWeb => "android_web",
            Target::IosWeb => "ios_web",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Target::AndroidApp => "安卓 App",
            Target::IosApp => "iOS App",
            Target::AndroidWeb => "安卓网页",
            Target::IosWeb => "iOS 网页",
        }
    }

    pub fn is_web(self) -> bool {
        matches!(self, Target::AndroidWeb | Target::IosWeb)
    }

    pub fn is_ios(self) -> bool {
        matches!(self, Target::IosApp | Target::IosWeb)
    }

    /// 认一个写法：编码、中文名，以及以前的 android / ios / h5 / browser 等。
    /// 第二项是旧写法隐含的网页入口（h5 是 App 内，browser 是链接）。
    pub fn parse(word: &str) -> Option<(Target, Option<&'static str>)> {
        let w: String = word.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
        Some(match w.as_str() {
            "android_app" | "安卓app" | "android" | "app" => (Target::AndroidApp, None),
            "ios_app" | "iosapp" | "ios" => (Target::IosApp, None),
            "android_web" | "安卓网页" => (Target::AndroidWeb, None),
            "ios_web" | "ios网页" => (Target::IosWeb, None),
            "h5" | "mweb" | "m-web" => (Target::AndroidWeb, Some(WEB_IN_APP)),
            "browser" | "web" | "pc" | "浏览器" => (Target::AndroidWeb, Some(WEB_URL)),
            _ => return None,
        })
    }
}

/// 库里或 YAML 里的 platforms 归一成端列表（固定顺序、不重复）；认不出任何一个就按安卓 App。
pub fn targets_of(platforms: &[String]) -> Vec<Target> {
    let mut out: Vec<Target> = platforms.iter().filter_map(|p| Target::parse(p).map(|t| t.0)).collect();
    out.sort();
    out.dedup();
    if out.is_empty() {
        out.push(Target::AndroidApp);
    }
    out
}

/// 旧写法里隐含的网页入口
pub fn implied_entry(platforms: &[String]) -> Option<&'static str> {
    platforms.iter().find_map(|p| Target::parse(p).and_then(|t| t.1))
}

pub fn codes(targets: &[Target]) -> Vec<String> {
    targets.iter().map(|t| t.code().to_string()).collect()
}

pub fn labels(targets: &[Target]) -> String {
    targets.iter().map(|t| t.label()).collect::<Vec<_>>().join("、")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 旧写法归到四个端() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(targets_of(&p(&["android"])), [Target::AndroidApp]);
        assert_eq!(targets_of(&p(&[])), [Target::AndroidApp]);
        assert_eq!(targets_of(&p(&["看不懂"])), [Target::AndroidApp]);
        assert_eq!(targets_of(&p(&["ios", "Android", "ios_app"])), [Target::AndroidApp, Target::IosApp]);
        assert_eq!((targets_of(&p(&["h5"])), implied_entry(&p(&["h5"]))), (vec![Target::AndroidWeb], Some(WEB_IN_APP)));
        assert_eq!((targets_of(&p(&["browser"])), implied_entry(&p(&["browser"]))), (vec![Target::AndroidWeb], Some(WEB_URL)));
        assert_eq!(Target::parse("iOS 网页").unwrap().0, Target::IosWeb);
        for t in Target::ALL {
            assert_eq!(Target::parse(t.code()).unwrap().0, t);
            assert_eq!(Target::parse(t.label()).unwrap().0, t);
        }
    }
}
