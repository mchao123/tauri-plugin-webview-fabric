use tauri::{LogicalPosition, LogicalSize, Rect, Webview};
async fn set_child_layer(webview: &Webview, visible: bool) -> Result<(), String> {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            HWND_BOTTOM, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
        },
    };

    let (send, mut receive) = tauri::async_runtime::channel(1);
    webview
        .with_webview(move |platform| {
            if send.is_closed() {
                return;
            }
            let result = (|| {
                let mut hwnd = HWND::default();
                unsafe { platform.controller().ParentWindow(&mut hwnd) }
                    .map_err(|error| error.to_string())?;
                unsafe {
                    SetWindowPos(
                        hwnd,
                        Some(if visible { HWND_TOP } else { HWND_BOTTOM }),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    )
                }
                .map_err(|error| error.to_string())
            })();
            let _ = send.try_send(result);
        })
        .map_err(|error| error.to_string())?;

    tokio::time::timeout(std::time::Duration::from_secs(2), receive.recv())
        .await
        .map_err(|_| "WebView layer update timed out".to_string())?
        .ok_or_else(|| "WebView closed before its layer changed".to_string())?
}

async fn reset_child_surface(webview: &Webview, corner_radii: [[f64; 2]; 4]) -> Result<(), String> {
    let id = webview.label().to_owned();
    let (send, receive) = tokio::sync::oneshot::channel();
    webview
        .with_webview(move |platform| {
            if send.is_closed() {
                return;
            }
            crate::texture::stop(&id);
            crate::capture::stop_motion(&id, &platform);
            let _ = send.send(
                crate::corner_clip::apply(&platform, corner_radii)
                    .map_err(|error| error.to_string()),
            );
        })
        .map_err(|error| error.to_string())?;
    tokio::time::timeout(std::time::Duration::from_secs(2), receive)
        .await
        .map_err(|_| "Surface update timed out".to_string())?
        .map_err(|_| "WebView closed while updating corner clipping".to_string())?
}

#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Layout {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub presentation: Presentation,
    #[serde(default)]
    pub texture: bool,
    pub corner_radii: Option<[[f64; 2]; 4]>,
}
#[derive(Clone, Copy, serde::Deserialize, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Presentation {
    Native,
    Preview,
    Hidden,
}
impl Layout {
    pub fn hidden() -> Self {
        Self {
            x: -2.,
            y: 0.,
            width: 1.,
            height: 1.,
            presentation: Presentation::Hidden,
            texture: false,
            corner_radii: None,
        }
    }
    pub async fn apply(&self, webview: &Webview) -> Result<(), String> {
        let Self {
            x,
            y,
            width,
            height,
            corner_radii,
            presentation,
            ..
        } = *self;
        let visible = presentation == Presentation::Native;
        if ![x, y, width, height].iter().all(|n| n.is_finite()) || width <= 0. || height <= 0. {
            return Err("Invalid bounds".into());
        }

        if visible {
            // Restore the real parent before applying native bounds.
            let id = webview.label().to_owned();
            webview
                .with_webview(move |_| crate::texture::stop(&id))
                .map_err(|e| e.to_string())?;
        } else {
            reset_child_surface(webview, [[0.0; 2]; 4]).await?;
            set_child_layer(webview, false).await?;
        }

        webview
            .set_bounds(Rect {
                position: LogicalPosition::new(x, y).into(),
                size: LogicalSize::new(width, height).into(),
            })
            .map_err(|error| error.to_string())?;

        if visible {
            reset_child_surface(webview, corner_radii.unwrap_or_default()).await?;
            set_child_layer(webview, true).await?;
        }

        Ok(())
    }
}
pub fn close_child(webview: Webview) -> Result<(), String> {
    let id = webview.label().to_owned();
    webview
        .with_webview(move |platform| {
            crate::texture::stop(&id);
            crate::capture::stop_motion(&id, &platform);
            let _ = crate::corner_clip::apply(&platform, [[0.0; 2]; 4]);
        })
        .map_err(|error| error.to_string())?;

    webview.close().map_err(|e| e.to_string())
}
