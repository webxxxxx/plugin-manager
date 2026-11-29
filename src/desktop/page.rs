//! The local fallback page.
//!
//! The normal page is served by the daemon so it can fetch the management API
//! same-origin. When the daemon is down there is no page to serve, and a blank
//! WebView is not an acceptable "svcd is not running" message. This small page
//! is embedded in the client and carries the retry action over the same IPC the
//! daemon-served page uses.

pub(crate) const RETRY_IPC: &str = r#"{"cmd":"retry"}"#;

pub(crate) fn unreachable(error: &str, attempted: Option<&str>) -> String {
    let error = escape(error);
    let attempted = attempted
        .map(|value| {
            format!(
                "<p class=\"addr\">尝试地址：<code>{}</code></p>",
                escape(value)
            )
        })
        .unwrap_or_default();
    let retry = format!("'{RETRY_IPC}'");
    format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>svcd 未运行</title>
<style>
:root{{color-scheme:light}}*{{box-sizing:border-box}}
body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#f4f6fa;color:#202836;font:14px/1.55 "Segoe UI",-apple-system,"PingFang SC","Microsoft YaHei",sans-serif}}
.card{{width:min(520px,calc(100vw - 40px));background:#fff;border:1px solid #e5e9f0;border-radius:16px;padding:28px 30px;box-shadow:0 10px 30px -20px rgba(16,24,40,.32)}}
h1{{margin:0 0 10px;font-size:20px}}p{{margin:8px 0;color:#5b6575}}.addr code{{background:#f1f4f9;border-radius:6px;padding:2px 6px}}
pre{{white-space:pre-wrap;word-break:break-word;background:#fdf0f0;color:#8f2f2f;border:1px solid #f3d6d6;border-radius:10px;padding:12px;font:12px/1.5 ui-monospace,Consolas,monospace}}
button{{margin-top:14px;height:36px;padding:0 18px;border:1px solid #2f6fed;border-radius:9px;background:#2f6fed;color:#fff;font:inherit;cursor:pointer}}
button:hover{{background:#2456c9}}
</style></head>
<body><main class="card">
<h1>svcd 没有在运行</h1>
<p>桌面窗口需要本机 svcd 的 HTTP 管理面。先启动服务，再点重试。</p>
{attempted}
<pre id="error">{error}</pre>
<button id="retry">重试</button>
</main>
<script>
document.getElementById('retry').addEventListener('click', function () {{
  if (window.ipc) window.ipc.postMessage({retry});
  else location.reload();
}});
window.svcdRetryResult = function (message) {{
  document.getElementById('error').textContent = message;
}};
</script></body></html>"#,
        retry = retry,
    )
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_names_the_attempt_and_the_retry_ipc() {
        let page = unreachable("connection refused", Some("127.0.0.1:8787"));
        assert!(page.contains("127.0.0.1:8787"));
        assert!(page.contains("connection refused"));
        assert!(page.contains("window.ipc.postMessage('{\"cmd\":\"retry\"}')"));
    }

    #[test]
    fn error_text_is_html_escaped() {
        let page = unreachable("<script>alert(1)</script>", None);
        assert!(!page.contains("<script>alert(1)</script>"));
        assert!(page.contains("&lt;script&gt;"));
    }
}
