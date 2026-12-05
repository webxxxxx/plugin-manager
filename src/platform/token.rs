//! 每个插件进程一张的临时授权票据（#618）。
//!
//! 宿主在每次 spawn 一个插件时发一张，通过 `SVCD_PLUGIN_TOKEN` 交给它；插件
//! 用它在一个 `svcd.call` 里证明「我是被 spawn 出来的那个进程」。票据只活在
//! 这一次 spawn 里：重装 / reload 换新槽，槽内崩溃重启也是新的一次 spawn，都会
//! 换票；上一条随即失效，不落盘、不进 URL。
//!
//! 它和 HTTP 插件 UI 的 token 是同一类随机串，但生命周期不同：UI token 写在
//! 页面 URL 里、一小时过期、数量有上限；服务票据不写进任何地址，也不参与
//! UI 票据的淘汰，只跟进程走。

/// 32 字节随机数，base64 编码。
///
/// `None` 表示系统随机源不可用。调用方必须**关掉**这次 spawn 的桥，而不是拿
/// 时基值凑一张：票据是鉴权面，可预测的票据比没有票据更糟。
pub fn new_token() -> Option<String> {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::new_token;

    #[test]
    fn tokens_are_long_and_distinct() {
        let first = new_token().expect("the OS random source");
        let second = new_token().expect("the OS random source");
        assert!(first.len() >= 40, "token is too short: {}", first.len());
        assert_ne!(first, second);
        assert!(first
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '='));
    }
}
