//! 把账号、密码等秘密值从要上报 / 落盘的文字里换成占位符（节点、设备服务共用）。

/// 换掉文字里的秘密值（`secrets` 是「值 → 占位符」）。规则（节点、设备服务、自检共用这一份）：
/// - 整串：不分大小写，全角标点（中文输入法把「.」「@」输成「。」「＠」）也认；
/// - 半截：页面上的账号常只显示 / 只回写了开头一段，所以**开头至少 [`MIN_FRAGMENT`] 个字符的前缀**也换；
///   不按空格切词，紧挨着引号、中文的也能换；只认前缀，不会把和邮箱域名重合的普通词（如 example）当成泄露。
/// 同一位置先换最长的；整串优先于别的值的前缀。
pub fn redact_text(text: &str, secrets: &[(String, String)]) -> String {
    // (要找的字符，已折叠成小写半角) → 占位符；整串先放，前缀不覆盖已有的整串
    let mut forms: Vec<(Vec<char>, &str)> = Vec::new();
    for (value, placeholder) in secrets.iter().filter(|(value, _)| !value.is_empty()) {
        forms.push((fold(value), placeholder.as_str()));
    }
    for (value, placeholder) in secrets.iter().filter(|(value, _)| !value.is_empty()) {
        let chars = fold(value);
        for n in MIN_FRAGMENT..chars.len() {
            let prefix = chars[..n].to_vec();
            if !forms.iter().any(|(f, _)| *f == prefix) {
                forms.push((prefix, placeholder.as_str()));
            }
        }
    }
    if forms.is_empty() {
        return text.to_owned();
    }
    // 稳定排序：等长时整串（先放进去的）在前
    forms.sort_by_key(|(f, _)| std::cmp::Reverse(f.len()));
    let original: Vec<char> = text.chars().collect();
    let folded: Vec<char> = original.iter().map(|&c| fold_char(c)).collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < original.len() {
        let hit = forms.iter().find(|(f, _)| folded.len() - i >= f.len() && folded[i..i + f.len()] == f[..]);
        match hit {
            Some((f, placeholder)) => {
                out.push_str(placeholder);
                i += f.len();
            }
            None => {
                out.push(original[i]);
                i += 1;
            }
        }
    }
    out
}

/// 一个字符折叠成「小写、半角」再比较：全角标点换成半角，ASCII 字母换成小写。
fn fold_char(c: char) -> char {
    let c = match c {
        '。' | '．' => '.',
        '＠' => '@',
        '＿' => '_',
        '－' => '-',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    };
    c.to_ascii_lowercase()
}

fn fold(text: &str) -> Vec<char> {
    text.chars().map(fold_char).collect()
}

/// 半截秘密值至少多长才换（太短会误伤普通词）
pub const MIN_FRAGMENT: usize = 6;


#[cfg(test)]
mod tests {
    use super::redact_text;

    #[test]
    fn 截断和大小写不同的账号也要脱敏() {
        let secrets = vec![("tester.one@example.com".to_string(), "{{account.username}}".to_string()), ("S3cretPass".to_string(), "{{account.password}}".to_string())];
        assert_eq!(redact_text("Tester.One@Example.com", &secrets), "{{account.username}}");
        assert_eq!(redact_text("tester.one@example.co", &secrets), "{{account.username}}");
        assert_eq!(redact_text("Hello tester.one@exa world", &secrets), "Hello {{account.username}} world");
        assert_eq!(redact_text("登录 s3cretpass", &secrets), "登录 {{account.password}}");
        assert_eq!(redact_text("Login Party Mine", &secrets), "Login Party Mine", "普通词不受影响");
        assert_eq!(redact_text("tester.one＠example。com", &secrets), "{{account.username}}", "中文输入法的全角变体");
    }

    #[test]
    fn 半截账号紧挨着引号和中文也要换() {
        let secrets = vec![("tester.one@example.com".to_string(), "{{account.username}}".to_string())];
        assert_eq!(redact_text(r#"{"value":"tester.one@ex"}"#, &secrets), r#"{"value":"{{account.username}}"}"#);
        assert_eq!(redact_text("账号tester.one@exa登录", &secrets), "账号{{account.username}}登录");
        assert_eq!(redact_text("['TESTER.ON', 'Password']", &secrets), "['{{account.username}}', 'Password']", "大写的半截也换");
    }

    #[test]
    fn 和账号片段重合的普通词不误伤() {
        let secrets = vec![("tester.one@example.com".to_string(), "{{account.username}}".to_string()), ("S3cretPass".to_string(), "{{account.password}}".to_string())];
        assert_eq!(redact_text("see example.com docs", &secrets), "see example.com docs", "域名部分不是前缀，不换");
        assert_eq!(redact_text("one teste here", &secrets), "one teste here", "短于 6 个字符的开头片段不换");
        assert_eq!(redact_text("", &secrets), "");
    }

    #[test]
    fn 整串优先于另一个值的前缀() {
        let secrets = vec![("qa@x.com-pass".to_string(), "{{account.password}}".to_string()), ("qa@x.com".to_string(), "{{account.username}}".to_string())];
        assert_eq!(redact_text("login qa@x.com pw qa@x.com-pass", &secrets), "login {{account.username}} pw {{account.password}}");
    }
}
