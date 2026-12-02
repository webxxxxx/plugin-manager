//! 把 `configCheck` 的 stderr 翻成一句能行动的话：第几行、哪个字段、违背了
//! 哪条规则（#468）。
//!
//! 宿主不知道插件用什么解析器，能依靠的只有它打印到 stderr 的文本。这里认得
//! serde 家族（TOML / JSON）最常出现的几类拒绝：位置、上下文行、规则。认不
//! 出来就退回清理过的一行原文——宿主内部的 `config.tmp.<pid>` 路径不该出现在
//! 用户眼前，整段 stderr 也不该。

use std::path::Path;

/// 一条「插件拒绝这份配置」的人话版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// 插件解析器报告的行号，从 1 开始。
    line: Option<usize>,
    /// 那一行的原文（例如 `[[detect]]`），用来告诉用户改的是哪一段。
    context: Option<String>,
    /// 解析器给出的原因，已经去掉反引号和首尾空白。
    reason: String,
}

impl Refusal {
    /// 一行给用户看的拒绝理由。
    pub fn sentence(&self) -> String {
        let reason = self.rule_text();
        match self.line {
            Some(line) => {
                let context = self
                    .context
                    .as_deref()
                    .filter(|context| !context.is_empty())
                    .map(|context| format!(" {context}"))
                    .unwrap_or_default();
                format!("配置校验未通过：第 {line} 行{context}：{reason}")
            }
            None => format!("配置校验未通过：{reason}"),
        }
    }

    /// 原因按已知规则翻译；认不出的按原文给出。
    fn rule_text(&self) -> String {
        let reason = self.reason.trim();
        if reason.starts_with("missing field ") {
            return match quoted(reason) {
                Some(field) => format!("缺少必填字段 {field}"),
                None => "缺少必填字段".into(),
            };
        }
        if reason.starts_with("unknown field ") {
            let field = quoted(reason).unwrap_or("");
            let expected = strip_after(reason, "expected one of ").map(unquote_all);
            return match expected {
                Some(list) if !list.is_empty() => {
                    format!("不认识的字段 {field}（只接受 {list}）")
                }
                _ => format!("不认识的字段 {field}"),
            };
        }
        if let Some(rest) = strip_after(reason, "invalid type: ") {
            let got = before(rest, ',');
            let want = strip_after(rest, "expected ").unwrap_or("");
            return if want.is_empty() {
                format!("字段类型不对：现在是 {}", describe_type(got))
            } else {
                format!(
                    "字段类型不对：需要{}，现在是{}",
                    describe_type(want),
                    describe_type(got)
                )
            };
        }
        if let Some(rest) = strip_after(reason, "invalid value: ") {
            return format!("值不合法：{rest}");
        }
        if reason.starts_with("duplicate key ") || reason.starts_with("duplicate field ") {
            return match quoted(reason) {
                Some(field) => format!("字段重复：{field}"),
                None => "字段重复".into(),
            };
        }
        reason.to_string()
    }
}

/// 把一次校验失败的 stderr 变成一句话。
///
/// `candidate` 是宿主写给插件的临时配置文件；它出现在输出里时会被替换掉，
/// 因为那是实现的中间产物，不是用户能改的东西。
pub fn explain(stderr: &str, candidate: &Path) -> String {
    let text = scrub(stderr, candidate);
    match parse(&text) {
        Some(refusal) => refusal.sentence(),
        None => match first_meaningful_line(&text) {
            Some(line) => format!("配置校验未通过：{line}"),
            None => "配置校验未通过：插件拒绝了这个配置，但没有说明原因".into(),
        },
    }
}

/// 从清理过的输出里认出位置、上下文与原因。
fn parse(text: &str) -> Option<Refusal> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    let (position_at, line) = lines
        .iter()
        .enumerate()
        .find_map(|(index, line)| position(line).map(|(number, _column)| (index, number)))?;
    let mut reason = String::new();
    let mut context = None;
    for line in lines.iter().skip(position_at + 1) {
        let trimmed = line.trim();
        if let Some(snippet) = snippet(trimmed) {
            context = Some(snippet);
            continue;
        }
        if trimmed
            .chars()
            .all(|character| character == '^' || character == '|')
        {
            continue;
        }
        reason = trimmed.to_string();
    }
    if reason.is_empty() {
        // A single-line parser (serde_json) puts the reason on the position line
        // itself: "expected value at line 3 column 5".
        let position_line = lines[position_at].trim();
        let head = position_line.split(" at line ").next().unwrap_or("").trim();
        if !head.is_empty() {
            reason = head.to_string();
        } else {
            return None;
        }
    }
    Some(Refusal {
        line: Some(line),
        context: context.map(|context| context.trim().to_string()),
        reason,
    })
}

/// `24 | [[detect]]` gives the snippet, when the parser echoed the source.
fn snippet(line: &str) -> Option<String> {
    let (head, rest) = line.split_once('|')?;
    // The line number must sit before the bar; the caret row also has a bar but
    // nothing but carets after it.
    if !head
        .trim()
        .chars()
        .all(|character| character.is_ascii_digit())
    {
        return None;
    }
    let snippet = rest.trim();
    if snippet.is_empty() || snippet.chars().all(|character| character == '^') {
        return None;
    }
    Some(snippet.to_string())
}

/// `line 24, column 1` / `line 3 column 5` on the line that names the position.
fn position(line: &str) -> Option<(usize, usize)> {
    let at = line.find("at line ")?;
    let rest = &line[at + "at line ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let line_number = digits.parse().ok()?;
    let column = rest[digits.len()..]
        .trim_start_matches(',')
        .trim_start()
        .strip_prefix("column ")
        .and_then(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<usize>().ok()
        })
        .unwrap_or(1);
    Some((line_number, column))
}

/// 去掉宿主临时路径：用户改的是活动配置，不是 `config.tmp.<pid>`。
fn scrub(text: &str, candidate: &Path) -> String {
    let text = text.replace(candidate.to_string_lossy().as_ref(), "配置");
    let mut cleaned = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find("config.tmp.") {
        cleaned.push_str(&rest[..at]);
        cleaned.push_str("配置");
        let tail = &rest[at + "config.tmp.".len()..];
        let digits = tail.chars().take_while(char::is_ascii_digit).count();
        rest = &tail[digits..];
    }
    cleaned.push_str(rest);
    cleaned
}

fn first_meaningful_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

fn strip_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    text.find(marker).map(|at| &text[at + marker.len()..])
}

fn before<'a>(text: &'a str, marker: char) -> &'a str {
    text.split(marker).next().unwrap_or(text).trim()
}

/// serde 用反引号包字段名：`missing field \`url\`` 里的最后一个词。
fn quoted(text: &str) -> Option<&str> {
    let start = text.find('`')? + 1;
    let rest = &text[start..];
    let end = rest.find('`')?;
    Some(&rest[..end])
}

/// `expected one of \`a\`, \`b\`` 变成一行可读的候选列表。
fn unquote_all(text: &str) -> String {
    text.replace('`', "").trim().to_string()
}

/// serde 的英文类型名换成中文；认不出的原样保留。
///
/// serde 会连值一起打印（`string "abc"`），所以比前缀而不是全文。
fn describe_type(raw: &str) -> String {
    let raw = raw.trim().trim_matches('`').trim();
    let lowered = raw.to_ascii_lowercase();
    for (prefix, name) in [
        ("a string or map", "字符串或表"),
        ("a string", "字符串"),
        ("string", "字符串"),
        ("an integer", "整数"),
        ("integer", "整数"),
        ("a float", "浮点数"),
        ("float", "浮点数"),
        ("a boolean", "布尔值"),
        ("boolean", "布尔值"),
        ("a sequence", "数组"),
        ("sequence", "数组"),
        ("an array", "数组"),
        ("array", "数组"),
        ("a map", "表"),
        ("map", "表"),
        ("a table", "表"),
        ("table", "表"),
    ] {
        if lowered.starts_with(prefix) {
            return name.into();
        }
    }
    raw.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate() -> std::path::PathBuf {
        std::path::PathBuf::from("d:\\svcd\\data\\plugins\\ddns\\config.tmp.18404")
    }

    #[test]
    fn a_toml_missing_field_names_the_line_and_the_field() {
        let stderr = "ddns: d:\\svcd\\data\\plugins\\ddns\\config.tmp.18404: TOML parse error at line 24, column 1\n   |\n24 | [[detect]]\n   | ^^^^^^^^^^\nmissing field `url`\n";
        assert_eq!(
            explain(stderr, &candidate()),
            "配置校验未通过：第 24 行 [[detect]]：缺少必填字段 url"
        );
    }

    #[test]
    fn an_unknown_field_says_it_is_unknown() {
        let stderr = "parse error at line 7, column 1\n7 | [dns]\n  | ^^^^^\nunknown field `dohs`, expected one of `server`, `mode`\n";
        assert_eq!(
            explain(stderr, &candidate()),
            "配置校验未通过：第 7 行 [dns]：不认识的字段 dohs（只接受 server, mode）"
        );
    }

    #[test]
    fn a_type_mismatch_names_both_types() {
        let stderr = "TOML parse error at line 12, column 8\n   |\n12 | port = \"abc\"\n   |        ^^^^^\ninvalid type: string \"abc\", expected integer\n";
        assert_eq!(
            explain(stderr, &candidate()),
            "配置校验未通过：第 12 行 port = \"abc\"：字段类型不对：需要整数，现在是字符串"
        );
    }

    #[test]
    fn an_invalid_value_stays_a_value_problem() {
        let stderr = "TOML parse error at line 3, column 9\n   |\n3 | mode = \"x\"\n   |         ^^^\ninvalid value: string \"x\", expected one of: udp, tcp\n";
        let message = explain(stderr, &candidate());
        assert!(
            message.contains("第 3 行 mode = \"x\"：值不合法"),
            "{message}"
        );
    }

    #[test]
    fn a_duplicate_key_is_named() {
        let stderr = "TOML parse error at line 5, column 1\n   |\n5 | [dns]\n   | ^^^^^\nduplicate key `dns` in table `root`\n";
        assert_eq!(
            explain(stderr, &candidate()),
            "配置校验未通过：第 5 行 [dns]：字段重复：dns"
        );
    }

    #[test]
    fn a_single_line_json_error_keeps_its_reason() {
        let stderr = "expected value at line 3 column 5\n";
        assert_eq!(
            explain(stderr, &candidate()),
            "配置校验未通过：第 3 行：expected value"
        );
    }

    #[test]
    fn unknown_output_is_cleaned_and_kept_short() {
        let stderr = "ddns: d:\\svcd\\data\\plugins\\ddns\\config.tmp.18404: url 必须是 https\nstack backtrace:\n";
        assert_eq!(
            explain(stderr, &candidate()),
            "配置校验未通过：ddns: 配置: url 必须是 https"
        );
    }

    #[test]
    fn silence_still_gets_a_sentence() {
        assert_eq!(
            explain("   \n", &candidate()),
            "配置校验未通过：插件拒绝了这个配置，但没有说明原因"
        );
    }

    #[test]
    fn the_temp_path_never_reaches_the_user() {
        let stderr = "TOML parse error at line 1, column 1\n1 | x\n  | ^\nmissing field `y`\n";
        let message = explain(stderr, &candidate());
        assert!(!message.contains("config.tmp"), "{message}");
    }
}
