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

use crate::face::range::{self, Policy, RangeRequest};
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
    /// 不走条件 GET；默认整份响应交给 `SendFile`。
    ///
    /// 客户端接受 gzip 时，不超过 `MAX_GZIP_BYTES` 的完整 GET 会被整份读入
    /// 压缩；压缩后不比原文小或超过上限则继续 `SendFile`（#1164）。Range 始终
    /// 按原文表示协商，206/416 不压缩，避免偏移与 `Content-Range` 对不上。
    /// 响应带 `Vary: Accept-Encoding`；压缩响应不再声明 `Accept-Ranges`。
    ///
    /// `Range`（#864）：命中单段时回 206 + `Content-Range`，只把 `[start, end]`
    /// 交给 `SendFile`（按偏移 seek，不读整份文件）；不带 `Range` 或 range-unit
    /// 不是 `bytes` 时仍是 200 全量；越界（`start` 或 `end` 大于等于总长）、
    /// `start > end`、多段与 `bytes=` 后语法非法回 416 +
    /// `Content-Range: bytes */total`。
    ///
    /// `end` 越界**不**按 RFC 截到 `total - 1`：这里的取舍与静态下载
    /// （`face::blob`）不同（#886）。blob 是内容寻址的产物，客户端拿 Range
    /// 分片续传时越界说明它按错误的长度算偏移；静默截断会回一段比请求短的
    /// 字节、看起来像成功，掩盖上游的尺寸判断错误。静态下载面对浏览器/播放器，
    /// 按 RFC 允许的截断更兼容，所以那边仍截断。
    pub(crate) fn json_blob(
        path: &Path,
        metadata: &fs::Metadata,
        request_headers: &[(String, String)],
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
            ("Vary".to_string(), "Accept-Encoding".to_string()),
        ];
        let range_value = http::header(request_headers, "range");
        let (status, start, length) = match range_value
            .map(|value| parse_range(value, total))
            .unwrap_or(RangeRequest::Full)
        {
            RangeRequest::Full => (200, 0, total),
            RangeRequest::Partial { start, end } => (206, start, end - start + 1),
            RangeRequest::Unsatisfiable => {
                headers.push(("Accept-Ranges".to_string(), "bytes".to_string()));
                headers.push(("Content-Range".to_string(), format!("bytes */{total}")));
                return AssetStream::response(http::json_error_with_headers(
                    416,
                    "range_not_satisfiable",
                    "range is not satisfiable",
                    &headers,
                ));
            }
        };
        if status == 200
            && range_value.is_none()
            && total > 0
            && total <= webui::MAX_GZIP_BYTES
            && webui::accepts_gzip(request_headers)
        {
            let data = match fs::read(path) {
                Ok(data) => data,
                Err(error) => {
                    return AssetStream::error(
                        500,
                        "internal",
                        &format!("read output blob: {error}"),
                    )
                }
            };
            match webui::gzip_bytes(&data) {
                Ok(compressed) if compressed.len() < data.len() => {
                    headers.push(("Content-Encoding".to_string(), "gzip".to_string()));
                    return AssetStream::response(http::response_with_headers(
                        200,
                        "application/json",
                        &headers,
                        &compressed,
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    return AssetStream::error(
                        500,
                        "internal",
                        &format!("compress output blob: {error}"),
                    )
                }
            }
        }
        headers.push(("Accept-Ranges".to_string(), "bytes".to_string()));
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
        let length = metadata.len();
        let gzip_candidate = length > 0
            && length <= webui::MAX_GZIP_BYTES
            && webui::accepts_gzip(headers)
            && webui::compressible(path);
        if gzip_candidate {
            let data = match fs::read(path) {
                Ok(data) => data,
                Err(error) => {
                    return AssetStream::error(500, "internal", &format!("read asset: {}", error))
                }
            };
            let data = if let Some(base) = base {
                if mime.starts_with("text/html") {
                    webui::inject_base(&data, base)
                } else {
                    data
                }
            } else {
                data
            };
            let (encoding, body) = match webui::gzip_bytes(&data) {
                Ok(compressed) if compressed.len() < data.len() => {
                    (Some("gzip"), compressed)
                }
                Ok(_) => (None, data),
                Err(error) => {
                    return AssetStream::error(
                        500,
                        "internal",
                        &format!("compress asset: {}", error),
                    )
                }
            };
            let validators = webui::asset_validators_encoded(
                metadata,
                http::header(headers, "if-none-match"),
                encoding,
            );
            let mut response_headers = validators.headers().to_vec();
            if let Some(encoding) = encoding {
                response_headers.push(("Content-Encoding".to_string(), encoding.to_string()));
            }
            if validators.matches_if_none_match() {
                return AssetStream::response(http::response_with_headers(
                    304,
                    mime,
                    &response_headers,
                    b"",
                ));
            }
            if head_only {
                return AssetStream::response(http::response_head(
                    200,
                    mime,
                    &response_headers,
                    body.len() as u64,
                ));
            }
            return AssetStream::response(http::response_with_headers(
                200,
                mime,
                &response_headers,
                &body,
            ));
        }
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

/// 输出 blob 的 `Range` 策略（#864/#886）：多段/语法错误与显式 `end` 越界都回
/// 416，不静默截断。解析规则与静态下载共用，差异只在这个策略里；为什么不同写
/// 在 [`AssetStream::json_blob`] 上。
fn parse_range(value: &str, total: u64) -> RangeRequest {
    range::parse(value, total, Policy::Blob)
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

    /// 输出 blob 选严格策略（#886）：多段、语法错误与显式 `end` 越界都 416；
    /// `BYTES=` 按 RFC 不区分大小写。解析规则本身与静态下载共用，两个策略的
    /// 对照测试在 `face::range` 里。
    #[test]
    fn the_output_blob_picks_the_strict_range_policy() {
        assert_eq!(
            parse_range("bytes=0-1,4-5", 10),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(parse_range("bytes=4-999", 10), RangeRequest::Unsatisfiable);
        assert_eq!(
            parse_range("BYTES=1-2", 10),
            RangeRequest::Partial { start: 1, end: 2 }
        );
    }
}
