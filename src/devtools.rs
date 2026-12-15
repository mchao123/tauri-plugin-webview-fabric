use serde_json::Value;
use tauri::Webview;

pub(crate) async fn invoke(
    webview: &Webview,
    method: &str,
    parameters: Value,
    timeout: std::time::Duration,
) -> Result<Value, String> {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use windows::core::{HSTRING, PCWSTR};

    let parameters = HSTRING::from(parameters.to_string());
    let method = HSTRING::from(method);
    let (send, mut receive) = tauri::async_runtime::channel(1);
    webview
        .with_webview(move |platform| {
            if send.is_closed() {
                return;
            }
            let result = (|| {
                let core = unsafe { platform.controller().CoreWebView2() }
                    .map_err(|error| error.to_string())?;
                let callback_send = send.clone();
                let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    move |status, response| {
                        let result = status.map_err(|error| error.to_string()).and_then(|()| {
                            if response.is_empty() {
                                return Ok(Value::Null);
                            }
                            let response: Value = serde_json::from_str(&response)
                                .map_err(|error| format!("Invalid WebView2 response: {error}"))?;
                            if let Some(error) = response.get("error") {
                                return Err(format!("WebView2 rejected command: {error}"));
                            }
                            Ok(response)
                        });
                        let _ = callback_send.try_send(result);
                        Ok(())
                    },
                ));
                unsafe {
                    core.CallDevToolsProtocolMethod(
                        PCWSTR::from_raw(method.as_ptr()),
                        PCWSTR::from_raw(parameters.as_ptr()),
                        &handler,
                    )
                }
                .map_err(|error| error.to_string())
            })();
            if let Err(error) = result {
                let _ = send.try_send(Err(error));
            }
        })
        .map_err(|error| error.to_string())?;

    tokio::time::timeout(timeout, receive.recv())
        .await
        .map_err(|_| "WebView command timed out".to_string())?
        .ok_or_else(|| "WebView closed before command completed".to_string())?
}
