use tauri::Manager;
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
fn finish(message: String) {
    println!("{message}");
    std::process::exit(if message == "PASS" { 0 } else { 1 })
}
fn main() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(45));
        std::process::exit(5)
    });
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port_number = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut c in server.incoming().flatten() {
            let _ = c.read(&mut [0; 4096]);
            let _=c.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<title>fabric</title><body style='background:red'>Test</body>");
        }
    });
    tauri::Builder::default()
        .manage(port_number)
        .plugin(tauri_plugin_webview_fabric::init())
        .invoke_handler(tauri::generate_handler![
            finish,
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
