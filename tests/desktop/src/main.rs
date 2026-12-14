use std::sync::atomic::{AtomicUsize, Ordering};
use tauri::Manager;

static CAPTURES: AtomicUsize = AtomicUsize::new(0);

// Observe the producer independently of the plugin's poll and draw counters.
#[tauri::command]
async fn observe_frames(app: tauri::AppHandle) -> Result<(), String> {
    use webview2_com::DevToolsProtocolEventReceivedEventHandler;
    let child = children(app.clone())
        .pop()
        .ok_or("missing benchmark child")?;
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    app.get_webview(&child)
        .ok_or("missing view")?
        .with_webview(move |view| {
            let subscribe = || -> windows::core::Result<()> {
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(|_, _| {
                        CAPTURES.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    }));
                let mut token = 0;
                unsafe {
                    let core = view.controller().CoreWebView2()?;
                    let receiver = core.GetDevToolsProtocolEventReceiver(windows::core::w!(
                        "Page.screencastFrame"
                    ))?;
                    receiver.add_DevToolsProtocolEventReceived(&handler, &mut token)
                }
            };
            let _ = tx.try_send(subscribe().map_err(|error| error.to_string()));
        })
        .map_err(|error| error.to_string())?;
    rx.recv().await.ok_or("view closed")?
}

#[tauri::command]
async fn child_state(app: tauri::AppHandle) -> Result<(bool, bool), String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GWL_EXSTYLE, GetAncestor, GetWindowLongW, WS_EX_LAYERED,
    };
    let child = children(app.clone()).pop().ok_or("missing child")?;
    let host = app.get_window("testhost").unwrap().hwnd().unwrap().0 as usize;
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    app.get_webview(&child)
        .ok_or("missing view")?
        .with_webview(move |view| unsafe {
            let mut hwnd = Default::default();
            view.controller().ParentWindow(&mut hwnd).unwrap();
            let root = GetAncestor(hwnd, GA_ROOT);
            let layered = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0;
            let _ = tx.try_send((root.0 as usize == host, layered));
        })
        .map_err(|e| e.to_string())?;
    rx.recv().await.ok_or("view closed".into())
}

// Sample the actual desktop at the test overlay, including the DirectComposition target.
#[tauri::command]
fn overlay_pixel(app: tauri::AppHandle, beside: Option<bool>) -> Result<[u8; 3], String> {
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC},
    };
    let host = app.get_window("testhost").ok_or("missing host")?;
    let scale = host.scale_factor().map_err(|e| e.to_string())?;
    let hwnd = host.hwnd().map_err(|e| e.to_string())?;
    let mut point = POINT {
        x: (if beside == Some(true) { 150. } else { 85. } * scale).round() as i32,
        y: (105. * scale).round() as i32,
    };
    unsafe {
        ClientToScreen(hwnd, &mut point)
            .ok()
            .map_err(|e| e.to_string())?;
        let dc = GetDC(None);
        let color = GetPixel(dc, point.x, point.y).0;
        ReleaseDC(None, dc);
        if color == u32::MAX {
            return Err("desktop pixel unavailable".into());
        }
        Ok([color as u8, (color >> 8) as u8, (color >> 16) as u8])
    }
}

#[tauri::command]
fn show_test_window(app: tauri::AppHandle) {
    app.get_window("testhost").unwrap().show().unwrap();
}

#[tauri::command]
fn frame_count() -> usize {
    CAPTURES.load(Ordering::Relaxed)
}
#[tauri::command]
async fn close_second(app: tauri::AppHandle) {
    app.get_window("second").unwrap().close().unwrap();
}
#[tauri::command]
async fn close_last(app: tauri::AppHandle) {
    app.get_window("testhost").unwrap().close().unwrap();
}
#[tauri::command]
fn children(app: tauri::AppHandle) -> Vec<String> {
    app.webviews()
        .into_keys()
        .filter(|id| id.starts_with("wf-"))
        .collect()
}
#[tauri::command]
fn port(value: tauri::State<u16>) -> u16 {
    *value
}
#[tauri::command]
async fn private_views(app: tauri::AppHandle) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_13;
    use windows::core::{BOOL, Interface};
    let mut names = std::collections::HashSet::new();
    for id in children(app.clone()) {
        let (tx, rx) = std::sync::mpsc::channel();
        app.get_webview(&id)
            .unwrap()
            .with_webview(move |webview| unsafe {
                let profile = webview
                    .controller()
                    .CoreWebView2()
                    .unwrap()
                    .cast::<ICoreWebView2_13>()
                    .unwrap()
                    .Profile()
                    .unwrap();
                let mut private = BOOL::default();
                profile.IsInPrivateModeEnabled(&mut private).unwrap();
                let mut name = windows::core::PWSTR::null();
                profile.ProfileName(&mut name).unwrap();
                tx.send((
                    private.as_bool(),
                    webview2_com::CoTaskMemPWSTR::from(name).to_string(),
                ))
                .unwrap();
            })
            .unwrap();
        let (private, name) = rx.recv().unwrap();
        if !private || !names.insert(name) {
            return false;
        }
    }
    names.len() == 2
}
#[tauri::command]
fn custom_storage_released(app: tauri::AppHandle) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    let lock = app
        .path()
        .app_local_data_dir()
        .unwrap()
        .join("webview-fabric/profile-test/EBWebView/Default/Local Storage/leveldb/LOCK");
    std::fs::File::options()
        .read(true)
        .share_mode(0)
        .open(lock)
        .is_ok()
}
#[tauri::command]
fn finish(app: tauri::AppHandle, message: String, metrics: Option<String>) {
    if let Some(metrics) = metrics {
        println!("{metrics}");
    }
    println!("{message}");
    app.exit(if message == "PASS" { 0 } else { 1 })
}
fn main() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(45));
        std::process::exit(5)
    });
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port_number = server.local_addr().unwrap().port();
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let second = other.local_addr().unwrap().port();
    for listener in [server, other] {
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for mut c in listener.incoming().flatten() {
                // A speculative connection must not block both test windows.
                std::thread::spawn(move || {
                    let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(3)));
                    let mut request = [0; 4096];
                    let _ = c.read(&mut request);
                    if request.starts_with(b"GET /nested-cursor ") {
                        let _ = write!(
                            c,
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<iframe style='position:fixed;inset:0;width:100%;height:100%;border:0' src='http://127.0.0.1:{second}/cursor'></iframe>"
                        );
                        return;
                    }
                    if request.starts_with(b"GET /cursor ") {
                        let _=c.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<style>body{margin:0;cursor:zoom-in}div{width:40px;height:80px;cursor:copy}</style><div></div><script>if(window.__FABRIC__||window.__wfControl)document.body.style.display='none'</script>");
                        return;
                    }
                    if request.starts_with(b"GET /redirect ") {
                        let _ = write!(
                            c,
                            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{second}/other\r\nConnection: close\r\n\r\n"
                        );
                        return;
                    }
                    let _ = write!(
                        c,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<script>window.first=window.installed;window.second={second}</script><title>fabric</title><body style='background:red'>Test</body>"
                    );
                });
            }
        });
    }
    tauri::Builder::default()
        .manage(port_number)
        .plugin(tauri_plugin_webview_fabric::init())
        .invoke_handler(tauri::generate_handler![
            finish,
            show_test_window,
            child_state,
            overlay_pixel,
            observe_frames,
            frame_count,
            custom_storage_released,
            private_views,
            children,
            port,
            close_last,
            close_second
        ])
        .build(tauri::generate_context!())
        .unwrap()
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } = event
            {
                api.prevent_exit();
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let f = tauri_plugin_webview_fabric::Fabric::new(&app);
                    let page = f.get("persist").await.expect("logical record");
                    assert_eq!(page.state, "logical");
                    assert!(children(app.clone()).is_empty());
                    tauri::WebviewWindowBuilder::new(
                        &app,
                        "restored",
                        tauri::WebviewUrl::App("index.html?restored".into()),
                    )
                    .visible(false)
                    .build()
                    .unwrap();
                });
            }
        });
}
