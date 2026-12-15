use super::*;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{BOOL, Interface};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Lifecycle {
    Release,
    Recover,
}

#[tauri::command]
pub(super) async fn manage_native(
    app: AppHandle,
    id: String,
    generation: u64,
    action: Lifecycle,
) -> Result<PageInfo> {
    let f = Fabric(app);
    let entry = f.find(&id)?;
    let mut p = entry.lock().await;
    p.check(generation)?;
    match action {
        Lifecycle::Release => {
            if p.info.active.is_some() || !p.leases.is_empty() || p.info.loading {
                return Err(err("PAGE_BUSY"));
            }
            if p.label.is_some() {
                p.timer = None;
                p.idle = serial();
                f.destroy_native(&mut p, "manual")?;
            }
        }
        Lifecycle::Recover => {
            if p.info.state != "crashed" {
                return Err(err("NOT_CRASHED"));
            }
            let url = p.info.current_url.clone();
            f.wake(&mut p, Some(url)).await?;
        }
    }
    Ok(p.info.clone())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Control {
    GetZoomFactor,
    SetZoomFactor(f64),
    IsMuted,
    SetMuted(bool),
    Focus,
}

#[tauri::command]
pub(super) async fn control_page(
    app: AppHandle,
    id: String,
    generation: u64,
    action: Control,
) -> Result<Value> {
    let f = Fabric(app);
    let entry = f.find(&id)?;
    let p = entry.lock().await;
    p.check(generation)?;
    let view = p.view(&f.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
    if matches!(action, Control::SetZoomFactor(n) if !n.is_finite() || n <= 0.) {
        return Err(err("INVALID_OPTIONS"));
    }
    if matches!(action, Control::Focus) && p.active().is_none() {
        return Err(err("INACTIVE_MOUNT"));
    }
    with_controller(&view, "NATIVE_ERROR", move |controller| unsafe {
        match action {
            Control::GetZoomFactor => {
                let mut factor = 0.;
                controller.ZoomFactor(&mut factor)?;
                return Ok(json!(factor));
            }
            Control::SetZoomFactor(factor) => controller.SetZoomFactor(factor)?,
            Control::IsMuted => {
                let mut muted = BOOL::default();
                controller
                    .CoreWebView2()?
                    .cast::<ICoreWebView2_8>()?
                    .IsMuted(&mut muted)?;
                return Ok(json!(muted.as_bool()));
            }
            Control::SetMuted(muted) => controller
                .CoreWebView2()?
                .cast::<ICoreWebView2_8>()?
                .SetIsMuted(muted)?,
            Control::Focus => controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)?,
        }
        Ok(Value::Null)
    })
    .await
}

// Keep COM objects on the UI thread and return only plain values to the caller.
pub(super) async fn with_controller<T: Send + 'static>(
    view: &Webview,
    code: &'static str,
    run: impl FnOnce(&ICoreWebView2Controller) -> windows::core::Result<T> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = oneshot::channel();
    view.with_webview(move |platform| {
        if tx.is_closed() {
            return;
        }
        let result = run(&platform.controller());
        let _ = tx.send(result.map_err(|error| FabricError {
            code,
            message: error.to_string(),
        }));
    })
    .map_err(native)?;
    tokio::time::timeout(Duration::from_secs(3), rx)
        .await
        .map_err(|_| err("NATIVE_TIMEOUT"))?
        .map_err(native)?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum DataKind {
    Cache,
    Cookies,
    LocalStorage,
    IndexedDB,
}

#[tauri::command]
pub(super) async fn clear_browsing_data(
    app: AppHandle,
    id: String,
    generation: u64,
    types: Vec<DataKind>,
) -> Result<()> {
    if types.is_empty() {
        return Err(err("INVALID_OPTIONS"));
    }
    let kinds = types.into_iter().fold(0, |mask, kind| {
        mask | match kind {
            DataKind::Cache => COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE,
            DataKind::Cookies => COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES,
            DataKind::LocalStorage => COREWEBVIEW2_BROWSING_DATA_KINDS_LOCAL_STORAGE,
            DataKind::IndexedDB => COREWEBVIEW2_BROWSING_DATA_KINDS_INDEXED_DB,
        }
        .0
    });
    let f = Fabric(app);
    let entry = f.find(&id)?;
    let p = entry.lock().await;
    p.check(generation)?;
    let view = p.view(&f.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
    clear_live_profile(
        &view,
        ProfileData::Selected(COREWEBVIEW2_BROWSING_DATA_KINDS(kinds)),
    )
    .await
}

#[tauri::command]
pub(super) async fn screenshot(
    app: AppHandle,
    id: String,
    generation: u64,
    format: String,
    quality: Option<u8>,
) -> Result<tauri::ipc::Response> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    if !matches!(format.as_str(), "png" | "jpeg")
        || quality.is_some_and(|q| q > 100 || format != "jpeg")
    {
        return Err(err("INVALID_OPTIONS"));
    }
    let f = Fabric(app);
    let entry = f.find(&id)?;
    let p = entry.lock().await;
    p.check(generation)?;
    let view = p.view(&f.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
    let mut params = json!({"format":format});
    if let Some(q) = quality {
        params["quality"] = json!(q);
    }
    let response = crate::devtools::invoke(
        &view,
        "Page.captureScreenshot",
        params,
        Duration::from_secs(10),
    )
    .await
    .map_err(native)?;
    let data = response["data"].as_str().ok_or(err("CAPTURE_FAILED"))?;
    Ok(tauri::ipc::Response::new(
        STANDARD.decode(data).map_err(native)?,
    ))
}
