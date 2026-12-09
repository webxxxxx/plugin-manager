//! A sans-IO response for one file on disk.
//!
//! The plugin UI and the configured static site both serve files from a
//! canonicalized root. This module owns the bytes: conditional GET, the HTML
//! `<base>` injection the plugin UI needs, and the zero-copy file send. A face
//! decides which file a URL maps to; this type only sends it.
//!
//! Static assets are one-shot streams: they never take a `max_streams` slot,
//! and the connection's server loop never reads a whole page into memory.

use std::fs;
use std::path::Path;

use crate::face::webui;
use crate::server::http::model as http;
use crate::server::http::{
    CloseReason, FileSend, OutBuffer, StreamAction, StreamClass, StreamEvent, StreamHandler,
    StreamStep,
};

/// One file or one already-rendered response as a stream handler.
pub(crate) struct AssetStream {
    body: Body,
}

enum Body {
    Bytes {
        bytes: Vec<u8>,
        sent: usize,
    },
    File {
        head: Vec<u8>,
        head_sent: usize,
        file: fs::File,
        offset: u64,
        length: u64,
    },
    Done,
}

impl AssetStream {
    pub(crate) fn response(bytes: Vec<u8>) -> AssetStream {
        AssetStream {
            body: Body::Bytes { bytes, sent: 0 },
        }
    }

    pub(crate) fn error(status: u16, code: &str, message: &str) -> AssetStream {
        AssetStream::response(http::json_error(status, code, message))
    }

    /// Resolve one `/plugin-ui/{id}/{token}/...` sub-path against the plugin's
    /// web root. A missing script stays 404; only an HTML navigation falls back
    /// to the manifest entry.
    pub(crate) fn asset(
        headers: &[(String, String)],
        sub: &str,
        assets: &crate::manage::WebAssets,
        base: &str,
    ) -> AssetStream {
        let Some((path, metadata)) = webui::resolve_asset(assets, sub, headers) else {
            return AssetStream::error(404, "not_found", "not found");
        };
        AssetStream::file(headers, &path, &metadata, Some(base), false)
    }

    /// One file from the configured static-site root. The static site does not
    /// inject a `<base>` tag: relative URLs are authored against `/static/`.
    /// `head_only` still sends the real `Content-Length` but no file bytes.
    pub(crate) fn static_file(
        headers: &[(String, String)],
        path: &Path,
        metadata: &fs::Metadata,
        head_only: bool,
    ) -> AssetStream {
        AssetStream::file(headers, path, metadata, None, head_only)
    }

    /// 内容寻址的输出 blob（#798）：固定 `application/json`、`no-store`，
    /// 不走条件 GET；整份响应交给 `SendFile`，不把大对象读进内存。
    ///
    /// `range` 是请求的 `Range` 头（#864）：命中单段时回 206 + `Content-Range`，
    /// 只把 `[start, end]` 交给 `SendFile`（按偏移 seek，不读整份文件）；不带
    /// `Range` 或 range-unit 不是 `bytes` 时仍是 200 全量；越界（`start` 或
    /// `end` 大于等于总长）、`start > end`、多段与 `bytes=` 后语法非法回
    /// 416 + `Content-Range: bytes */total`。
    ///
    /// `end` 越界**不**按 RFC 截到 `total - 1`：这里的取舍与静态下载
    /// （`face::blob`）不同（#886）。blob 是内容寻址的产物，客户端拿 Range
    /// 分片续传时越界说明它按错误的长度算偏移；静默截断会回一段比请求短的
    /// 字节、看起来像成功，掩盖上游的尺寸判断错误。静态下载面对浏览器/播放器，
    /// 按 RFC 允许的截断更兼容，所以那边仍截断。
    pub(crate) fn json_blob(
        path: &Path,
        metadata: &fs::Metadata,
        range: Option<&str>,
    ) -> AssetStream {
        let total = metadata.len();
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) => {
                return AssetStream::error(500, "internal", &format!("open output blob: {error}"))
            }
        };
        let mut headers = vec![
            ("Cache-Control".to_string(), "no-store".to_string()),
            ("Accept-Ranges".to_string(), "bytes".to_string()),
        ];
        let (status, start, length) = match range
            .map(|value| parse_range(value, total))
            .unwrap_or(RangeRequest::Full)
        {
            RangeRequest::Full => (200, 0, total),
            RangeRequest::Partial { start, end } => (206, start, end - start + 1),
            RangeRequest::Unsatisfiable => {
                headers.push(("Content-Range".to_string(), format!("bytes */{total}")));
                return AssetStream::response(http::json_error_with_headers(
                    416,
                    "range_not_satisfiable",
                    "range is not satisfiable",
                    &headers,
                ));
            }
        };
        if status == 206 {
            headers.push((
                "Content-Range".to_string(),
                format!("bytes {}-{}/{}", start, start + length - 1, total),
            ));
        }
        let head = http::response_head(status, "application/json", &headers, length);
        if total == 0 {
            return AssetStream::response(head);
        }
        AssetStream {
            body: Body::File {
                head,
                head_sent: 0,
                file,
                offset: start,
                length,
            },
        }
    }

    fn file(
        headers: &[(String, String)],
        path: &Path,
        metadata: &fs::Metadata,
        base: Option<&str>,
        head_only: bool,
    ) -> AssetStream {
        let mime = http::content_type(&path.to_string_lossy());
        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) => {
                return AssetStream::error(500, "internal", &format!("open asset: {}", error))
            }
        };
        let validators = webui::asset_validators(metadata, http::header(headers, "if-none-match"));
        if validators.matches_if_none_match() {
            return AssetStream::response(http::response_with_headers(
                304,
                mime,
                validators.headers(),
                b"",
            ));
        }
        let length = metadata.len();
        if let Some(base) = base {
            if mime.starts_with("text/html") {
                // Insert the base tag from a bounded prefix, then send the rest
                // of the page from disk. The event loop never reads a whole page.
                let (injected, offset) = match webui::inject_base_prefix(&mut file, length, base) {
                    Ok(result) => result,
                    Err(error) => {
                        return AssetStream::error(
                            500,
                            "internal",
                            &format!("read UI asset: {}", error),
                        )
                    }
                };
                // `injected` already contains the file's first `offset` bytes,
                // so the remainder is `length - offset`; do not count them twice.
                let body_len = length + injected.len() as u64 - offset;
                let mut head = http::response_head(200, mime, validators.headers(), body_len);
                head.extend_from_slice(&injected);
                if offset >= length {
                    return AssetStream::response(head);
                }
                return AssetStream {
                    body: Body::File {
                        head,
                        head_sent: 0,
                        file,
                        offset,
                        length: length - offset,
                    },
                };
            }
        }
        let head = http::response_head(200, mime, validators.headers(), length);
        if length == 0 || head_only {
            // No file bytes to hand over; the head is the whole response.
            return AssetStream::response(head);
        }
        AssetStream {
            body: Body::File {
                head,
                head_sent: 0,
                file,
                offset: 0,
                length,
            },
        }
    }

    fn on_writable(&mut self, out: &mut OutBuffer<'_>) -> StreamStep {
        // Take the body out so the file handle can move into a `FileSend`; put
        // it back when a bounded write leaves work for the next `Writable`.
        let body = std::mem::replace(&mut self.body, Body::Done);
        match body {
            Body::Done => StreamStep::wait(StreamAction::Close(CloseReason::Completed)),
            Body::Bytes { bytes, mut sent } => {
                let remaining = bytes.len().saturating_sub(sent);
                let take = remaining.min(out.remaining());
                let complete = out.write(&bytes[sent..sent + take]);
                debug_assert!(complete, "the chunk was clamped to the free capacity");
                sent += take;
                if sent == bytes.len() {
                    StreamStep::wait(StreamAction::Close(CloseReason::Completed))
                } else {
                    self.body = Body::Bytes { bytes, sent };
                    StreamStep::wait(StreamAction::NeedWrite)
                }
            }
            Body::File {
                head,
                mut head_sent,
                file,
                offset,
                length,
            } => {
                if head_sent < head.len() {
                    let take = (head.len() - head_sent).min(out.remaining());
                    let complete = out.write(&head[head_sent..head_sent + take]);
                    debug_assert!(complete, "the chunk was clamped to the free capacity");
                    head_sent += take;
                    if head_sent < head.len() {
                        self.body = Body::File {
                            head,
                            head_sent,
                            file,
                            offset,
                            length,
                        };
                        return StreamStep::wait(StreamAction::NeedWrite);
                    }
                }
                StreamStep::wait(StreamAction::SendFile(FileSend {
                    file,
                    offset,
                    length,
                }))
            }
        }
    }
}

/// `Range` 头的判定结果：全量、单段命中或不可满足。
enum RangeRequest {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

/// 严格解析单段 `Range: bytes=...`（#864）。
///
/// 只接受 RFC 9110 §14.1.2 的三种单段形式；和静态下载（`face::blob`）不同，
/// 多段在这里是 416 而不是退化成 200 全量——本票要求「多段被拒」，否则客户端
/// 会把单段字节误当成 `multipart/byteranges`。`bytes=` 之后语法不对的输入也
/// 按 416 拒绝；不认识的 range-unit（不是 `bytes`）按 RFC 9110 §14.2 忽略，
/// 回 200 全量。
///
/// `end` 给定且大于等于总长时回 416，而不是 RFC 允许的 `total - 1` 截断：
/// 这是 #886 按票面选的严格口径，理由与静态下载的取舍写在
/// [`AssetStream::json_blob`] 上。suffix 形式（`bytes=-N`）的 `end` 是推导出来
/// 的，`N` 超过总长仍按 RFC 取整份，不受这条影响。
fn parse_range(value: &str, total: u64) -> RangeRequest {
    let value = value.trim();
    let rest = match value.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("bytes=") => &value[6..],
        _ => return RangeRequest::Full,
    };
    let mut specs = rest.split(',').map(str::trim);
    let spec = specs.next().unwrap_or_default();
    if specs.next().is_some() {
        // 多段（含逗号）：拒绝，避免 multipart/byteranges 的歧义。
        return RangeRequest::Unsatisfiable;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return RangeRequest::Unsatisfiable;
    };
    if first.is_empty() {
        let Ok(suffix) = last.parse::<u64>() else {
            return RangeRequest::Unsatisfiable;
        };
        if suffix == 0 || total == 0 {
            return RangeRequest::Unsatisfiable;
        }
        return RangeRequest::Partial {
            start: total.saturating_sub(suffix),
            end: total - 1,
        };
    }
    let Ok(start) = first.parse::<u64>() else {
        return RangeRequest::Unsatisfiable;
    };
    if start >= total {
        return RangeRequest::Unsatisfiable;
    }
    let end = if last.is_empty() {
        total - 1
    } else {
        match last.parse::<u64>() {
            Ok(end) if end < total => end,
            Ok(_) => return RangeRequest::Unsatisfiable,
            Err(_) => return RangeRequest::Unsatisfiable,
        }
    };
    if end < start {
        return RangeRequest::Unsatisfiable;
    }
    RangeRequest::Partial { start, end }
}

impl StreamHandler for AssetStream {
    fn on_event(&mut self, event: StreamEvent<'_>, out: &mut OutBuffer<'_>) -> StreamStep {
        match event {
            StreamEvent::Writable => self.on_writable(out),
            StreamEvent::Tick(_) => StreamStep::wait(StreamAction::Close(CloseReason::TimedOut)),
            StreamEvent::Closed(reason) => StreamStep::wait(StreamAction::Close(reason)),
            // A static response has no request body and submits no blocking
            // job; both events are legal and change nothing.
            StreamEvent::Data(_) | StreamEvent::BlockingDone(_) => {
                StreamStep::wait(StreamAction::Continue)
            }
        }
    }

    fn stream_class(&self) -> StreamClass {
        StreamClass::OneShot
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_range, RangeRequest};

    fn partial(value: &str, total: u64) -> Option<(u64, u64)> {
        match parse_range(value, total) {
            RangeRequest::Partial { start, end } => Some((start, end)),
            _ => None,
        }
    }

    fn full(value: &str, total: u64) -> bool {
        matches!(parse_range(value, total), RangeRequest::Full)
    }

    fn unsatisfiable(value: &str, total: u64) -> bool {
        matches!(parse_range(value, total), RangeRequest::Unsatisfiable)
    }

    /// 单段 range 的三种形式与 suffix 的整份回落（RFC 9110 §14.1.2）。
    #[test]
    fn a_single_range_parses_to_an_inclusive_interval() {
        assert_eq!(partial("bytes=2-5", 10), Some((2, 5)));
        assert_eq!(partial("bytes=2-", 10), Some((2, 9)));
        assert_eq!(partial("bytes=-3", 10), Some((7, 9)));
        assert_eq!(partial("bytes=-30", 10), Some((0, 9)));
        // 显式覆盖全量仍是 206（Range 命中），由调用方保持 206 状态码。
        assert_eq!(partial("bytes=0-9", 10), Some((0, 9)));
        assert_eq!(partial("BYTES=1-2", 10), Some((1, 2)));
    }

    /// 越界（含 `end >= total`）、反序、多段与语法错误一律 416；不认识的单位
    /// 忽略成全量。`end` 越界按 416 而不是截断（#886，见 `parse_range` 注释）。
    #[test]
    fn an_illegal_range_is_unsatisfiable() {
        assert!(unsatisfiable("bytes=10-", 10));
        assert!(unsatisfiable("bytes=99-100", 10));
        assert!(unsatisfiable("bytes=5-2", 10));
        // end 越界：与静态下载的截断取舍不同（#886）。
        assert!(unsatisfiable("bytes=4-999", 10));
        assert!(unsatisfiable("bytes=0-10", 10));
        assert!(unsatisfiable("bytes=0-1,4-5", 10));
        assert!(unsatisfiable("bytes=0-1,", 10));
        assert!(unsatisfiable("bytes=abc", 10));
        assert!(unsatisfiable("bytes=", 10));
        assert!(unsatisfiable("bytes=-0", 10));
        assert!(unsatisfiable("bytes=0-", 0));
        assert!(unsatisfiable("bytes=-1", 0));
        assert!(full("items=0-1", 10));
    }
}
