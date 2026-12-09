//! 把账号、密码等秘密值从要上报 / 落盘的文字里换成占位符（节点、设备服务共用）。

pub fn redact_text(text: &str, secrets: &[(String, String)]) -> String {
    let mut order: Vec<_> = secrets.iter().filter(|(value, _)| !value.is_empty()).collect();
    order.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    let replaced = order.iter().fold(text.to_owned(), |text, (value, placeholder)| replace_ignore_ascii_case(&text, value, placeholder));
    // 页面上显示的账号常被截断或换了大小写（输入框太窄只显示一部分）：
    // 一个词只要是某个秘密值的片段（至少 5 个字符），整个词也换成占位符
    replaced
        .split_inclusive(char::is_whitespace)
        .map(|chunk| {
            let word = chunk.trim_end();
            let tail = &chunk[word.len()..];
            let lower = fold_width(word).to_ascii_lowercase();
            match order.iter().find(|(value, _)| lower.chars().count() >= MIN_FRAGMENT && value.to_ascii_lowercase().contains(&lower)) {
                Some((_, placeholder)) => format!("{placeholder}{tail}"),
                None => chunk.to_string(),
            }
        })
        .collect()
}

/// 全角标点换成半角：中文输入法会把「.」「@」输成「。」「＠」，这些变体也要认出来。
fn fold_width(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '。' | '．' => '.',
            '＠' => '@',
            '＿' => '_',
            '－' => '-',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// 秘密值的片段至少多长才算泄露（太短会误伤普通词）
const MIN_FRAGMENT: usize = 5;

fn replace_ignore_ascii_case(text: &str, needle: &str, with: &str) -> String {
    let (hay, pat) = (text.to_ascii_lowercase(), needle.to_ascii_lowercase());
    if pat.is_empty() || !hay.contains(&pat) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (start, _) in hay.match_indices(&pat) {
        if start < last {
            continue;
        }
        out.push_str(&text[last..start]);
        out.push_str(with);
        last = start + pat.len();
    }
    out.push_str(&text[last..]);
    out
}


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
}
