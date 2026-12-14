use tauri::Webview;

#[cfg(not(fabric_texture))]
pub(crate) fn stop(_: &str) {}

#[cfg(not(fabric_texture))]
pub(crate) async fn start(_: &Webview, _: &Webview) -> Result<String, String> {
    Err("Texture support was unavailable at build time".into())
}

#[cfg(fabric_texture)]
pub(crate) use native::{start, stop};

#[cfg(fabric_texture)]
mod native {
    use super::*;
    use std::{
        cell::RefCell,
        collections::HashMap,
        ffi::{CStr, c_char, c_void},
        ptr::NonNull,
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
            result: *mut *mut c_void,
            stage: *mut *const c_char,
        ) -> i32;
        fn fabric_texture_close(stream: *mut c_void);
    }

    struct Stream(NonNull<c_void>);

    impl Drop for Stream {
        fn drop(&mut self) {
            // The handle never leaves the WebView2 STA that created it.
            unsafe { fabric_texture_close(self.0.as_ptr()) };
        }
    }

    thread_local! {
        static STREAMS: RefCell<HashMap<String, Stream>> = RefCell::default();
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

    pub(crate) async fn start(view: &Webview, caller: &Webview) -> Result<String, String> {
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
                        &mut handle,
                        &mut stage,
                    )
                };
                if let Some(handle) = NonNull::new(handle) {
                    let stream = Stream(handle);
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
