use crate::desktop::PreviewMode;
use base64::Engine;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
))]
static STANDARD: std::sync::LazyLock<base64::engine::Simd> = std::sync::LazyLock::new(|| {
    base64::engine::Simd::standard(base64::engine::general_purpose::PAD)
});
#[cfg(not(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
)))]
use base64::engine::general_purpose::STANDARD;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashMap, VecDeque},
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
struct FrameEvent<'a> {
    session_id: i64,
    #[serde(borrow)]
    data: Cow<'a, str>,
    #[serde(default)]
    metadata: FrameMetadata,
}

struct Frame {
    session_id: i64,
    timestamp: f64,
    bytes: Vec<u8>,
    data: std::ops::Range<usize>,
}

impl Frame {
    fn parse(bytes: Vec<u8>) -> Option<Self> {
        // Chromium normally emits data first. Parse just the small suffix,
        // leaving the base64 validation to the decoder. Escaped data and
        // other field orders use the general JSON path below.
        const PREFIX: &[u8] = br#"{"data":""#;
        if let Some(rest) = bytes.strip_prefix(PREFIX)
            && let Ok(rest) = std::str::from_utf8(rest)
            && let Some(end) = rest.find('"')
            && rest[end..].starts_with("\",")
            && !rest[..end].contains('\\')
        {
            let mut header = Vec::with_capacity(rest.len() - end + PREFIX.len());
            header.extend_from_slice(PREFIX);
            header.extend_from_slice(&rest.as_bytes()[end..]);
            let event: FrameEvent = serde_json::from_slice(&header).ok()?;
            return Some(Self {
                session_id: event.session_id,
                timestamp: event.metadata.timestamp,
                bytes,
                data: PREFIX.len()..PREFIX.len() + end,
            });
        }
        let FrameEvent {
            session_id,
            metadata,
            data,
        } = serde_json::from_slice(&bytes).ok()?;
        // Keep the JSON allocation alive across the UI thread handoff. Only
        // escaped strings need a separate, unescaped buffer.
        let (bytes, data) = match data {
            Cow::Borrowed(value) => {
                let start = value.as_ptr() as usize - bytes.as_ptr() as usize;
                let end = start + value.len();
                (bytes, start..end)
            }
            Cow::Owned(value) => {
                let len = value.len();
                (value.into_bytes(), 0..len)
            }
        };
        Some(Self {
            session_id,
            timestamp: metadata.timestamp,
            bytes,
            data,
        })
    }

    fn packet(self, cpu: u8, native_base64: bool) -> Result<Vec<u8>, String> {
        // The standard CDP prefix is exactly the size of our packet header.
        // Reuse that allocation when the host can decode base64 natively.
        if native_base64
            && self.data.start == 9
            && self.data.len() >= 32768
            && self.bytes[self.data.clone()].starts_with(b"/9")
        {
            let mut packet = self.bytes;
            packet.truncate(self.data.end);
            packet[0] = cpu;
            packet[1..9].copy_from_slice(&(self.timestamp * 1000.).to_le_bytes());
            return Ok(packet);
        }
        let data = &self.bytes[self.data];
        let mut packet = vec![0; 9 + data.len().div_ceil(4) * 3];
        packet[0] = cpu;
        packet[1..9].copy_from_slice(&(self.timestamp * 1000.0).to_le_bytes());
        let len = STANDARD
            .decode_slice(data, &mut packet[9..])
            .map_err(|e| e.to_string())?;
        packet.truncate(9 + len);
        Ok(packet)
    }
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
    bytes.truncate(written as usize);
    Frame::parse(bytes)
}

#[derive(Default)]
struct Pending {
    acknowledgements: Vec<i64>,
    latest: Option<Frame>,
    waiters: VecDeque<tokio::sync::oneshot::Sender<Frame>>,
}

impl Pending {
    // Match the two in-flight canvas requests, without accumulating work
    // when a mount is hidden or a slow consumer stops requesting frames.
    fn request(&mut self) -> Delivery {
        if let Some(frame) = self.latest.take() {
            return Delivery::Ready(frame);
        }
        self.waiters.retain(|tx| !tx.is_closed());
        if self.waiters.len() >= 2 {
            return Delivery::Busy;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.waiters.push_back(tx);
        Delivery::Waiting(rx)
    }

    fn deliver(&mut self, mut frame: Frame) -> bool {
        while let Some(waiter) = self.waiters.pop_front() {
            match waiter.send(frame) {
                Ok(()) => return true,
                Err(unsent) => frame = unsent,
            }
        }
        self.latest.replace(frame).is_none()
    }
}

enum Delivery {
    Ready(Frame),
    Waiting(tokio::sync::oneshot::Receiver<Frame>),
    Busy,
}

impl Delivery {
    async fn receive(self) -> Option<Frame> {
        match self {
            Self::Ready(frame) => Some(frame),
            Self::Busy => None,
            Self::Waiting(mut rx) => {
                match tokio::time::timeout(Duration::from_millis(24), &mut rx).await {
                    Ok(result) => result.ok(),
                    Err(_) => {
                        // Drain a send racing the timeout. Later sends fail
                        // and deliver() keeps the frame for the next poll.
                        rx.close();
                        rx.try_recv().ok()
                    }
                }
            }
        }
    }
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

fn acknowledge(core: &ICoreWebView2, id: i64) -> windows::core::Result<()> {
    let params = HSTRING::from(format!(r#"{{"sessionId":{id}}}"#));
    call(core, w!("Page.screencastFrameAck"), PCWSTR(params.as_ptr()))
}

impl MotionPreview {
    fn start(core: &ICoreWebView2, full: bool) -> windows::core::Result<Self> {
        let receiver =
            unsafe { core.GetDevToolsProtocolEventReceiver(w!("Page.screencastFrame"))? };
        let pending = Rc::new(RefCell::new(Pending::default()));
        let frames = pending.clone();
        let handler =
            DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |sender, args| {
                if let Some(args) = args {
                    let mut json = PWSTR::null();
                    unsafe { args.ParameterObjectAsJson(&mut json)? };
                    if let Some(frame) = read_motion_frame(json) {
                        let id = frame.session_id;
                        let first = frames.borrow_mut().deliver(frame);
                        // Allow one frame ahead. Once the slot is occupied, defer
                        // subsequent acknowledgements until the consumer catches up.
                        if !(first && sender.is_some_and(|core| acknowledge(&core, id).is_ok())) {
                            frames.borrow_mut().acknowledgements.push(id);
                        }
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

    fn latest(&self, core: &ICoreWebView2) -> windows::core::Result<Delivery> {
        let ids = std::mem::take(&mut self.pending.borrow_mut().acknowledgements);
        for id in ids {
            acknowledge(core, id)?;
        }
        Ok(self.pending.borrow_mut().request())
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

pub(crate) struct MotionRequest {
    cpu: u8,
    delivery: Delivery,
}

impl MotionRequest {
    pub(crate) async fn packet(self, native_base64: bool) -> Result<Vec<u8>, String> {
        // CPU percent (255 if unknown), then optionally Unix ms (f64 LE) and JPEG.
        match self.delivery.receive().await {
            Some(frame) => frame.packet(self.cpu, native_base64),
            None => Ok(vec![self.cpu]),
        }
    }
}

pub(crate) async fn request_motion(webview: &Webview, full: bool) -> Result<MotionRequest, String> {
    let id = webview.label().to_owned();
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
    Ok(MotionRequest {
        cpu,
        delivery: frame.map_err(|e| e.to_string())?,
    })
}

pub(crate) async fn capture_snapshot(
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_frame(id: i64) -> Frame {
        Frame {
            session_id: id,
            timestamp: 0.,
            bytes: vec![],
            data: 0..0,
        }
    }

    #[tokio::test]
    async fn stream_requests_are_bounded_and_served_in_order() {
        let mut pending = Pending::default();
        let first = pending.request();
        let second = pending.request();
        assert!(matches!(pending.request(), Delivery::Busy));
        assert!(pending.deliver(test_frame(1)));
        assert!(pending.deliver(test_frame(2)));
        assert_eq!(first.receive().await.unwrap().session_id, 1);
        assert_eq!(second.receive().await.unwrap().session_id, 2);
    }

    #[tokio::test]
    async fn expired_polls_keep_only_the_latest_frame() {
        let mut pending = Pending::default();
        assert!(pending.request().receive().await.is_none());
        assert!(pending.deliver(test_frame(1)));
        assert!(!pending.deliver(test_frame(2)));
        assert_eq!(pending.request().receive().await.unwrap().session_id, 2);
        let waiting = pending.request();
        drop(pending);
        assert!(waiting.receive().await.is_none());
    }

    #[test]
    fn motion_packet_reuses_json_and_preserves_header_and_jpeg() {
        let jpeg = [0xff, 0xd8, 0x11, 0x22].repeat(4096);
        let json = format!(
            r#"{{"sessionId":3,"metadata":{{"timestamp":1.25}},"data":"{}"}}"#,
            STANDARD.encode(&jpeg)
        )
        .into_bytes();
        let original = json.as_ptr();
        let frame = Frame::parse(json).unwrap();
        assert_eq!(frame.bytes.as_ptr(), original);
        assert_eq!(frame.session_id, 3);
        let packet = frame.packet(42, false).unwrap();
        assert_eq!(packet[0], 42);
        assert_eq!(&packet[1..9], &1250f64.to_le_bytes());
        assert_eq!(&packet[9..], jpeg);
    }

    #[test]
    fn large_data_first_packets_negotiate_the_encoding() {
        let jpeg = [255u8, 216, 23, 55].repeat(8192);
        let payload = STANDARD.encode(&jpeg);
        let json =
            format!(r#"{{"data":"{payload}","sessionId":7,"metadata":{{"timestamp":2.5}}}}"#);
        let parse = || Frame::parse(json.as_bytes().to_vec()).unwrap();
        let frame = parse();
        assert_eq!(frame.session_id, 7);
        let original = frame.bytes.as_ptr();
        let encoded = frame.packet(38, true).unwrap();
        assert_eq!(original, encoded.as_ptr());
        assert_eq!(&encoded[9..], payload.as_bytes());
        let binary = parse().packet(38, false).unwrap();
        assert_eq!(&encoded[..9], &binary[..9]);
        assert_eq!(&binary[9..], jpeg);
    }

    #[test]
    fn escaped_base64_and_missing_timestamp() {
        let frame = Frame::parse(br#"{"data":"\/9g=","sessionId":1}"#.to_vec()).unwrap();
        assert_eq!(
            frame.packet(255, false).unwrap(),
            [255, 0, 0, 0, 0, 0, 0, 0, 0, 255, 216]
        );
    }
}
