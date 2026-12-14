//! Native child views with DOM-driven placement and preview layers.
#[cfg(not(windows))]
compile_error!("tauri-plugin-webview-fabric currently requires Windows WebView2");
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod child_input;
#[cfg(windows)]
mod corner_clip;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod surface;
#[cfg(windows)]
mod texture;
#[cfg(windows)]
pub use desktop::{
    DocumentState, Fabric, FabricError, FramePolicy, IdleAction, InitScript, KeepAlive, Navigation,
    PageInfo, PageOptions, ScriptTiming, UserProfile, init,
};
