use serde_json::{Value, json};
use tauri::Webview;

async fn dispatch_devtools_method(
    webview: &Webview,
    method: String,
    parameters: Value,
    timeout: std::time::Duration,
) -> Result<(), String> {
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
                                return Ok(());
                            }
                            let response: Value =
                                serde_json::from_str(&response).map_err(|error| {
                                    format!("Invalid WebView2 input response: {error}")
                                })?;
                            if let Some(error) = response.get("error") {
                                return Err(format!("WebView2 rejected input: {error}"));
                            }
                            Ok(())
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
        .map_err(|_| "WebView input timed out".to_string())?
        .ok_or_else(|| "WebView closed before input completed".to_string())??;
    Ok(())
}

pub async fn forward_mouse_event(webview: &Webview, event: Value) -> Result<(), String> {
    let event_type = event["type"]
        .as_str()
        .ok_or_else(|| "Missing mouse event type".to_string())?;
    let x = event["x"].as_f64().unwrap_or_default();
    let y = event["y"].as_f64().unwrap_or_default();
    let buttons = event["buttons"].as_u64().unwrap_or_default() as u32;
    let modifiers = (if event["altKey"].as_bool() == Some(true) {
        1
    } else {
        0
    }) | (if event["ctrlKey"].as_bool() == Some(true) {
        2
    } else {
        0
    }) | (if event["metaKey"].as_bool() == Some(true) {
        4
    } else {
        0
    }) | (if event["shiftKey"].as_bool() == Some(true) {
        8
    } else {
        0
    });
    let button = match event["button"].as_i64().unwrap_or(0) {
        1 => "middle",
        2 => "right",
        3 => "back",
        4 => "forward",
        _ => "left",
    };

    let (method, parameters) = match event_type {
        "move" => (
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y, "buttons": buttons, "modifiers": modifiers }),
        ),
        "down" => (
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": event["detail"].as_u64().unwrap_or(1).max(1), "modifiers": modifiers }),
        ),
        "up" => (
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": event["detail"].as_u64().unwrap_or(1).max(1), "modifiers": modifiers }),
        ),
        "leave" => (
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": -1, "y": -1, "modifiers": modifiers }),
        ),
        "wheel" => (
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": event["deltaX"].as_f64().unwrap_or_default(), "deltaY": event["deltaY"].as_f64().unwrap_or_default(), "modifiers": modifiers }),
        ),
        "cancel" => (
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": button, "clickCount": 1, "modifiers": modifiers }),
        ),
        _ => return Err(format!("Unsupported mouse event type: {event_type}")),
    };

    if event_type == "down" {
        webview.set_focus().map_err(|error| error.to_string())?;
    }

    let timeout = if event_type == "move" {
        std::time::Duration::from_millis(250)
    } else {
        std::time::Duration::from_secs(2)
    };
    dispatch_devtools_method(webview, method.into(), parameters, timeout).await
}

pub async fn forward_keyboard_event(webview: &Webview, event: Value) -> Result<(), String> {
    let event_type = event["type"]
        .as_str()
        .ok_or_else(|| "Missing keyboard event type".to_string())?;
    let modifiers = (if event["altKey"].as_bool() == Some(true) {
        1
    } else {
        0
    }) | (if event["ctrlKey"].as_bool() == Some(true) {
        2
    } else {
        0
    }) | (if event["metaKey"].as_bool() == Some(true) {
        4
    } else {
        0
    }) | (if event["shiftKey"].as_bool() == Some(true) {
        8
    } else {
        0
    });
    let key = event["key"].as_str().unwrap_or_default();
    let code = event["code"].as_str().unwrap_or_default();
    let key_code = event["keyCode"].as_u64().unwrap_or_default() as u32;
    let location = event["location"].as_u64().unwrap_or_default();
    let text = event["text"].as_str().unwrap_or_default();
    let parameters = match event_type {
        "keyDown" | "keyUp" => json!({
            "type": event_type,
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": key_code,
            "nativeVirtualKeyCode": key_code,
            "location": if location == 1 || location == 2 { location } else { 0 },
            "isKeypad": location == 3,
            "autoRepeat": event["repeat"].as_bool().unwrap_or(false),
            "modifiers": modifiers,
            "text": text,
            "unmodifiedText": text,
        }),
        "imeSetComposition" => json!({
            "text": text,
            "selectionStart": text.chars().count(),
            "selectionEnd": text.chars().count(),
        }),
        "insertText" => json!({ "text": text }),
        _ => return Err(format!("Unsupported keyboard event type: {event_type}")),
    };
    let method = match event_type {
        "keyDown" | "keyUp" => "Input.dispatchKeyEvent",
        "imeSetComposition" => "Input.imeSetComposition",
        "insertText" => "Input.insertText",
        _ => unreachable!(),
    };
    dispatch_devtools_method(
        webview,
        method.to_string(),
        parameters,
        std::time::Duration::from_secs(2),
    )
    .await
}
