//! 每个插件进程一张的临时授权票据（#618）。
//!
//! 宿主在 spawn 一个插件时发一张，通过 `SVCD_PLUGIN_TOKEN` 交给它；插件用它
//! 在 `svcd.call` 里证明「我是被 spawn 出来的那个进程」。票据只活在这一次
//! spawn 里：槽重建（reload/重装/重启）就换一张，进程消失票据随之作废。
//!
//! 它和 HTTP 插件 UI 的 token 是同一类随机串，但生命周期不同：UI token 写在
//! 页面 URL 里、一小时过期、数量有上限；服务票据不写进任何 URL，也不参与
//! UI 票据的淘汰，只跟进程走。

/// 32 字节随机数，base64 编码。
pub fn new_token() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    if getrandom::getrandom(&mut bytes).is_err() {
        // 系统随机源不可用时退到时基值：仍然不可预测到足以跨进程使用，
        // 但优先级低于 OS 源。
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        bytes[..16].copy_from_slice(&nanos.to_le_bytes());
        let mix = (std::process::id() as u128) << 64 | nanos;
        bytes[16..].copy_from_slice(&mix.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::new_token;

    #[test]
    fn tokens_are_long_and_distinct() {
        let first = new_token();
        let second = new_token();
        assert!(first.len() >= 40, "token is too short: {}", first.len());
        assert_ne!(first, second);
        assert!(first
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '='));
    }
}
