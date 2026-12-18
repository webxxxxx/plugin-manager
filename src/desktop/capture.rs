//! 桌面壳隐藏 WebView2 截图（plugin-manager#958）。
//!
//! 本地 `svc ui` 的实例监听器收到 `capture` 命令后，由事件循环创建隐藏窗口，
//! 页面加载完成后用 WebView2 `CapturePreview` 写 PNG 到请求指定的绝对路径。
//! 只允许本机回环 URL 与绝对 `.png` 输出路径。

use std::path::PathBuf;
use std::sync::mpsc::SyncSender;

use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};

use crate::desktop::instance::CaptureRequest;
use crate::desktop::shell::UserEvent;
use crate::desktop::window::{self, CaptureWindow};

pub(crate) struct CaptureSession {
    pub(crate) window: CaptureWindow,
    pub(crate) out: PathBuf,
    pub(crate) reply: SyncSender<Result<Option<serde_json::Value>, String>>,
}

pub(crate) fn validate(request: &CaptureRequest) -> Result<(), String> {
    let url = request.url.trim();
    if url.is_empty() || url.chars().any(|ch| ch.is_whitespace()) {
        return Err("capture url is empty or contains whitespace".to_string());
    }
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| "capture url must be http(s) loopback".to_string())?;
    let authority = rest
        .split(|ch: char| matches!(ch, '/' | '?' | '#'))
        .next()
        .unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return Err("capture url must target a loopback host".to_string());
    }
    if !(320..=3840).contains(&request.width) || !(200..=4320).contains(&request.height) {
        return Err("capture viewport size is out of range".to_string());
    }
    if !request.out.is_absolute()
        || request.out.extension().and_then(|value| value.to_str()) != Some("png")
    {
        return Err("capture out must be an absolute .png path".to_string());
    }
    Ok(())
}

pub(crate) fn start(
    target: &EventLoopWindowTarget<UserEvent>,
    proxy: &EventLoopProxy<UserEvent>,
    id: u64,
    request: CaptureRequest,
    reply: SyncSender<Result<Option<serde_json::Value>, String>>,
) -> Result<CaptureSession, String> {
    if let Err(error) = validate(&request) {
        let _ = reply.send(Err(error.clone()));
        return Err(error);
    }
    #[cfg(not(windows))]
    {
        let _ = (target, proxy, id, request);
        let error = "desktop WebView2 capture is only available on Windows".to_string();
        let _ = reply.send(Err(error.clone()));
        return Err(error);
    }
    #[cfg(windows)]
    {
        let window = match window::build_capture(
            target,
            proxy,
            id,
            &request.url,
            request.width,
            request.height,
        ) {
            Ok(window) => window,
            Err(error) => {
                let _ = reply.send(Err(error.clone()));
                return Err(error);
            }
        };
        Ok(CaptureSession {
            window,
            out: request.out,
            reply,
        })
    }
}

/// 在页面加载完成后启动 CapturePreview；完成回调通过事件循环送回结果。
pub(crate) fn capture(
    session: &CaptureSession,
    proxy: EventLoopProxy<UserEvent>,
    id: u64,
) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = (session, proxy, id);
        Err("desktop WebView2 capture is only available on Windows".to_string())
    }
    #[cfg(windows)]
    {
        imp::start(&session.window.webview, session.out.clone(), proxy, id)
    }
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    use tao::event_loop::EventLoopProxy;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use webview2_com::CapturePreviewCompletedHandler;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::Com::IStream;
    use windows::Win32::System::Com::StructuredStorage::{
        CreateStreamOnHGlobal, GetHGlobalFromStream,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use wry::{WebView, WebViewExtWindows};

    use crate::desktop::shell::UserEvent;

    pub(super) fn start(
        webview: &WebView,
        out: PathBuf,
        proxy: EventLoopProxy<UserEvent>,
        id: u64,
    ) -> Result<(), String> {
        let core = webview.webview();
        let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL(std::ptr::null_mut()), true) }
            .map_err(|error| format!("cannot create capture stream: {error}"))?;
        let callback_stream = stream.clone();
        let callback_out = out;
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
            let outcome = (|| -> Result<(), String> {
                result.map_err(|error| format!("WebView2 capture failed: {error}"))?;
                let bytes = unsafe { stream_bytes(&callback_stream) }?;
                if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                    return Err("WebView2 capture did not produce a PNG".to_string());
                }
                std::fs::write(&callback_out, &bytes)
                    .map_err(|error| format!("cannot write capture: {error}"))?;
                Ok(())
            })();
            let _ = proxy.send_event(UserEvent::CaptureDone(id, outcome));
            Ok(())
        }));
        unsafe {
            core.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
        }
        .map_err(|error| format!("cannot start WebView2 capture: {error}"))
    }

    unsafe fn stream_bytes(stream: &IStream) -> Result<Vec<u8>, String> {
        let hglobal = unsafe { GetHGlobalFromStream(stream) }
            .map_err(|error| format!("cannot read capture stream: {error}"))?;
        let size = unsafe { GlobalSize(hglobal) };
        if size == 0 {
            return Err("capture stream is empty".to_string());
        }
        let pointer = unsafe { GlobalLock(hglobal) } as *const u8;
        if pointer.is_null() {
            return Err("cannot lock capture stream".to_string());
        }
        let bytes = unsafe { std::slice::from_raw_parts(pointer, size) }.to_vec();
        let _ = unsafe { GlobalUnlock(hglobal) };
        Ok(bytes)
    }

}


#[cfg(test)]
mod tests {
    use super::*;

    fn request(url: &str, width: u32, height: u32, out: &str) -> CaptureRequest {
        CaptureRequest {
            url: url.into(),
            width,
            height,
            out: PathBuf::from(out),
        }
    }

    #[test]
    fn validates_loopback_urls_and_bounds_output() {
        assert!(validate(&request(
            "http://127.0.0.1:8787/plugin-ui/webxui/token/p/home/",
            1280,
            800,
            "D:/tmp/capture.png"
        ))
        .is_ok());
        assert!(validate(&request(
            "http://localhost:8787/plugin-ui/webxui/token/p/home/",
            320,
            200,
            "D:/tmp/capture.png"
        ))
        .is_ok());
        assert!(validate(&request(
            "https://example.com/x",
            1280,
            800,
            "D:/tmp/capture.png"
        ))
        .is_err());
        assert!(validate(&request(
            "http://127.0.0.1:8787/x",
            100,
            800,
            "D:/tmp/capture.png"
        ))
        .is_err());
        assert!(validate(&request(
            "http://127.0.0.1:8787/x",
            1280,
            800,
            "relative/capture.png"
        ))
        .is_err());
        assert!(validate(&request(
            "http://127.0.0.1:8787/x",
            1280,
            800,
            "D:/tmp/capture.jpg"
        ))
        .is_err());
    }
}
