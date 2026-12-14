use crate::desktop::PreviewMode;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};
use tauri::Webview;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CapturePreviewCompletedHandler, CoTaskMemPWSTR,
    DevToolsProtocolEventReceivedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_JPEG, ICoreWebView2,
        ICoreWebView2DevToolsProtocolEventReceiver,
    },
};
use windows::Win32::{
    Foundation::FILETIME,
    Globalization::{CP_UTF8, WideCharToMultiByte, lstrlenW},
    System::Com::{IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET},
    System::Threading::GetSystemTimes,
    UI::Shell::SHCreateMemStream,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

// WebView2 event receivers belong to the UI thread. Each child has its own stream.
thread_local! {
    static PREVIEWS: RefCell<HashMap<String, MotionPreview>> = RefCell::default();
    static CPU: RefCell<CpuLoad> = RefCell::default();
}

// All preview streams on the UI thread share one sample. No polling when hidden.
#[derive(Default)]
struct CpuLoad {
    previous: Option<(Instant, u64, u64)>,
    percent: Option<u8>,
}

impl CpuLoad {
    fn sample(&mut self) -> Option<u8> {
        let now = Instant::now();
        if self
            .previous
            .is_some_and(|(at, ..)| now.duration_since(at) < Duration::from_millis(500))
        {
            return self.percent;
        }
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        // Windows includes idle time in the kernel counter.
        let total = ticks(kernel) + ticks(user);
        let idle = ticks(idle);
        self.percent =
            self.previous
                .replace((now, total, idle))
                .and_then(|(at, prev_total, prev_idle)| {
                    let elapsed = total.checked_sub(prev_total)?;
                    if elapsed == 0 || now.duration_since(at) > Duration::from_secs(3) {
                        return None;
                    }
                    let busy = elapsed.saturating_sub(idle.checked_sub(prev_idle)?);
                    Some((busy * 100 / elapsed) as u8)
                });
        self.percent
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    session_id: i64,
    data: String,
    #[serde(default)]
    metadata: FrameMetadata,
}

#[derive(Default, serde::Deserialize)]
struct FrameMetadata {
    #[serde(default)]
    timestamp: f64,
}

// CDP frames contain only base64 and ASCII metadata. Convert in one pass
// without allocating multiple copies of the JPEG on the WebView UI thread.
fn read_motion_frame(json: PWSTR) -> Option<Frame> {
    let json = CoTaskMemPWSTR::from(json);
    let guard = json.as_ref();
    let ptr = *guard.as_pcwstr();
    if ptr.is_null() {
        return None;
    }
    let wide = unsafe { std::slice::from_raw_parts(ptr.as_ptr(), lstrlenW(ptr) as usize) };
    let mut bytes = vec![0; wide.len()];
    let written = unsafe { WideCharToMultiByte(CP_UTF8, 0, wide, Some(&mut bytes), None, None) };
    serde_json::from_slice(&bytes[..written as usize]).ok()
}

#[derive(Default)]
struct Pending {
    acknowledgements: Vec<i64>,
    latest: Option<Frame>,
}

struct MotionPreview {
    full: bool,
    receiver: ICoreWebView2DevToolsProtocolEventReceiver,
    token: i64,
    pending: Rc<RefCell<Pending>>,
}

fn call(core: &ICoreWebView2, method: PCWSTR, params: PCWSTR) -> windows::core::Result<()> {
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe { core.CallDevToolsProtocolMethod(method, params, &done) }
}

impl MotionPreview {
    fn start(core: &ICoreWebView2, full: bool) -> windows::core::Result<Self> {
        let receiver =
            unsafe { core.GetDevToolsProtocolEventReceiver(w!("Page.screencastFrame"))? };
        let pending = Rc::new(RefCell::new(Pending::default()));
        let frames = pending.clone();
        let handler =
            DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut json = PWSTR::null();
                    unsafe { args.ParameterObjectAsJson(&mut json)? };
                    if let Some(frame) = read_motion_frame(json) {
                        let mut frames = frames.borrow_mut();
                        frames.acknowledgements.push(frame.session_id);
                        frames.latest = Some(frame);
                    }
                }
                Ok(())
            }));
        let mut token = 0;
        unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token)? };
        let preview = Self {
            full,
            receiver,
            token,
            pending,
        };
        call(
            core,
            w!("Page.startScreencast"),
            if full {
                w!(r#"{"format":"jpeg","quality":86}"#)
            } else {
                w!(r#"{"format":"jpeg","quality":80,"maxWidth":1280,"maxHeight":800}"#)
            },
        )?;
        Ok(preview)
    }

    fn latest(&self, core: &ICoreWebView2) -> windows::core::Result<Option<Frame>> {
        // Delay acknowledgements until the canvas asks for a frame. Chromium
        // throttles the stream when the host is busy or stops polling.
        let pending = self.pending.take();
        for id in pending.acknowledgements {
            let params = HSTRING::from(format!(r#"{{"sessionId":{id}}}"#));
            call(core, w!("Page.screencastFrameAck"), PCWSTR(params.as_ptr()))?;
        }
        Ok(pending.latest)
    }
}

impl Drop for MotionPreview {
    fn drop(&mut self) {
        let _ = unsafe {
            self.receiver
                .remove_DevToolsProtocolEventReceived(self.token)
        };
    }
}

pub(crate) fn stop_motion(id: &str, platform: &tauri::webview::PlatformWebview) {
    if PREVIEWS.with_borrow_mut(|map| map.remove(id)).is_some()
        && let Ok(core) = unsafe { platform.controller().CoreWebView2() }
    {
        let _ = call(&core, w!("Page.stopScreencast"), w!("{}"));
    }
}

pub(crate) async fn capture_preview(
    webview: &Webview,
    mode: PreviewMode,
) -> Result<Vec<u8>, String> {
    let id = webview.label().to_owned();
    if matches!(mode, PreviewMode::Stop) {
        webview
            .with_webview(move |platform| stop_motion(&id, &platform))
            .map_err(|e| e.to_string())?;
        return Ok(Vec::new());
    }
    if matches!(mode, PreviewMode::Motion | PreviewMode::Full) {
        let full = matches!(mode, PreviewMode::Full);
        let (send, receive) = tokio::sync::oneshot::channel();
        webview
            .with_webview(move |platform| {
                if send.is_closed() {
                    return;
                }
                let cpu = CPU.with_borrow_mut(CpuLoad::sample).unwrap_or(u8::MAX);
                if PREVIEWS.with_borrow(|map| map.get(&id).is_some_and(|p| p.full != full)) {
                    stop_motion(&id, &platform);
                }
                let result = PREVIEWS.with_borrow_mut(|previews| {
                    let core = unsafe { platform.controller().CoreWebView2()? };
                    let preview = match previews.entry(id) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(MotionPreview::start(&core, full)?)
                        }
                    };
                    preview.latest(&core)
                });
                let _ = send.send((cpu, result));
            })
            .map_err(|e| e.to_string())?;
        let (cpu, frame) = tokio::time::timeout(std::time::Duration::from_secs(2), receive)
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        // CPU percent (255 if unknown), then optionally Unix ms (f64 LE) and JPEG.
        let Some(frame) = frame.map_err(|e| e.to_string())? else {
            return Ok(vec![cpu]);
        };
        let mut packet = Vec::with_capacity(9 + frame.data.len() / 4 * 3);
        packet.push(cpu);
        packet.extend_from_slice(&(frame.metadata.timestamp * 1000.0).to_le_bytes());
        STANDARD
            .decode_vec(frame.data, &mut packet)
            .map_err(|e| e.to_string())?;
        return Ok(packet);
    }

    let (send, mut receive) = tauri::async_runtime::channel(1);
    webview
        .with_webview(move |platform| {
            if send.is_closed() {
                return;
            }
            // The full-size background can refresh while the stream is active.
            if matches!(mode, PreviewMode::Still) {
                stop_motion(&id, &platform);
            }
            let start = || -> Result<(), String> {
                let core = unsafe { platform.controller().CoreWebView2() }
                    .map_err(|error| error.to_string())?;
                let stream = unsafe { SHCreateMemStream(None) }.ok_or("无法创建截图内存流")?;
                let capture_stream = stream.clone();
                let callback_send = send.clone();
                let handler = CapturePreviewCompletedHandler::create(Box::new(move |status| {
                    let capture = status
                        .map_err(|error| error.to_string())
                        .and_then(|()| read_frame(&capture_stream));
                    let _ = callback_send.try_send(capture);
                    Ok(())
                }));

                unsafe {
                    core.CapturePreview(
                        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_JPEG,
                        &stream,
                        &handler,
                    )
                }
                .map_err(|error| error.to_string())
            };

            if let Err(error) = start() {
                let _ = send.try_send(Err(error));
            }
        })
        .map_err(|error| error.to_string())?;

    tokio::time::timeout(std::time::Duration::from_secs(2), receive.recv())
        .await
        .map_err(|_| "网页截图超时")?
        .ok_or("网页已关闭，截图中断")?
}

fn read_frame(stream: &IStream) -> Result<Vec<u8>, String> {
    let mut info = STATSTG::default();
    unsafe { stream.Stat(&mut info, STATFLAG_NONAME) }.map_err(|error| error.to_string())?;
    let size = u32::try_from(info.cbSize).map_err(|_| "网页截图过大")?;
    let mut bytes = vec![0; size as usize];
    let mut read = 0;
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.map_err(|error| error.to_string())?;
    unsafe { stream.Read(bytes.as_mut_ptr().cast(), size, Some(&mut read)) }
        .ok()
        .map_err(|error| error.to_string())?;
    if read == 0 || read != size {
        return Err("网页截图数据不完整".into());
    }
    Ok(bytes)
}

pub(crate) fn forget(id: &str) {
    PREVIEWS.with_borrow_mut(|map| map.remove(id));
}
