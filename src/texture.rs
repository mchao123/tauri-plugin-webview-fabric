use tauri::Webview;

#[derive(Clone, Copy)]
#[repr(i32)]
pub(crate) enum Update {
    Offscreen = 0,
    Native = 1,
    Resize = 2,
}

#[cfg(not(fabric_texture))]
pub(crate) fn stop(_: &str) {}

#[cfg(not(fabric_texture))]
pub(crate) async fn start(_: &Webview, _: &Webview, _: bool) -> Result<String, String> {
    Err("Texture support was unavailable at build time".into())
}

#[cfg(fabric_texture)]
pub(crate) use native::{start, stop, stop_all, update};

#[cfg(not(fabric_texture))]
pub(crate) async fn update(_: &Webview, _: Update) -> Result<(), String> {
    Err("Texture support was unavailable at build time".into())
}

#[cfg(fabric_texture)]
mod native {
    use super::*;
    use std::{
        cell::RefCell,
        collections::HashMap,
        ffi::{CStr, c_char, c_void},
        ptr::NonNull,
        sync::Arc,
        time::Duration,
    };
    use tokio::sync::oneshot;
    use windows::core::{HSTRING, Interface};

    unsafe extern "C" {
        fn fabric_texture_open(
            source: usize,
            environment: *mut c_void,
            id: *const u16,
            origin: *const u16,
            native: i32,
            result: *mut *mut c_void,
            stage: *mut *const c_char,
        ) -> i32;
        fn fabric_texture_update(stream: *mut c_void, mode: i32) -> i32;
        fn fabric_texture_upload(
            stream: *mut c_void,
            pixels: *const u8,
            width: u32,
            height: u32,
        ) -> i32;
        fn fabric_texture_close(stream: *mut c_void);
    }

    struct Stream {
        handle: NonNull<c_void>,
        snapshots: Option<Snapshots>,
    }

    struct Snapshots {
        generation: Arc<()>,
        task: tauri::async_runtime::JoinHandle<()>,
    }

    impl Drop for Snapshots {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    struct Frame {
        pixels: Vec<u8>,
        width: u32,
        height: u32,
    }

    // The WIC stream borrows the JPEG until CopyPixels completes on this worker.
    fn decode(jpeg: &[u8], mut pixels: Vec<u8>) -> windows::core::Result<Frame> {
        use windows::Win32::{
            Graphics::Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
                WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
            },
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
        };
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let _apartment = Apartment;
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(jpeg)?;
            let decoder = factory.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame = decoder.GetFrame(0)?;
            let (mut width, mut height) = (0, 0);
            frame.GetSize(&mut width, &mut height)?;
            if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
                return Err(windows::Win32::Foundation::E_INVALIDARG.into());
            }
            let bitmap = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)?;
            pixels.resize((width * height * 4) as usize, 0);
            bitmap.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
            Ok(Frame {
                pixels,
                width,
                height,
            })
        }
    }

    impl Snapshots {
        fn start(view: Webview) -> Self {
            let generation = Arc::new(());
            let current = generation.clone();
            let task = tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs_f64(1. / 15.));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut buffer = Vec::new();
                loop {
                    interval.tick().await;
                    let Ok(jpeg) = crate::capture::capture_snapshot(
                        &view,
                        crate::desktop::PreviewMode::Detail,
                    )
                    .await
                    else {
                        continue;
                    };
                    let pixels = std::mem::take(&mut buffer);
                    let Ok(Ok(frame)) =
                        tauri::async_runtime::spawn_blocking(move || decode(&jpeg, pixels)).await
                    else {
                        continue;
                    };
                    // Keep one frame in flight, including the upload. A queued callback
                    // must not overwrite a later capture after a rapid mode change.
                    let (tx, rx) = oneshot::channel();
                    let label = view.label().to_owned();
                    let expected = current.clone();
                    if view
                        .with_webview(move |_| {
                            STREAMS.with_borrow(|map| {
                                let Some(stream) = map.get(&label) else {
                                    return;
                                };
                                let Some(job) = &stream.snapshots else { return };
                                if !Arc::ptr_eq(&job.generation, &expected) {
                                    return;
                                }
                                let hr = unsafe {
                                    fabric_texture_upload(
                                        stream.handle.as_ptr(),
                                        frame.pixels.as_ptr(),
                                        frame.width,
                                        frame.height,
                                    )
                                };
                                if hr >= 0 {
                                    let _ = tx.send(frame.pixels);
                                }
                            });
                        })
                        .is_err()
                    {
                        break;
                    }
                    let Ok(pixels) = rx.await else { break };
                    buffer = pixels;
                }
            });
            Self { generation, task }
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            // The handle never leaves the WebView2 STA that created it.
            self.snapshots = None;
            unsafe { fabric_texture_close(self.handle.as_ptr()) };
        }
    }

    thread_local! {
        static STREAMS: RefCell<HashMap<String, Stream>> = RefCell::default();
    }

    // Drop streams while the UI thread and its COM apartment are still alive.
    pub(crate) fn stop_all() {
        drop(STREAMS.take());
    }

    pub(crate) fn stop(label: &str) {
        drop(STREAMS.with_borrow_mut(|map| map.remove(label)));
    }

    async fn receive<T>(rx: oneshot::Receiver<Result<T, String>>) -> Result<T, String> {
        tokio::time::timeout(Duration::from_secs(3), rx)
            .await
            .map_err(|_| "Texture setup timed out")?
            .map_err(|_| "WebView closed during texture setup")?
    }

    pub(crate) async fn update(view: &Webview, mode: Update) -> Result<(), String> {
        let label = view.label().to_owned();
        let source_view = view.clone();
        let (tx, rx) = oneshot::channel();
        view.with_webview(move |_| {
            if tx.is_closed() {
                return;
            }
            let result = STREAMS.with_borrow_mut(|map| {
                let stream = map.get_mut(&label).ok_or("Texture stream missing")?;
                // The map keeps the handle alive on its owning STA.
                let hr = unsafe { fabric_texture_update(stream.handle.as_ptr(), mode as i32) };
                if hr < 0 {
                    return Err(format!("Texture update failed (0x{hr:08x})"));
                }
                match mode {
                    Update::Native => stream.snapshots = Some(Snapshots::start(source_view)),
                    Update::Offscreen => stream.snapshots = None,
                    Update::Resize => {}
                }
                Ok(())
            });
            let _ = tx.send(result);
        })
        .map_err(|e| e.to_string())?;
        receive(rx).await
    }

    pub(crate) async fn start(
        view: &Webview,
        caller: &Webview,
        native: bool,
    ) -> Result<String, String> {
        let origin = caller
            .url()
            .map_err(|e| e.to_string())?
            .origin()
            .ascii_serialization();
        if origin == "null" {
            return Err("Texture receiver needs a non-opaque origin".into());
        }
        let mut key = [0u8; 16];
        getrandom::fill(&mut key).map_err(|e| e.to_string())?;
        let id = format!("wf-{:032x}", u128::from_le_bytes(key));
        let label = view.label().to_owned();
        let source_view = view.clone();
        let (tx, rx) = oneshot::channel();
        view.with_webview(move |source| {
            let mut hwnd = Default::default();
            let result = unsafe { source.controller().ParentWindow(&mut hwnd) }
                .map(|_| hwnd.0 as usize)
                .map_err(|e| e.to_string());
            let _ = tx.send(result);
        })
        .map_err(|e| e.to_string())?;
        let hwnd = receive(rx).await?;
        let (tx, rx) = oneshot::channel();
        caller
            .with_webview(move |receiver| {
                if tx.is_closed() {
                    return;
                }
                let mut handle = std::ptr::null_mut();
                let mut stage = std::ptr::null();
                let env = receiver.environment();
                // Both HWND and environment come from the validated mount. The
                // native side consumes both UTF-16 strings before returning.
                let hr = unsafe {
                    fabric_texture_open(
                        hwnd,
                        env.as_raw(),
                        HSTRING::from(&id).as_ptr(),
                        HSTRING::from(&origin).as_ptr(),
                        native as i32,
                        &mut handle,
                        &mut stage,
                    )
                };
                if let Some(handle) = NonNull::new(handle) {
                    let stream = Stream {
                        handle,
                        snapshots: native.then(|| Snapshots::start(source_view)),
                    };
                    if tx.send(Ok(id)).is_ok() {
                        STREAMS.with_borrow_mut(|map| map.insert(label, stream));
                    }
                } else {
                    let stage = unsafe { CStr::from_ptr(stage) }.to_string_lossy();
                    let _ = tx.send(Err(format!("Texture {stage} failed (0x{hr:08x})")));
                }
            })
            .map_err(|e| e.to_string())?;
        receive(rx).await
    }
}
