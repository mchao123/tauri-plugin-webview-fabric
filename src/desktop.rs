mod automation;
mod cookies;
use crate::surface::{Layout, Presentation, close_child};
use automation::*;
pub use automation::{DocumentState, FramePolicy, InitScript, ScriptTiming};
use cookies::*;
pub use cookies::{CookieKey, CookieSameSite, PageCookie};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, RunEvent, Webview, WebviewBuilder,
    WebviewUrl, WindowEvent, ipc::Channel,
};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

#[derive(Clone, Serialize, Debug)]
pub struct FabricError {
    pub code: &'static str,
    pub message: String,
}
impl std::fmt::Display for FabricError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for FabricError {}
type Result<T> = std::result::Result<T, FabricError>;
fn err(code: &'static str) -> FabricError {
    FabricError {
        code,
        message: code.into(),
    }
}
fn native(e: impl ToString) -> FabricError {
    FabricError {
        code: "NATIVE_ERROR",
        message: e.to_string(),
    }
}
impl From<String> for FabricError {
    fn from(message: String) -> Self {
        native(message)
    }
}
fn serial() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum KeepAlive {
    Enabled(bool),
    Millis(u64),
}
impl Default for KeepAlive {
    fn default() -> Self {
        Self::Millis(5_000)
    }
}
impl KeepAlive {
    fn delay(&self) -> Option<u64> {
        match self {
            Self::Enabled(true) => None,
            Self::Enabled(false) => Some(0),
            Self::Millis(n) => Some(*n),
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UserProfile {
    #[default]
    Ephemeral,
    Main,
    Custom(String),
}

impl UserProfile {
    fn validate(&self) -> Result<()> {
        if let Self::Custom(name) = self
            && (name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        {
            return Err(err("INVALID_PROFILE"));
        }
        if matches!(self, Self::Custom(_)) && !supports_profiles() {
            return Err(err("UNSUPPORTED_CUSTOM_PROFILE"));
        }
        Ok(())
    }
}

// This mapping is part of the persistent storage format.
fn custom_profile_id(name: &str) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let hash = Sha256::new()
        .chain_update(b"webview-fabric/custom/")
        .chain_update(name)
        .finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&hash[..16]);
    id
}

fn supports_profiles() -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let mut version = windows::core::PWSTR::null();
        if unsafe {
            GetAvailableCoreWebView2BrowserVersionString(
                windows::core::PCWSTR::null(),
                &mut version,
            )
        }
        .is_err()
        {
            return false;
        }
        let version = webview2_com::CoTaskMemPWSTR::from(version).to_string();
        version
            .split('.')
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .is_some_and(|major| major >= 101)
    })
}

fn profile_root(app: &AppHandle) -> Result<std::path::PathBuf> {
    let root = app
        .path()
        .app_local_data_dir()
        .map_err(native)?
        .join("webview-fabric");
    std::fs::create_dir_all(&root).map_err(native)?;
    check_directory(&root)?;
    Ok(root)
}

fn check_directory(path: &std::path::Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 => {
            Err(err("INVALID_PROFILE"))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(native(e)),
    }
}

// Serialize offline clearing against native creation across app instances.
fn profile_lock(root: &std::path::Path, name: &str, exclusive: bool) -> Result<std::fs::File> {
    let path = root.join(format!(
        "{:032x}.lock",
        u128::from_be_bytes(custom_profile_id(name))
    ));
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(native)?;
    let result = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    result.map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => err("PROFILE_IN_USE"),
        std::fs::TryLockError::Error(e) => native(e),
    })?;
    Ok(file)
}

enum ProfileData {
    All,
    Cookies,
}

async fn clear_live_profile(view: &Webview, data: ProfileData) -> Result<()> {
    use webview2_com::{
        ClearBrowsingDataCompletedHandler,
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES, ICoreWebView2_13, ICoreWebView2Profile2,
        },
    };
    use windows::core::Interface;
    let (tx, rx) = oneshot::channel();
    view.with_webview(move |platform| {
        let tx = std::rc::Rc::new(std::cell::RefCell::new(Some(tx)));
        let completion = tx.clone();
        let done = ClearBrowsingDataCompletedHandler::create(Box::new(move |status| {
            if let Some(tx) = completion.borrow_mut().take() {
                let _ = tx.send(status.map_err(native));
            }
            Ok(())
        }));
        let start = (|| unsafe {
            let profile = platform
                .controller()
                .CoreWebView2()?
                .cast::<ICoreWebView2_13>()?
                .Profile()?
                .cast::<ICoreWebView2Profile2>()?;
            match data {
                ProfileData::All => profile.ClearBrowsingDataAll(&done),
                ProfileData::Cookies => {
                    profile.ClearBrowsingData(COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES, &done)
                }
            }
        })();
        if let Err(e) = start
            && let Some(tx) = tx.borrow_mut().take()
        {
            let _ = tx.send(Err(native(e)));
        }
    })
    .map_err(native)?;
    tokio::time::timeout(Duration::from_secs(60), rx)
        .await
        .map_err(|_| err("PROFILE_CLEAR_TIMEOUT"))?
        .map_err(native)?
}

struct MainProfile {
    directory: std::path::PathBuf,
    identifier: Option<[u8; 16]>,
    private: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageOptions {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub keep_alive: KeepAlive,
    #[serde(default)]
    pub profile: UserProfile,
    #[serde(default)]
    pub preload: bool,
    #[serde(default)]
    pub idle_action: IdleAction,
    #[serde(default, skip_serializing)]
    pub initialization_scripts: Vec<InitScript>,
    #[serde(default, skip_serializing)]
    pub messaging: Option<FramePolicy>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    #[serde(flatten)]
    pub options: PageOptions,
    pub generation: u64,
    pub revision: u64,
    pub state: &'static str,
    pub current_url: String,
    pub title: String,
    pub loading: bool,
    pub active: Option<String>,
    pub preloading: bool,
    pub native_created: bool,
    pub native_generation: Option<u64>,
    pub messaging_enabled: bool,
    #[serde(flatten)]
    pub document: DocumentState,
}
#[derive(Clone)]
struct Slot {
    created: u64,
    client: String,
    window: String,
    token: String,
    layout: Layout,
}
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdleAction {
    Close,
    #[default]
    ReleaseNative,
}

struct Page {
    leases: HashMap<String, String>,
    automation: Automation,
    info: PageInfo,
    label: Option<String>,
    profile_lock: Option<std::fs::File>,
    history: Vec<Slot>,
    idle: u64,
    timer: Option<oneshot::Sender<()>>,
}
impl Page {
    fn active(&self) -> Option<&Slot> {
        self.history
            .last()
            .filter(|s| Some(&s.token) == self.info.active.as_ref())
    }
    fn view(&self, app: &AppHandle) -> Option<Webview> {
        app.get_webview(self.label.as_ref()?)
    }
    fn check(&self, g: u64) -> Result<()> {
        if self.info.generation != g || self.info.state == "closed" {
            Err(err("PAGE_CLOSED"))
        } else {
            Ok(())
        }
    }
    fn validate(&self, caller: &Webview, token: &str) -> Result<Webview> {
        self.active()
            .filter(|s| s.token == token && s.client == caller.label())
            .and_then(|_| self.view(caller.app_handle()))
            .ok_or(err("INACTIVE_MOUNT"))
    }
}
type Entry = Arc<AsyncMutex<Page>>;
struct Client {
    id: String,
    channel: Channel<Value>,
    hooks: Vec<String>,
    window: String,
}
type Reply = (String, oneshot::Sender<Value>);
#[derive(Default)]
struct Registry {
    pages: Mutex<HashMap<String, Entry>>,
    // Hooks may read page snapshots while a mutation is waiting for their answer.
    snapshots: Mutex<HashMap<String, PageInfo>>,
    native_windows: Mutex<HashMap<u64, String>>,
    clients: Mutex<std::collections::BTreeMap<String, Client>>,
    replies: Mutex<HashMap<u64, Reply>>,
    closing: Mutex<HashSet<String>>,
}
#[derive(Clone)]
pub struct Fabric(AppHandle);
impl Fabric {
    pub fn new(app: &AppHandle) -> Self {
        Self(app.clone())
    }
    fn reg(&self) -> tauri::State<'_, Registry> {
        self.0.state()
    }
    fn find(&self, id: &str) -> Result<Entry> {
        self.reg()
            .pages
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or(err("PAGE_NOT_FOUND"))
    }
    pub async fn get(&self, id: &str) -> Result<PageInfo> {
        self.reg()
            .snapshots
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or(err("PAGE_NOT_FOUND"))
    }
    pub fn has(&self, id: &str) -> bool {
        self.reg().snapshots.lock().unwrap().contains_key(id)
    }
    pub async fn list(&self) -> Vec<PageInfo> {
        self.reg()
            .snapshots
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }
    pub async fn create(&self, options: PageOptions) -> Result<PageInfo> {
        self.insert(options, false).await
    }
    pub async fn get_or_create(&self, options: PageOptions) -> Result<PageInfo> {
        self.insert(options, true).await
    }
    async fn insert(&self, mut options: PageOptions, reuse: bool) -> Result<PageInfo> {
        if options.id.trim().is_empty() || options.id.len() > 256 {
            return Err(err("INVALID_ID"));
        }
        options.profile.validate()?;
        options.normalize()?;
        {
            let reg = self.reg();
            let mut pages = reg.pages.lock().unwrap();
            if pages.contains_key(&options.id) {
                let snapshots = reg.snapshots.lock().unwrap();
                let info = snapshots
                    .get(&options.id)
                    .ok_or(err("OPERATION_IN_PROGRESS"))?;
                if !reuse {
                    return Err(err("DUPLICATE_ID"));
                }
                if info.options != options {
                    return Err(info.options.conflict(&options));
                }
                Ok(info.clone())
            } else {
                let info = PageInfo {
                    current_url: options.url.clone(),
                    preloading: options.preload,
                    messaging_enabled: options.messaging.is_some(),
                    native_created: false,
                    native_generation: None,
                    document: DocumentState::default(),
                    options,
                    generation: serial(),
                    revision: serial(),
                    state: "logical",
                    active: None,
                    title: String::new(),
                    loading: false,
                };
                let mut p = Page {
                    leases: HashMap::new(),
                    automation: Automation::default(),
                    info: info.clone(),
                    history: vec![],
                    label: None,
                    profile_lock: None,
                    idle: serial(),
                    timer: None,
                };
                if !info.options.preload {
                    self.schedule(&mut p);
                }
                pages.insert(info.options.id.clone(), Arc::new(AsyncMutex::new(p)));
                reg.snapshots
                    .lock()
                    .unwrap()
                    .insert(info.options.id.clone(), info.clone());
                drop(pages);
                self.event("created", &info, json!({}));
                if info.options.preload {
                    let f = self.clone();
                    let entry = f.find(&info.options.id)?;
                    tauri::async_runtime::spawn(async move {
                        let mut p = entry.lock().await;
                        if p.check(info.generation).is_ok()
                            && p.label.is_none()
                            && let Err(e) = f.wake(&mut p, None).await
                        {
                            p.info.preloading = false;
                            p.info.document.load_error = Some(e.code);
                            p.info.revision = serial();
                            f.event("loadFailed", &p.info, json!({"error":e}));
                            f.schedule(&mut p);
                        }
                    });
                }
                Ok(info)
            }
        }
    }
    fn disconnect(&self, label: &str) {
        let reg = self.reg();
        let mut replies = reg.replies.lock().unwrap();
        let ids: Vec<_> = replies
            .iter()
            .filter(|(_, (owner, _))| owner == label)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            if let Some((_, reply)) = replies.remove(&id) {
                let _ = reply.send(Value::Bool(true));
            }
        }
    }
    fn schedule(&self, p: &mut Page) {
        p.timer = None;
        p.idle = serial();
        if p.info.active.is_some() || !p.leases.is_empty() || p.info.loading {
            return;
        }
        let Some(ms) = p.info.options.keep_alive.delay() else {
            return;
        };
        if (ms == 0 || p.info.options.idle_action == IdleAction::ReleaseNative) && p.label.is_none()
        {
            return;
        }
        let f = self.clone();
        let id = p.info.options.id.clone();
        let g = p.info.generation;
        let idle = p.idle;
        let (cancel, rx) = oneshot::channel();
        p.timer = Some(cancel);
        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _=rx=>return,
                _=tokio::time::sleep(Duration::from_millis(ms))=>{}
            }
            if let Ok(entry) = f.find(&id) {
                let mut p = entry.lock().await;
                if p.idle == idle
                    && p.check(g).is_ok()
                    && p.info.active.is_none()
                    && p.leases.is_empty()
                    && !p.info.loading
                {
                    if p.info.options.idle_action == IdleAction::ReleaseNative {
                        if let Err(e) = f.destroy_native(&mut p, "idle") {
                            f.event("error", &p.info, json!({"error":e}))
                        }
                        return;
                    }
                    if let Err(e) = f
                        .before("beforeClose", &p, json!({"reason":"keepAlive"}))
                        .await
                    {
                        f.event("error", &p.info, json!({"error":e}));
                        return;
                    }
                    if let Err(e) = f.finish(&mut p) {
                        f.event("error", &p.info, json!({"error":e}))
                    }
                }
            }
        });
    }
    fn event(&self, kind: &str, info: &PageInfo, mut data: Value) {
        if kind != "closed" && !matches!(info.state, "moving" | "closing") {
            let reg = self.reg();
            let mut snapshots = reg.snapshots.lock().unwrap();
            if let Some(stored) = snapshots.get_mut(&info.options.id)
                && stored.generation == info.generation
                && stored.revision <= info.revision
            {
                *stored = info.clone();
            }
        }
        data["type"] = json!(kind);
        data["page"] = json!(info);
        data["pageId"] = json!(info.options.id);
        let _ = self
            .0
            .emit_to(tauri::EventTarget::app(), "webview-fabric", &data);
        let reg = self.reg();
        let clients = reg.clients.lock().unwrap();
        for c in clients.values() {
            let _ = c.channel.send(data.clone());
        }
    }
    async fn before(&self, kind: &str, p: &Page, extra: Value) -> Result<Option<String>> {
        let reg = self.reg();
        let clients: Vec<_> = reg
            .clients
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, c)| {
                c.hooks.iter().any(|k| k == kind)
                    && (kind != "beforeWindowClose" || p.active().is_some_and(|s| s.client == **id))
            })
            .map(|(id, c)| (id.clone(), c.channel.clone()))
            .collect();
        let mut target = None;
        for (client, ch) in clients {
            let request = serial();
            let (tx, rx) = oneshot::channel();
            reg.replies.lock().unwrap().insert(request, (client, tx));
            let sent=ch.send(json!({"type":kind,"page":p.info,"pageId":p.info.options.id,"request":request,"detail":extra}));
            let reply = if sent.is_ok() {
                tokio::time::timeout(Duration::from_secs(5), rx)
                    .await
                    .ok()
                    .and_then(|v| v.ok())
            } else {
                None
            };
            reg.replies.lock().unwrap().remove(&request);
            let v = reply.ok_or(err("HOOK_TIMEOUT"))?;
            if v == false {
                return Err(err("HOOK_REJECTED"));
            }
            if let Some(token) = v.as_str() {
                target = Some(token.to_string())
            }
        }
        Ok(target)
    }
    fn transition(&self, p: &Page, state: &'static str) {
        let mut transient = p.info.clone();
        transient.state = state;
        self.event("stateChanged", &transient, json!({}));
    }
    fn destroy_native(&self, p: &mut Page, reason: &str) -> Result<()> {
        if let Some(view) = p.view(&self.0) {
            let close = close_child(view);
            if reason != "crashed" {
                close?
            }
        }
        self.reg()
            .native_windows
            .lock()
            .unwrap()
            .remove(&p.info.generation);
        p.label = None;
        p.profile_lock = None;
        p.leases.clear();
        p.automation.reset();
        p.info.loading = false;
        p.info.native_created = false;
        p.info.document = DocumentState::default();
        p.info.state = if reason == "close" {
            "closing"
        } else if reason == "crashed" {
            p.history.clear();
            p.info.active = None;
            "crashed"
        } else {
            "logical"
        };
        p.info.revision = serial();
        if let Some(g) = p.info.native_generation.take() {
            self.event(
                "nativeDestroyed",
                &p.info,
                json!({"nativeGeneration":g,"reason":reason}),
            )
        }
        Ok(())
    }
    fn created_native(&self, p: &mut Page, view: &Webview, reason: &str) {
        self.reg()
            .native_windows
            .lock()
            .unwrap()
            .insert(p.info.generation, view.window().label().into());
        p.label = Some(view.label().into());
        p.info.preloading = false;
        p.info.native_created = true;
        p.info.native_generation = Some(serial());
        p.info.revision = serial();
        p.info.state = "suspended";
        self.event(
            "nativeCreated",
            &p.info,
            json!({"nativeGeneration":p.info.native_generation,"reason":reason}),
        );
        self.begin_navigation(p);
    }
    async fn wake(&self, p: &mut Page, url: Option<String>) -> Result<()> {
        if p.label.is_some() {
            return Ok(());
        }
        let window = self
            .0
            .windows()
            .into_iter()
            .find(|(id, _)| !self.reg().closing.lock().unwrap().contains(id))
            .ok_or(err("NATIVE_UNAVAILABLE"))?
            .1;
        if let UserProfile::Custom(name) = &p.info.options.profile {
            p.profile_lock = Some(profile_lock(&profile_root(&self.0)?, name, false)?);
        }
        p.info.current_url = url.unwrap_or_else(|| p.info.options.url.clone());
        let v = self
            .build(p, &window)
            .await
            .inspect_err(|_| p.profile_lock = None)?;
        Layout::hidden().apply(&v).await.inspect_err(|_| {
            p.profile_lock = None;
            let _ = v.close();
        })?;
        self.created_native(p, &v, "background");
        Ok(())
    }
    fn finish(&self, p: &mut Page) -> Result<()> {
        self.transition(p, "closing");
        self.destroy_native(p, "close")
            .inspect_err(|_| self.event("stateChanged", &p.info, json!({})))?;
        p.info.revision = serial();
        p.info.state = "closed";
        p.profile_lock = None;
        p.info.active = None;
        p.timer = None;
        p.idle = 0;
        {
            let reg = self.reg();
            let mut pages = reg.pages.lock().unwrap();
            reg.snapshots.lock().unwrap().remove(&p.info.options.id);
            pages.remove(&p.info.options.id);
            reg.native_windows
                .lock()
                .unwrap()
                .remove(&p.info.generation);
        }
        self.event("closed", &p.info, json!({}));
        Ok(())
    }
    /// Clear cookies across all sites sharing this live page's profile, including main if shared.
    pub async fn clear_profile_cookies(&self, id: &str, generation: u64) -> Result<()> {
        let entry = self.find(id)?;
        let page = entry.lock().await;
        page.check(generation)?;
        let view = page.view(&self.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
        clear_live_profile(&view, ProfileData::Cookies).await
    }

    /// Clear only the named profile, even when its last view has closed.
    pub async fn clear_custom_profile(&self, name: &str) -> Result<()> {
        let profile = UserProfile::Custom(name.to_owned());
        profile.validate()?;
        for info in self.list().await {
            if info.options.profile != profile {
                continue;
            }
            let Ok(entry) = self.find(&info.options.id) else {
                continue;
            };
            // Allow pending layout updates to finish, but bound waits inside lifecycle hooks.
            let page = tokio::time::timeout(Duration::from_secs(2), entry.lock())
                .await
                .map_err(|_| err("OPERATION_IN_PROGRESS"))?;
            if page.info.generation == info.generation
                && let Some(view) = page.view(&self.0)
            {
                return clear_live_profile(&view, ProfileData::All).await;
            }
        }
        let _lock = profile_lock(&profile_root(&self.0)?, name, true)?;
        let id = custom_profile_id(name);
        if !self
            .0
            .fetch_profile_identifiers()
            .await
            .map_err(native)?
            .contains(&id)
        {
            return Ok(());
        }
        // The shared browser can keep profile files open. Clear through WebView2.
        let window = self
            .0
            .windows()
            .into_iter()
            .find(|(label, _)| !self.reg().closing.lock().unwrap().contains(label))
            .ok_or(err("NATIVE_UNAVAILABLE"))?
            .1;
        let builder = WebviewBuilder::new(
            format!("wf-clear-{}", serial()),
            WebviewUrl::External(tauri::Url::parse("about:blank").map_err(native)?),
        )
        .profile_identifier(id)
        .focused(false);
        let view = window
            .add_child(
                builder,
                LogicalPosition::new(-2., 0.),
                LogicalSize::new(1., 1.),
            )
            .map_err(native)?;
        let result = clear_live_profile(&view, ProfileData::All).await;
        result.and(view.close().map_err(native))
    }

    pub async fn close(&self, id: &str) -> Result<()> {
        let info = self.get(id).await?;
        self.close_generation(id, info.generation).await
    }
    async fn close_generation(&self, id: &str, g: u64) -> Result<()> {
        let entry = self.find(id)?;
        let mut p = entry.lock().await;
        p.check(g)?;
        self.before("beforeClose", &p, json!({})).await?;
        self.finish(&mut p)
    }
}
fn page_url(url: &str) -> Result<WebviewUrl> {
    if url.starts_with('/') && !url.starts_with("//") && !url.contains('\\') {
        return Ok(WebviewUrl::App(url[1..].into()));
    }
    let u = tauri::Url::parse(url).map_err(|_| err("INVALID_URL"))?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err(err("INVALID_URL"));
    }
    if !matches!(u.scheme(), "http" | "https") {
        return Err(err("INVALID_URL"));
    }
    Ok(WebviewUrl::External(u))
}

#[tauri::command]
fn subscribe(caller: Webview, client_id: String, channel: Channel<Value>) {
    let previous = caller.state::<Registry>().clients.lock().unwrap().insert(
        caller.label().into(),
        Client {
            id: client_id,
            window: caller.window().label().into(),
            channel,
            hooks: vec![],
        },
    );
    if previous.is_some() {
        let f = Fabric::new(caller.app_handle());
        let label = caller.label().to_owned();
        f.disconnect(&label);
        let cutoff = serial();
        tauri::async_runtime::spawn(async move {
            f.cleanup(label, false, cutoff).await;
        });
    }
}
#[tauri::command]
fn set_hooks(caller: Webview, client_id: String, hooks: Vec<String>) {
    if let Some(c) = caller
        .state::<Registry>()
        .clients
        .lock()
        .unwrap()
        .get_mut(caller.label())
        && c.id == client_id
    {
        c.hooks = hooks
    }
}
#[tauri::command]
fn resolve_hook(caller: Webview, request: u64, result: Value) {
    let reg = caller.state::<Registry>();
    let mut replies = reg.replies.lock().unwrap();
    if replies
        .get(&request)
        .is_some_and(|(id, _)| id == caller.label())
        && let Some((_, tx)) = replies.remove(&request)
    {
        let _ = tx.send(result);
    }
}
#[tauri::command]
async fn create_page(app: AppHandle, options: PageOptions, reuse: bool) -> Result<PageInfo> {
    Fabric(app).insert(options, reuse).await
}
#[tauri::command]
async fn get_page(app: AppHandle, id: String) -> Result<PageInfo> {
    Fabric(app).get(&id).await
}
#[tauri::command]
async fn list_pages(app: AppHandle) -> Vec<PageInfo> {
    Fabric(app).list().await
}
#[tauri::command]
async fn clear_profile_cookies(app: AppHandle, id: String, generation: u64) -> Result<()> {
    Fabric(app).clear_profile_cookies(&id, generation).await
}

#[tauri::command]
async fn clear_custom_profile(app: AppHandle, name: String) -> Result<()> {
    Fabric(app).clear_custom_profile(&name).await
}
#[tauri::command]
async fn close_page(app: AppHandle, id: String, generation: u64) -> Result<()> {
    Fabric(app).close_generation(&id, generation).await
}

impl Fabric {
    fn update_title(&self, id: String, label: String, title: String) {
        let f = self.clone();
        tauri::async_runtime::spawn(async move {
            let Ok(entry) = f.find(&id) else { return };
            let mut p = entry.lock().await;
            if p.label.as_ref() != Some(&label) || p.info.state == "closed" {
                return;
            }
            p.info.title = title;
            p.info.revision = serial();
            f.event("title", &p.info, json!({"value":p.info.title}));
        });
    }
    async fn main_profile(&self) -> Result<MainProfile> {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_13, ICoreWebView2Environment7,
        };
        use windows::core::Interface;
        let windows = &self.0.config().app.windows;
        let label = windows
            .iter()
            .find(|w| w.label == "main")
            .or_else(|| windows.first())
            .map_or("main", |w| w.label.as_str());
        let main = self.0.get_webview(label).ok_or(err("MAIN_UNAVAILABLE"))?;
        let (tx, rx) = oneshot::channel();
        main.with_webview(move |platform| {
            let directory = (|| unsafe {
                let env = platform
                    .environment()
                    .cast::<ICoreWebView2Environment7>()
                    .map_err(native)?;
                let mut path = windows::core::PWSTR::null();
                env.UserDataFolder(&mut path).map_err(native)?;
                let directory = webview2_com::CoTaskMemPWSTR::from(path).to_string().into();
                let core = platform.controller().CoreWebView2().map_err(native)?;
                let profile = core
                    .cast::<ICoreWebView2_13>()
                    .map_err(native)?
                    .Profile()
                    .map_err(native)?;
                let mut private = windows::core::BOOL::default();
                profile
                    .IsInPrivateModeEnabled(&mut private)
                    .map_err(native)?;
                let mut name = windows::core::PWSTR::null();
                profile.ProfileName(&mut name).map_err(native)?;
                let name = webview2_com::CoTaskMemPWSTR::from(name).to_string();
                // Tauri encodes a Windows profile identifier as 32 hex digits.
                let identifier = if name.len() == 32 {
                    Some(
                        u128::from_str_radix(&name, 16)
                            .map_err(native)?
                            .to_be_bytes(),
                    )
                } else {
                    None
                };
                Ok(MainProfile {
                    directory,
                    identifier,
                    private: private.as_bool(),
                })
            })();
            let _ = tx.send(directory);
        })
        .map_err(native)?;
        rx.await.map_err(native)?
    }

    async fn build(&self, p: &mut Page, window: &tauri::Window) -> Result<Webview> {
        let label = format!("wf-{}", serial());
        let id = p.info.options.id.clone();
        let title_id = id;
        let (key, bootstrap) = Self::bootstrap(p)?;
        let deferred = !p.automation.scripts.is_empty();
        let target = if deferred {
            WebviewUrl::External(tauri::Url::parse("about:blank").map_err(native)?)
        } else {
            page_url(&p.info.current_url)?
        };
        let mut builder =
            WebviewBuilder::new(&label, target).initialization_script_for_all_frames(bootstrap);
        for (i, s) in p.info.options.initialization_scripts.iter().enumerate() {
            builder = builder.initialization_script_for_all_frames(s.js(i as u64))
        }
        let builder = match &p.info.options.profile {
            UserProfile::Ephemeral => {
                if !supports_profiles() {
                    return Err(err("UNSUPPORTED_PRIVATE_PROFILE"));
                }
                let mut id = [0; 16];
                getrandom::fill(&mut id).map_err(native)?;
                builder.profile_identifier(id).incognito(true)
            }
            UserProfile::Main => {
                let profile = self.main_profile().await?;
                let builder = builder
                    .data_directory(profile.directory)
                    .incognito(profile.private);
                match profile.identifier {
                    Some(id) => builder.profile_identifier(id),
                    None => builder,
                }
            }
            UserProfile::Custom(name) => builder.profile_identifier(custom_profile_id(name)),
        }
        .focused(false)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .on_document_title_changed(move |w, title| {
            Self::new(w.app_handle()).update_title(title_id.clone(), w.label().into(), title)
        });
        let view = window
            .add_child(
                builder,
                LogicalPosition::new(-2., 0.),
                LogicalSize::new(1., 1.),
            )
            .map_err(native)?;
        self.observe(&view, p, key).await.inspect_err(|_| {
            let _ = view.close();
        })?;
        if deferred {
            view.navigate(self.target(&p.info.current_url)?)
                .inspect_err(|_| {
                    let _ = view.close();
                })
                .map_err(native)?
        }
        Ok(view)
    }
    async fn place(&self, p: &mut Page, slot: Slot, replace: Option<&str>) -> Result<()> {
        let dest = self
            .0
            .get_window(&slot.window)
            .ok_or(err("WINDOW_UNAVAILABLE"))?;
        let previous = p.active().cloned();
        let old = p.view(&self.0);
        let view = match &old {
            Some(v) => v.clone(),
            None => {
                if let UserProfile::Custom(name) = &p.info.options.profile {
                    p.profile_lock = Some(profile_lock(&profile_root(&self.0)?, name, false)?);
                }
                p.info.current_url = p.info.options.url.clone();
                self.build(p, &dest)
                    .await
                    .inspect_err(|_| p.profile_lock = None)?
            }
        };
        let source = view.window();
        let switching = source.label() != dest.label();
        if previous.is_some() {
            self.transition(p, "moving");
        }
        let result: Result<()> = async {
            if switching {
                Layout::hidden().apply(&view).await?;
                view.reparent(&dest).map_err(native)?
            }
            slot.layout.apply(&view).await?;
            // Verify the rendering path before retiring a working placement.
            if slot.layout.presentation == Presentation::Preview && !slot.layout.texture {
                let frame = crate::capture::capture_snapshot(&view, PreviewMode::Still)
                    .await
                    .map_err(|message| FabricError {
                        code: "PREVIEW_FAILED",
                        message,
                    })?;
                if frame.is_empty() {
                    return Err(err("PREVIEW_FAILED"));
                }
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            self.event("stateChanged", &p.info, json!({}));
            if old.is_none() {
                close_child(view).map_err(|_| err("RECOVERY_FAILED"))?;
                p.profile_lock = None;
            } else {
                if switching {
                    view.reparent(&source).map_err(|_| err("RECOVERY_FAILED"))?
                }
                previous
                    .as_ref()
                    .map(|s| s.layout.clone())
                    .unwrap_or_else(Layout::hidden)
                    .apply(&view)
                    .await
                    .map_err(|_| err("RECOVERY_FAILED"))?;
            }
            return Err(e);
        }
        self.reg()
            .native_windows
            .lock()
            .unwrap()
            .insert(p.info.generation, slot.window.clone());
        if old.is_none() {
            self.created_native(p, &view, "mount");
        }
        p.timer = None;
        p.idle = serial();
        p.history
            .retain(|s| s.token != slot.token && Some(s.token.as_str()) != replace);
        p.info.revision = serial();
        p.info.active = Some(slot.token.clone());
        p.info.state = "mounted";
        p.history.push(slot);
        self.event(
            if previous.is_some() {
                "moved"
            } else {
                "mounted"
            },
            &p.info,
            json!({"from":previous.map(|s|s.token),"replaced":replace}),
        );
        Ok(())
    }
    async fn detach(&self, p: &mut Page) -> Result<()> {
        if let Some(v) = p.view(&self.0) {
            Layout::hidden().apply(&v).await?
        }
        p.info.revision = serial();
        let token = p.info.active.take();
        p.history.retain(|s| Some(&s.token) != token.as_ref());
        p.info.state = if p.label.is_some() {
            "suspended"
        } else {
            "logical"
        };
        p.timer = None;
        p.idle = serial();
        self.event("unmounted", &p.info, json!({"from":token}));
        if !p.leases.is_empty() {
            return Ok(());
        }
        if p.info.options.keep_alive.delay() == Some(0) {
            if p.info.options.idle_action == IdleAction::ReleaseNative {
                return self.destroy_native(p, "idle");
            }
            if let Err(error) = self
                .before("beforeClose", p, json!({"reason":"keepAlive"}))
                .await
            {
                self.event("error", &p.info, json!({"error":error}));
                return Ok(());
            }
            return self.finish(p);
        }
        self.schedule(p);
        Ok(())
    }
}
#[tauri::command]
async fn mount_page(
    caller: Webview,
    client_id: String,
    id: String,
    generation: u64,
    token: String,
    layout: Layout,
    replace: Option<String>,
) -> Result<PageInfo> {
    let f = Fabric::new(caller.app_handle());
    let entry = f.find(&id)?;
    let mut p = entry.lock().await;
    p.check(generation)?;
    f.check_client(&caller, &client_id)?;
    if let Some(t) = &replace {
        p.validate(&caller, t)?;
    }
    let slot = Slot {
        created: serial(),
        client: caller.label().into(),
        window: caller.window().label().into(),
        token,
        layout,
    };
    if f.reg().closing.lock().unwrap().contains(&slot.window) {
        return Err(err("WINDOW_UNAVAILABLE"));
    }
    let hook = if p.active().is_some() {
        "beforeMove"
    } else {
        "beforeMount"
    };
    f.before(hook, &p, json!({"to":slot.token})).await?;
    f.place(&mut p, slot, replace.as_deref()).await?;
    Ok(p.info.clone())
}
#[tauri::command]
async fn unmount_page(caller: Webview, id: String, generation: u64, token: String) -> Result<()> {
    let f = Fabric::new(caller.app_handle());
    let Ok(entry) = f.find(&id) else {
        return Ok(());
    };
    let mut p = entry.lock().await;
    if p.check(generation).is_err() {
        return Ok(());
    }
    if p.info.active.as_ref() == Some(&token) {
        p.validate(&caller, &token)?;
        if !f.fallback(&mut p, &token).await {
            f.detach(&mut p).await?
        }
    } else {
        p.history
            .retain(|s| s.token != token || s.client != caller.label())
    }
    Ok(())
}
#[tauri::command]
async fn apply_presentation(
    caller: Webview,
    id: String,
    token: String,
    layout: Layout,
    reuse_texture: Option<bool>,
) -> Result<Option<String>> {
    let f = Fabric::new(caller.app_handle());
    let entry = f.find(&id)?;
    let mut p = entry.lock().await;
    let view = p.validate(&caller, &token)?;
    let texture = layout.presentation != Presentation::Hidden && layout.texture;
    let reuse = texture && reuse_texture == Some(true);
    if reuse {
        let previous = &p.active().ok_or(err("INACTIVE_MOUNT"))?.layout;
        if !previous.texture || previous.presentation == Presentation::Hidden {
            return Err(err("TEXTURE_UNAVAILABLE"));
        }
        layout
            .update_texture(&view, previous.presentation != layout.presentation)
            .await
            .map_err(|message| FabricError {
                code: "TEXTURE_UNAVAILABLE",
                message,
            })?;
    } else if let Err(error) = layout.apply(&view).await {
        if let Some(s) = p.active() {
            s.layout
                .apply(&view)
                .await
                .map_err(|_| err("RECOVERY_FAILED"))?
        }
        return Err(error.into());
    }
    let previous = p.history.last_mut().ok_or(err("INACTIVE_MOUNT"))?;
    let changed = previous.layout.presentation != layout.presentation;
    let presentation = layout.presentation;
    previous.layout = layout;
    if changed {
        if presentation == Presentation::Preview {
            let _ = view.eval("window.__wfControl?.resetCursor()");
        }
        f.event(
            "presentationChanged",
            &p.info,
            json!({"presentation":presentation}),
        )
    }
    if texture && !reuse {
        return crate::texture::start(&view, &caller, presentation == Presentation::Native)
            .await
            .map(Some)
            .map_err(|message| FabricError {
                code: "TEXTURE_UNAVAILABLE",
                message,
            });
    }
    Ok(None)
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PreviewMode {
    #[default]
    Still,
    Detail,
    Motion,
    Full,
    Stop,
}
#[tauri::command]
async fn capture_frame(
    caller: Webview,
    id: String,
    token: String,
    mode: PreviewMode,
    native_base64: Option<bool>,
) -> Result<tauri::ipc::Response> {
    let f = Fabric::new(caller.app_handle());
    let entry = f.find(&id)?;
    let p = entry.lock().await;
    let v = p.validate(&caller, &token)?;
    if !matches!(mode, PreviewMode::Stop)
        && !p
            .active()
            .is_some_and(|s| s.layout.presentation == Presentation::Preview)
    {
        return Err(err("INACTIVE_MOUNT"));
    }
    let failed = |message| FabricError {
        code: "PREVIEW_FAILED",
        message,
    };
    let packet = match mode {
        PreviewMode::Stop | PreviewMode::Still => {
            return crate::capture::capture_snapshot(&v, mode)
                .await
                .map(tauri::ipc::Response::new)
                .map_err(failed);
        }
        PreviewMode::Detail => {
            // Background snapshots can take several refresh periods.
            drop(p);
            crate::capture::capture_snapshot(&v, mode)
                .await
                .map_err(failed)?
        }
        PreviewMode::Motion | PreviewMode::Full => {
            // Serialize stream registration with remounts, but let input, layout and
            // the next poll proceed during frame delivery and JPEG unpacking.
            let request = crate::capture::request_motion(&v, matches!(mode, PreviewMode::Full))
                .await
                .map_err(failed)?;
            drop(p);
            // Native browser decoding avoids unoptimized Rust loops in dev.
            // Release builds use SIMD and keep the smaller binary IPC payload.
            request
                .packet(cfg!(debug_assertions) && native_base64.unwrap_or(false))
                .await
                .map_err(failed)?
        }
    };
    let current = entry.lock().await;
    if current.label.as_deref() != Some(v.label())
        || !current.active().is_some_and(|slot| {
            slot.token == token
                && slot.client == caller.label()
                && slot.layout.presentation == Presentation::Preview
        })
    {
        return Err(err("INACTIVE_MOUNT"));
    }
    Ok(tauri::ipc::Response::new(packet))
}
macro_rules! input {
    ($name:ident,$send:ident) => {
        #[tauri::command]
        async fn $name(caller: Webview, id: String, token: String, event: Value) -> Result<()> {
            let f = Fabric::new(caller.app_handle());
            let entry = f.find(&id)?;
            let p = entry.lock().await;
            let v = p.validate(&caller, &token)?;
            if !p
                .active()
                .is_some_and(|s| s.layout.presentation == Presentation::Preview)
            {
                return Err(err("INACTIVE_MOUNT"));
            }
            crate::child_input::$send(&v, event).await.map_err(native)
        }
    };
}
input!(forward_keyboard, forward_keyboard_event);
input!(forward_mouse, forward_mouse_event);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Navigation {
    Navigate(String),
    Reload,
    Back,
    Forward,
    Stop,
}
impl Fabric {
    fn target(&self, url: &str) -> Result<tauri::Url> {
        Ok(match page_url(url)? {
            WebviewUrl::External(u) => u,
            WebviewUrl::App(_) => {
                let mut base = tauri::Url::parse("http://tauri.localhost/").unwrap();
                if cfg!(debug_assertions)
                    && let Some(dev) = &self.0.config().build.dev_url
                {
                    base = dev.clone()
                }
                base.join(url).map_err(native)?
            }
            _ => return Err(err("INVALID_URL")),
        })
    }
    pub async fn navigate(&self, id: &str, action: Navigation) -> Result<()> {
        let g = self.get(id).await?.generation;
        self.navigate_generation(id, g, action).await.map(|_| ())
    }
    async fn navigate_generation(&self, id: &str, g: u64, action: Navigation) -> Result<PageInfo> {
        let entry = self.find(id)?;
        let mut p = entry.lock().await;
        p.check(g)?;
        if p.label.is_none() {
            match action {
                Navigation::Navigate(url) => {
                    page_url(&url)?;
                    self.wake(&mut p, Some(url)).await
                }
                Navigation::Reload => self.wake(&mut p, None).await,
                Navigation::Stop => Ok(()),
                _ => Err(err("HISTORY_UNAVAILABLE")),
            }?;
            return Ok(p.info.clone());
        }
        if let Navigation::Navigate(url) = action {
            let v = p.view(&self.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
            let target = self.target(&url)?;
            v.navigate(target.clone()).map_err(native)?;
            self.submitted(&mut p, target);
            return Ok(p.info.clone());
        }
        if matches!(action, Navigation::Back) && !p.info.document.can_go_back
            || matches!(action, Navigation::Forward) && !p.info.document.can_go_forward
        {
            return Err(err("HISTORY_UNAVAILABLE"));
        }
        let stop = matches!(action, Navigation::Stop);
        let v = p.view(&self.0).ok_or(err("WINDOW_UNAVAILABLE"))?;
        let (tx, rx) = oneshot::channel();
        v.with_webview(move |platform| unsafe {
            if tx.is_closed() {
                return;
            }
            let r = platform
                .controller()
                .CoreWebView2()
                .and_then(|core| match action {
                    Navigation::Reload => core.Reload(),
                    Navigation::Back => core.GoBack(),
                    Navigation::Forward => core.GoForward(),
                    _ => core.Stop(),
                });
            let _ = tx.send(r.map_err(|e| e.to_string()));
        })
        .map_err(native)?;
        tokio::time::timeout(Duration::from_secs(3), rx)
            .await
            .map_err(|_| err("NATIVE_TIMEOUT"))?
            .map_err(native)?
            .map_err(|message| FabricError {
                code: "NAVIGATION_FAILED",
                message,
            })?;
        if !stop {
            self.begin_navigation(&mut p)
        }
        Ok(p.info.clone())
    }
}
#[tauri::command]
async fn navigate_page(
    app: AppHandle,
    id: String,
    generation: u64,
    action: Navigation,
) -> Result<PageInfo> {
    Fabric(app)
        .navigate_generation(&id, generation, action)
        .await
}

impl Fabric {
    fn entries(&self) -> Vec<Entry> {
        self.reg().pages.lock().unwrap().values().cloned().collect()
    }
    async fn measure(&self, slot: &Slot) -> Result<Option<Layout>> {
        let channel = self
            .reg()
            .clients
            .lock()
            .unwrap()
            .get(&slot.client)
            .map(|c| c.channel.clone())
            .ok_or(err("WINDOW_UNAVAILABLE"))?;
        let request = serial();
        let (tx, rx) = oneshot::channel();
        self.reg()
            .replies
            .lock()
            .unwrap()
            .insert(request, (slot.client.clone(), tx));
        let sent =
            channel.send(json!({"type":"measure","request":request,"detail":{"to":slot.token}}));
        let reply = if sent.is_ok() {
            tokio::time::timeout(Duration::from_secs(3), rx)
                .await
                .ok()
                .and_then(|r| r.ok())
        } else {
            None
        };
        self.reg().replies.lock().unwrap().remove(&request);
        let Some(value) = reply else { return Ok(None) };
        if value == false {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|_| err("INACTIVE_MOUNT"))
    }
    async fn leave(&self, window: &str) -> Result<()> {
        let mut plans = vec![];
        for entry in self.entries() {
            let p = entry.lock().await;
            if !p
                .view(&self.0)
                .is_some_and(|v| v.window().label() == window)
            {
                continue;
            }
            let mut target = None;
            if p.active().is_some() {
                let choices: Vec<_> = p
                    .history
                    .iter()
                    .rev()
                    .filter(|s| {
                        s.window != window
                            && self.0.get_webview(&s.client).is_some()
                            && !self.reg().closing.lock().unwrap().contains(&s.window)
                    })
                    .cloned()
                    .collect();
                let tokens: Vec<_> = choices.iter().map(|s| &s.token).collect();
                self.event(
                    "windowClosing",
                    &p.info,
                    json!({"detail":{"targets":tokens}}),
                );
                let choice = self
                    .before("beforeWindowClose", &p, json!({"targets":tokens}))
                    .await?;
                for mut slot in choices {
                    if choice.as_ref().is_some_and(|token| token != &slot.token) {
                        continue;
                    }
                    if let Some(layout) = self.measure(&slot).await? {
                        slot.layout = layout;
                        target = Some(slot);
                        break;
                    }
                }
                if choice.is_some() && target.is_none() {
                    return Err(err("INACTIVE_MOUNT"));
                }
                if target.is_some() {
                    self.before("beforeMove", &p, json!({"returning":true}))
                        .await?;
                }
            }
            plans.push((entry.clone(), p.idle, target));
        }
        for (entry, idle, target) in plans {
            let mut p = entry.lock().await;
            if p.idle != idle {
                return Err(err("OPERATION_IN_PROGRESS"));
            }
            if let Some(slot) = target {
                if !p.history.iter().any(|s| s.token == slot.token) {
                    return Err(err("INACTIVE_MOUNT"));
                }
                self.place(&mut p, slot, None).await?;
            } else {
                let v = p.view(&self.0).ok_or(err("WINDOW_UNAVAILABLE"))?;
                Layout::hidden().apply(&v).await?;
                let other = self.0.windows().into_iter().find(|(id, _)| {
                    id != window && !self.reg().closing.lock().unwrap().contains(id)
                });
                if let Some((_, dest)) = other {
                    v.reparent(&dest).map_err(native)?;
                    self.reg()
                        .native_windows
                        .lock()
                        .unwrap()
                        .insert(p.info.generation, dest.label().into());
                } else {
                    self.destroy_native(&mut p, "host-lost")?;
                }
                if p.info.active.is_some() {
                    self.detach(&mut p).await?
                } else if p.label.is_none() {
                    p.info.revision = serial();
                    p.info.state = "logical";
                    self.event("stateChanged", &p.info, json!({}));
                }
            }
            p.history.retain(|s| s.window != window);
        }
        Ok(())
    }
    async fn cleanup(&self, label: String, window: bool, cutoff: u64) {
        for entry in self.entries() {
            let mut p = entry.lock().await;
            let gone = |s: &Slot| {
                if s.created >= cutoff {
                    return false;
                }
                if window {
                    s.window == label
                } else {
                    s.client == label
                }
            };
            let active = p.active().is_some_and(gone);
            let clients = self
                .reg()
                .clients
                .lock()
                .unwrap()
                .values()
                .map(|c| c.id.clone())
                .collect::<HashSet<_>>();
            let count = p.leases.len();
            p.leases.retain(|_, id| clients.contains(id));
            let Page {
                automation, leases, ..
            } = &mut *p;
            automation
                .requests
                .retain(|token, _| leases.contains_key(token));
            p.remove_scripts(&self.0, &clients).await;
            if count != p.leases.len() {
                self.schedule(&mut p)
            }
            if window && p.label.is_some() && p.view(&self.0).is_none() {
                self.reg()
                    .native_windows
                    .lock()
                    .unwrap()
                    .remove(&p.info.generation);
                p.profile_lock = None;
                let native = p.label.take().unwrap();
                let _ = self.0.run_on_main_thread(move || {
                    crate::texture::stop(&native);
                    crate::capture::forget(&native);
                });
                p.info.revision = serial();
                self.destroy_native(&mut p, "host-lost").ok();
            }
            if active && let Some(token) = p.info.active.clone() {
                p.history.retain(|s| s.token == token || !gone(s));
                if !self.fallback(&mut p, &token).await
                    && let Err(e) = self.detach(&mut p).await
                {
                    self.event("error", &p.info, json!({"error":e}));
                }
            }
            p.history.retain(|s| !gone(s));
        }
    }
}
impl Fabric {
    fn client_gone(&self, label: String) {
        if self.reg().clients.lock().unwrap().remove(&label).is_none() {
            return;
        }
        self.disconnect(&label);
        let cutoff = serial();
        let f = self.clone();
        tauri::async_runtime::spawn(async move {
            f.cleanup(label, false, cutoff).await;
        });
    }
}

fn watch_process(webview: Webview) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED as BROWSER_EXIT,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED as RENDER_EXIT,
    };
    let f = Fabric::new(webview.app_handle());
    let label = webview.label().to_owned();
    let _ = webview.with_webview(move |platform| unsafe {
        if let Ok(core) = platform.controller().CoreWebView2() {
            let handler =
                webview2_com::ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut kind = Default::default();
                        args.ProcessFailedKind(&mut kind)?;
                        if matches!(kind, BROWSER_EXIT | RENDER_EXIT) {
                            f.client_gone(label.clone());
                            let f = f.clone();
                            let label = label.clone();
                            tauri::async_runtime::spawn(async move {
                                for entry in f.entries() {
                                    let mut p = entry.lock().await;
                                    if p.label.as_ref() == Some(&label) {
                                        let _ = f.destroy_native(&mut p, "crashed");
                                        f.event("crashed", &p.info, json!({}));
                                        f.schedule(&mut p);
                                        break;
                                    }
                                }
                            });
                        }
                    }
                    Ok(())
                }));
            let mut token = 0;
            let _ = core.add_ProcessFailed(&handler, &mut token);
        }
    });
}
pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    // WebView2 reads this at environment creation, before the first mount.
    // Leave application-supplied browser switches untouched.
    #[cfg(fabric_texture)]
    if std::env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_none() {
        // SAFETY: this plugin is Windows-only. Windows synchronizes process
        // environment mutations, including when other threads are running.
        unsafe {
            std::env::set_var(
                "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
                "--enable-features=msWebView2TextureStream",
            )
        };
    }
    tauri::plugin::Builder::new("webview-fabric")
        .setup(|app, _| {
            app.manage(Registry::default());
            Ok(())
        })
        .on_webview_ready(watch_process)
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                Fabric::new(webview.app_handle()).client_gone(webview.label().to_owned());
            }
        })
        .on_event(|app, event| {
            #[cfg(fabric_texture)]
            if matches!(event, RunEvent::Exit) {
                crate::texture::stop_all();
                return;
            }
            let RunEvent::WindowEvent { label, event, .. } = event else {
                return;
            };
            let f = Fabric::new(app);
            let label = label.clone();
            match event {
                WindowEvent::CloseRequested { api, .. }
                    if f.reg()
                        .native_windows
                        .lock()
                        .unwrap()
                        .values()
                        .any(|id| id == &label) =>
                {
                    api.prevent_close();
                    if !f.reg().closing.lock().unwrap().insert(label.clone()) {
                        return;
                    }
                    tauri::async_runtime::spawn(async move {
                        let result = match f.leave(&label).await {
                            Ok(()) => {
                                f.0.get_window(&label)
                                    .ok_or(err("WINDOW_UNAVAILABLE"))
                                    .and_then(|w| w.destroy().map_err(native))
                            }
                            Err(e) => Err(e),
                        };
                        let Err(error) = result else { return };
                        for page in f.list().await {
                            let affected =
                                f.reg().native_windows.lock().unwrap().get(&page.generation)
                                    == Some(&label);
                            if affected {
                                f.event("error", &page, json!({"error":error}));
                            }
                        }
                        f.reg().closing.lock().unwrap().remove(&label);
                    });
                }
                WindowEvent::Destroyed => {
                    f.reg().closing.lock().unwrap().remove(&label);
                    f.reg().clients.lock().unwrap().retain(|id, c| {
                        if c.window == label {
                            f.disconnect(id);
                            false
                        } else {
                            true
                        }
                    });
                    let cutoff = serial();
                    tauri::async_runtime::spawn(async move {
                        f.cleanup(label, true, cutoff).await;
                    });
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            acquire_page,
            release_page,
            dispatch_script,
            init_script,
            create_page,
            get_page,
            list_pages,
            close_page,
            clear_custom_profile,
            clear_profile_cookies,
            list_cookies,
            get_cookie,
            set_cookie,
            delete_cookie,
            mount_page,
            unmount_page,
            apply_presentation,
            capture_frame,
            forward_mouse,
            forward_keyboard,
            navigate_page,
            subscribe,
            set_hooks,
            resolve_hook
        ])
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Page {
        Page {
            info: PageInfo {
                options: PageOptions {
                    id: "editor".into(),
                    url: "/editor".into(),
                    keep_alive: KeepAlive::default(),
                    profile: UserProfile::default(),
                    preload: false,
                    idle_action: IdleAction::Close,
                    initialization_scripts: vec![],
                    messaging: None,
                },
                native_created: false,
                native_generation: None,
                preloading: false,
                messaging_enabled: false,
                document: DocumentState::default(),
                generation: 1,
                revision: 1,
                state: "logical",
                active: None,
                current_url: "/editor".into(),
                title: String::new(),
                loading: false,
            },
            leases: HashMap::new(),
            automation: Automation::default(),
            history: vec![],
            label: None,
            profile_lock: None,
            idle: 1,
            timer: None,
        }
    }

    #[test]
    fn accepts_app_paths_and_web_urls_only() {
        assert!(matches!(page_url("/settings"), Ok(WebviewUrl::App(_))));
        assert!(matches!(
            page_url("https://example.org"),
            Ok(WebviewUrl::External(_))
        ));
        for url in [
            "file:///tmp/example",
            "//example.org",
            "settings",
            "javascript:alert(1)",
        ] {
            assert_eq!(page_url(url).unwrap_err().code, "INVALID_URL");
        }
    }

    #[test]
    fn profiles_default_to_isolation_and_validate_custom_names() {
        let options: PageOptions = serde_json::from_value(json!({"id":"x","url":"/"})).unwrap();
        assert_eq!(options.profile, UserProfile::Ephemeral);
        let custom: UserProfile = serde_json::from_value(json!({"custom":"work-1"})).unwrap();
        assert!(custom.validate().is_ok());
        assert_ne!(custom_profile_id("Work"), custom_profile_id("work"));
        assert_eq!(options.idle_action, IdleAction::ReleaseNative);
        for name in ["", "../escape", "a/b", "C:", "."] {
            assert!(UserProfile::Custom(name.into()).validate().is_err());
        }
    }

    #[test]
    fn keep_alive_uses_milliseconds_and_boolean_policies() {
        let options: PageOptions = serde_json::from_value(json!({"id":"x","url":"/"})).unwrap();
        assert_eq!(options.keep_alive.delay(), Some(5_000));
        for (value, expected) in [
            (json!(true), None),
            (json!(false), Some(0)),
            (json!(23), Some(23)),
        ] {
            let policy: KeepAlive = serde_json::from_value(value).unwrap();
            assert_eq!(policy.delay(), expected);
        }
        assert!(serde_json::from_value::<KeepAlive>(json!(-1)).is_err());
    }

    #[test]
    fn old_generation_cannot_control_recreated_page() {
        let mut p = page();
        assert!(p.check(1).is_ok());
        p.info.generation = 2;
        assert_eq!(p.check(1).unwrap_err().code, "PAGE_CLOSED");
        p.info.state = "closed";
        assert!(p.check(2).is_err());
    }

    #[test]
    fn history_does_not_reactivate_without_a_commit() {
        let mut p = page();
        for token in ["a", "b"] {
            p.history.push(Slot {
                created: serial(),
                client: token.into(),
                window: token.into(),
                token: token.into(),
                layout: Layout::hidden(),
            });
        }
        p.info.active = Some("b".into());
        assert_eq!(p.active().unwrap().client, "b");
        p.history.pop();
        assert!(p.active().is_none());
        p.info.active = Some("a".into());
        assert_eq!(p.active().unwrap().client, "a");
    }

    #[tokio::test]
    async fn dropping_timer_cancels_idle_wait() {
        let mut p = page();
        let (tx, rx) = oneshot::channel();
        p.timer = Some(tx);
        p.timer = None;
        assert!(rx.await.is_err());
    }
}
