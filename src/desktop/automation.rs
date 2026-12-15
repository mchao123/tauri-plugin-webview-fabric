use super::*;
use webview2_com::{AddScriptToExecuteOnDocumentCreatedCompletedHandler as Added, CoTaskMemPWSTR};
use windows::core::{BOOL, HSTRING, PWSTR};

fn yes() -> bool {
    true
}
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FramePolicy {
    pub allowed_origins: Vec<String>,
    #[serde(default = "yes")]
    pub main_frame_only: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScriptTiming {
    #[default]
    DocumentStart,
    DocumentReady,
    DocumentEnd,
}
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitScript {
    #[serde(flatten)]
    pub policy: FramePolicy,
    pub source: String,
    #[serde(default)]
    pub run_at: ScriptTiming,
}
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentState {
    pub document_id: Option<String>,
    pub navigation_id: Option<String>,
    pub load_state: Option<&'static str>,
    pub load_error: Option<&'static str>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}
impl FramePolicy {
    fn normalize(&mut self) -> Result<()> {
        if self.allowed_origins.is_empty() {
            return Err(err("INVALID_OPTIONS"));
        }
        for origin in &mut self.allowed_origins {
            let Ok(WebviewUrl::External(u)) = page_url(origin) else {
                return Err(err("INVALID_OPTIONS"));
            };
            if origin.contains(['*', '\\', '@'])
                || origin.trim() != origin
                || origin.ends_with("//")
                || u.path() != "/"
                || u.query().is_some()
                || u.fragment().is_some()
                || origin
                    .split_once("://")
                    .is_none_or(|(_, s)| s.trim_end_matches('/').contains('/'))
            {
                return Err(err("INVALID_OPTIONS"));
            }
            *origin = u.origin().ascii_serialization()
        }
        self.allowed_origins.sort();
        self.allowed_origins.dedup();
        Ok(())
    }
}
impl PageOptions {
    pub(super) fn normalize(&mut self) -> Result<()> {
        if let WebviewUrl::External(u) = page_url(&self.url)? {
            self.url = u.to_string()
        }
        if self.preload && self.keep_alive.delay() == Some(0) {
            return Err(err("INVALID_OPTIONS"));
        }
        for s in &mut self.initialization_scripts {
            s.policy.normalize()?
        }
        if let Some(m) = &mut self.messaging {
            m.normalize()?;
            if !m.main_frame_only {
                return Err(err("UNSUPPORTED_CAPABILITY"));
            }
        }
        Ok(())
    }
    pub(super) fn conflict(&self, other: &Self) -> FabricError {
        let mut fields = vec![];
        if self.url != other.url {
            fields.push("url")
        }
        if self.profile != other.profile {
            fields.push("profile")
        }
        if self.keep_alive != other.keep_alive {
            fields.push("keepAlive")
        }
        if self.preload != other.preload {
            fields.push("preload")
        }
        if self.idle_action != other.idle_action {
            fields.push("idleAction")
        }
        if self.initialization_scripts != other.initialization_scripts {
            fields.push("initializationScripts")
        }
        if self.messaging != other.messaging {
            fields.push("messaging")
        }
        FabricError {
            code: "CONFIG_CONFLICT",
            message: fields.join(", "),
        }
    }
}
pub(super) struct Dynamic {
    owner: String,
    js: String,
    registration: Option<String>,
}
#[derive(Default)]
pub(super) struct Automation {
    pub(super) scripts: std::collections::BTreeMap<u64, Dynamic>,
    pub(super) requests: HashMap<String, Channel<Value>>,
    origin: String,
    previous: DocumentState,
    load_timer: Option<oneshot::Sender<()>>,
    // WebView2 can cancel an older navigation before announcing its replacement.
    // Match starts in submission order, including consecutive requests to the same URL.
    pending: std::collections::VecDeque<String>,
}
impl Automation {
    fn accept_start(&mut self, url: &str) -> bool {
        if let Some(index) = self.pending.iter().position(|target| target == url) {
            self.pending.drain(..=index);
        }
        self.pending.is_empty()
    }
    pub(super) fn reset(&mut self) {
        self.load_timer = None;
        self.requests.clear();
        self.pending.clear();
        self.previous = DocumentState::default();
        self.origin.clear();
        for script in self.scripts.values_mut() {
            script.registration = None
        }
    }
}
impl Fabric {
    pub(super) fn check_client(&self, caller: &Webview, id: &str) -> Result<()> {
        if self
            .reg()
            .clients
            .lock()
            .unwrap()
            .get(caller.label())
            .is_some_and(|c| c.id == id)
        {
            Ok(())
        } else {
            Err(err("HANDLE_DISPOSED"))
        }
    }
    pub(super) async fn fallback(&self, p: &mut Page, token: &str) -> bool {
        for mut slot in p.mount_history.clone().into_iter().rev().skip(1) {
            if self.reg().closing.lock().unwrap().contains(&slot.window) {
                continue;
            }
            if let Ok(Some(layout)) = self.measure(&slot).await {
                slot.layout = layout;
                if self
                    .before("beforeMove", p, json!({"returning":true}))
                    .await
                    .is_err()
                {
                    return false;
                }
                if self.place(p, slot, Some(token)).await.is_ok() {
                    return true;
                }
            }
        }
        false
    }
    pub(super) fn submitted(&self, p: &mut Page, target: tauri::Url) {
        p.automation.pending.push_back(target.to_string());
        self.begin_navigation(p);
    }
    pub(super) fn begin_navigation(&self, p: &mut Page) {
        p.timer = None;
        p.idle = serial();
        if p.info.document.document_id.is_some() {
            p.automation.previous = p.info.document.clone();
        }
        p.info.document.navigation_id = Some(serial().to_string());
        p.info.document.document_id = None;
        p.info.document.load_state = None;
        p.info.document.load_error = None;
        p.info.loading = true;
        p.info.revision = serial();
        self.navigation_event(p, "navigationStarted");
        self.event("loading", &p.info, json!({"value":true}));
        let f = self.clone();
        let id = p.info.options.id.clone();
        let navigation = p.info.document.navigation_id.clone();
        let (cancel, rx) = oneshot::channel();
        p.automation.load_timer = Some(cancel);
        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _=rx=>return,
                _=tokio::time::sleep(Duration::from_secs(30))=>{}
            }
            if let Ok(entry) = f.find(&id) {
                let mut p = entry.lock().await;
                if p.info.loading && p.info.document.navigation_id == navigation {
                    f.complete(&mut p, false)
                }
            }
        });
    }
    fn navigation_event(&self, p: &Page, kind: &str) {
        let data = json!({
            "navigationId":p.info.document.navigation_id,
            "documentId":p.info.document.document_id,
            "url":p.info.current_url,
            "isMainFrame":true,
            "isSameDocument":kind=="locationChanged"
        });
        self.event(kind, &p.info, data)
    }
    fn complete(&self, p: &mut Page, success: bool) {
        p.info.revision = serial();
        p.info.loading = false;
        p.automation.load_timer = None;
        p.automation.pending.clear();
        if success {
            p.info.document.load_state = Some("load")
        } else {
            p.info.document.load_error = Some("NAVIGATION_FAILED")
        }
        self.navigation_event(
            p,
            if success {
                "loadFinished"
            } else {
                "loadFailed"
            },
        );
        self.event("loading", &p.info, json!({"value":false}));
        self.schedule(p)
    }
}
#[tauri::command]
pub(super) async fn acquire_page(
    caller: Webview,
    id: String,
    generation: u64,
    client_id: String,
    token: String,
    document_id: Option<String>,
) -> Result<PageInfo> {
    let f = Fabric::new(caller.app_handle());
    let entry = f.find(&id)?;
    let mut p = entry.lock().await;
    p.check(generation)?;
    f.check_client(&caller, &client_id)?;
    if document_id.is_some() && p.info.document.document_id != document_id {
        return Err(err("DOCUMENT_CHANGED"));
    }
    f.wake(&mut p, None).await?;
    p.timer = None;
    p.idle = serial();
    if p.leases.contains_key(&token) {
        return Err(err("INVALID_OPTIONS"));
    }
    if let Err(e) = f.check_client(&caller, &client_id) {
        f.schedule(&mut p);
        return Err(e);
    }
    p.leases.insert(token, client_id);
    Ok(p.info.clone())
}
#[tauri::command]
pub(super) async fn release_page(
    caller: Webview,
    id: String,
    generation: u64,
    client_id: String,
    token: String,
    polling: Option<bool>,
) -> Result<()> {
    let f = Fabric::new(caller.app_handle());
    let Ok(entry) = f.find(&id) else {
        return Ok(());
    };
    let mut p = entry.lock().await;
    if p.check(generation).is_ok() && p.leases.get(&token) == Some(&client_id) {
        p.leases.remove(&token);
        if p.automation.requests.remove(&token).is_some()
            && polling == Some(true)
            && let Some(view) = p.view(&f.0)
        {
            // Stop a pending renderer loop on timeout, abort or handle disposal.
            let _ = view.eval(format!(
                "window.dispatchEvent(new Event({}))",
                json!(format!("wf-poll-{token}"))
            ));
        }
        f.schedule(&mut p)
    }
    Ok(())
}
impl InitScript {
    pub(super) fn js(&self, index: u64) -> String {
        let main = self.policy.main_frame_only;
        let origins = json!(self.policy.allowed_origins);
        let phase = match self.run_at {
            ScriptTiming::DocumentStart => "document-start",
            ScriptTiming::DocumentReady => "document-ready",
            ScriptTiming::DocumentEnd => "document-end",
        };
        let source = &self.source;
        let run = format!(
            r#"()=>{{try{{(function(){{
{source}
}}).call(window)}}catch(e){{window.__wfControl?.error({index},String(e),"{phase}")}}}}"#
        );
        let body = match self.run_at {
            ScriptTiming::DocumentStart => format!("({run})()"),
            ScriptTiming::DocumentReady => {
                format!("document.addEventListener('DOMContentLoaded',{run},{{once:true}})")
            }
            ScriptTiming::DocumentEnd => {
                format!("window.addEventListener('load',{run},{{once:true}})")
            }
        };
        format!(
            "(()=>{{if(({main}&&window!==top)||!/^https?:$/.test(location.protocol)||!{origins}.includes(window.origin))return;{body}}})()"
        )
    }
}
async fn registration(v: &Webview, js: String, remove: bool) -> Result<String> {
    let (tx, rx) = oneshot::channel();
    v.with_webview(move |w| unsafe {
        let result = (|| -> windows::core::Result<()> {
            let core = w.controller().CoreWebView2()?;
            if remove {
                core.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(js))?;
                let _ = tx.send(Ok(String::new()));
            } else {
                core.AddScriptToExecuteOnDocumentCreated(
                    &HSTRING::from(js),
                    &Added::create(Box::new(move |r, id| {
                        let _ = tx.send(r.map(|_| id).map_err(native));
                        Ok(())
                    })),
                )?;
            }
            Ok(())
        })();
        let _ = result;
    })
    .map_err(native)?;
    rx.await.map_err(native)?
}
impl Page {
    async fn remove_script(&mut self, app: &AppHandle, key: u64) -> Result<()> {
        if let Some(s) = self.automation.scripts.get(&key)
            && let Some(id) = &s.registration
            && let Some(v) = self.view(app)
        {
            registration(&v, id.clone(), true).await?;
        }
        self.automation.scripts.remove(&key);
        Ok(())
    }
    pub(super) async fn remove_scripts(&mut self, app: &AppHandle, clients: &HashSet<String>) {
        let keys: Vec<_> = self
            .automation
            .scripts
            .iter()
            .filter(|(_, s)| !clients.contains(&s.owner))
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            let _ = self.remove_script(app, key).await;
        }
    }
}
#[tauri::command]
pub(super) async fn init_script(
    caller: Webview,
    id: String,
    generation: u64,
    client_id: String,
    script: Option<InitScript>,
    key: Option<u64>,
) -> Result<u64> {
    let f = Fabric::new(caller.app_handle());
    let entry = match f.find(&id) {
        Ok(e) => e,
        Err(_) if key.is_some() => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut p = entry.lock().await;
    if let Some(key) = key {
        if p.check(generation).is_ok()
            && p.automation
                .scripts
                .get(&key)
                .is_some_and(|s| s.owner == client_id)
        {
            p.remove_script(&f.0, key).await?
        }
        return Ok(key);
    }
    p.check(generation)?;
    f.check_client(&caller, &client_id)?;
    let mut script = script.ok_or(err("INVALID_OPTIONS"))?;
    script.policy.normalize()?;
    let key = serial();
    let js = script.js(key);
    let registration = if let Some(v) = p.view(&f.0) {
        Some(registration(&v, js.clone(), false).await?)
    } else {
        None
    };
    p.automation.scripts.insert(
        key,
        Dynamic {
            owner: client_id,
            js,
            registration,
        },
    );
    Ok(key)
}
enum Signal {
    Packet(String, Value),
    Source(String, bool),
    History(bool, bool),
    Failed(u64),
    Started(u64, bool, String),
}
impl Fabric {
    pub(super) fn bootstrap(p: &Page) -> Result<(String, String)> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(native)?;
        let key = format!("{:x}", u128::from_le_bytes(bytes));
        let origins = p
            .info
            .options
            .messaging
            .as_ref()
            .map(|m| m.allowed_origins.as_slice())
            .unwrap_or_default();
        // The cursor tag crosses frames. Never expose the native packet key to postMessage.
        getrandom::fill(&mut bytes).map_err(native)?;
        let cursor_tag = format!("{:x}", u128::from_le_bytes(bytes));
        let js = format!(
            "({})({},{},{});",
            include_str!("bootstrap.js"),
            json!(key),
            json!(origins),
            json!(cursor_tag)
        );
        Ok((key, js))
    }
    pub(super) async fn observe(&self, v: &Webview, p: &mut Page, key: String) -> Result<()> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (done, installed) = oneshot::channel();
        v.with_webview(move |w| unsafe {
            let result = (|| -> windows::core::Result<()> {
                let core = w.controller().CoreWebView2()?;
                let mut token = 0;
                let out = tx.clone();
                core.add_WebMessageReceived(
                    &webview2_com::WebMessageReceivedEventHandler::create(Box::new(
                        move |_, args| {
                            if let Some(args) = args {
                                let mut data = PWSTR::null();
                                args.TryGetWebMessageAsString(&mut data)?;
                                if let Ok(packet) = serde_json::from_str::<Value>(
                                    &CoTaskMemPWSTR::from(data).to_string(),
                                ) && packet["key"] == key
                                {
                                    let mut url = PWSTR::null();
                                    args.Source(&mut url)?;
                                    let _ = out.send(Signal::Packet(
                                        CoTaskMemPWSTR::from(url).to_string(),
                                        packet,
                                    ));
                                }
                            }
                            Ok(())
                        },
                    )),
                    &mut token,
                )?;
                let out = tx.clone();
                core.add_SourceChanged(
                    &webview2_com::SourceChangedEventHandler::create(Box::new(
                        move |core, args| {
                            if let (Some(core), Some(args)) = (core, args) {
                                let mut url = PWSTR::null();
                                let mut new = BOOL::default();
                                args.IsNewDocument(&mut new)?;
                                core.Source(&mut url)?;
                                let _ = out.send(Signal::Source(
                                    CoTaskMemPWSTR::from(url).to_string(),
                                    new.as_bool(),
                                ));
                            }
                            Ok(())
                        },
                    )),
                    &mut token,
                )?;
                let out = tx.clone();
                core.add_HistoryChanged(
                    &webview2_com::HistoryChangedEventHandler::create(Box::new(move |core, _| {
                        if let Some(core) = core {
                            let (mut back, mut forward) = (BOOL::default(), BOOL::default());
                            core.CanGoBack(&mut back)?;
                            core.CanGoForward(&mut forward)?;
                            let _ = out.send(Signal::History(back.as_bool(), forward.as_bool()));
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
                let out = tx.clone();
                core.add_NavigationStarting(
                    &webview2_com::NavigationStartingEventHandler::create(Box::new(
                        move |_, args| {
                            if let Some(args) = args {
                                let mut id = 0;
                                let mut redirect = BOOL::default();
                                args.NavigationId(&mut id)?;
                                args.IsRedirected(&mut redirect)?;
                                let mut uri = PWSTR::null();
                                args.Uri(&mut uri)?;
                                let _ = out.send(Signal::Started(
                                    id,
                                    redirect.as_bool(),
                                    CoTaskMemPWSTR::from(uri).to_string(),
                                ));
                            }
                            Ok(())
                        },
                    )),
                    &mut token,
                )?;
                core.add_NavigationCompleted(
                    &webview2_com::NavigationCompletedEventHandler::create(Box::new(
                        move |_, args| {
                            if let Some(args) = args {
                                let mut ok = BOOL::default();
                                let mut id = 0;
                                args.NavigationId(&mut id)?;
                                args.IsSuccess(&mut ok)?;
                                if !ok.as_bool() {
                                    let _ = tx.send(Signal::Failed(id));
                                }
                            }
                            Ok(())
                        },
                    )),
                    &mut token,
                )?;
                Ok(())
            })();
            let _ = done.send(result.map_err(native));
        })
        .map_err(native)?;
        installed.await.map_err(native)??;
        let f = self.clone();
        let id = p.info.options.id.clone();
        let label = v.label().to_owned();
        tauri::async_runtime::spawn(async move {
            let mut current = None;
            while let Some(signal) = rx.recv().await {
                let Ok(entry) = f.find(&id) else { break };
                let mut p = entry.lock().await;
                if p.label.as_ref() != Some(&label) {
                    break;
                }
                match signal {
                    Signal::Started(id, redirect, url) => {
                        if !redirect && !p.automation.pending.is_empty() {
                            p.automation.accept_start(&url);
                            current = Some(id);
                            continue;
                        }
                        if !redirect && (!p.info.loading || p.info.document.document_id.is_some()) {
                            f.begin_navigation(&mut p)
                        }
                        current = Some(id)
                    }
                    Signal::Source(ref url, false)
                        if !p.automation.pending.is_empty() && !p.automation.accept_start(url) =>
                    {
                        continue;
                    }
                    _ if !p.automation.pending.is_empty() => continue,
                    Signal::Failed(id) if current.is_none_or(|n| n == id) && p.info.loading => {
                        f.complete(&mut p, false)
                    }
                    Signal::Failed(_) => {}
                    Signal::Packet(url, data) => f.packet(&mut p, url, data),
                    Signal::History(back, forward) => {
                        p.info.document.can_go_back = back;
                        p.info.document.can_go_forward = forward;
                        p.info.revision = serial();
                        f.event("historyChanged", &p.info, json!({}))
                    }
                    Signal::Source(url, new) => {
                        if url == "about:blank" {
                            continue;
                        }
                        p.info.current_url = url.clone();
                        p.info.revision = serial();
                        if !new
                            && p.info.document.document_id.is_none()
                            && p.automation.previous.document_id.is_some()
                        {
                            p.info.document.document_id = p.automation.previous.document_id.clone();
                            p.info.document.load_state = p.automation.previous.load_state;
                            p.info.loading = p.info.document.load_state != Some("load");
                            if !p.info.loading {
                                p.automation.load_timer = None;
                            }
                            f.schedule(&mut p);
                        }
                        f.event("url", &p.info, json!({"value":url}));
                        if !new {
                            f.navigation_event(&p, "locationChanged")
                        }
                    }
                }
            }
        });
        for s in p.automation.scripts.values_mut() {
            s.registration = Some(registration(v, s.js.clone(), false).await?)
        }
        Ok(())
    }
    fn packet(&self, p: &mut Page, url: String, data: Value) {
        let Some(doc) = data["id"].as_str() else {
            return;
        };
        let Ok(source) = tauri::Url::parse(&url) else {
            return;
        };
        let origin = source.origin().ascii_serialization();
        let kind = data["type"].as_str().unwrap_or_default();
        if kind == "commit" {
            if p.automation.previous.document_id.as_deref() == Some(doc) {
                return;
            }
            if p.info.document.document_id.as_deref() != Some(doc) {
                if !p.info.loading || p.info.document.document_id.is_some() {
                    self.begin_navigation(p)
                }
                p.automation.origin = origin;
                p.info.current_url = url.clone();
                p.info.document.document_id = Some(doc.into());
                p.info.document.load_state = Some("committed");
                p.info.revision = serial();
                self.navigation_event(p, "navigationCommitted");
                self.event("url", &p.info, json!({"value":url}));
            }
            if let Some(v) = p.view(&self.0) {
                let _ = v.eval(format!(
                    "if(window.__wfControl?.id==={})window.__wfControl.ack()",
                    json!(doc)
                ));
            }
            return;
        }
        if p.info.document.document_id.as_deref() != Some(doc) || origin != p.automation.origin {
            return;
        }
        match kind {
            "cursor" => {
                if let Some(slot) = p.active()
                    && slot.layout.presentation == Presentation::Preview
                    && let Some(client) = self.reg().clients.lock().unwrap().get(&slot.client)
                {
                    let _ = client
                        .channel
                        .send(json!({"type":"cursor","token":slot.token,"cursor":data["cursor"]}));
                }
            }
            "dom" => {
                p.info.document.load_state = Some("dom-ready");
                p.info.revision = serial();
                self.navigation_event(p, "domReady")
            }
            "load" => self.complete(p, true),
            "message"
                if p.info
                    .options
                    .messaging
                    .as_ref()
                    .is_some_and(|m| m.allowed_origins.contains(&origin)) =>
            {
                let message = json!({
                    "payload":data["payload"],
                    "origin":origin,
                    "documentId":doc,
                    "frameId":"main",
                    "isMainFrame":true
                });
                self.event(
                    "message",
                    &p.info,
                    json!({"name":data["name"],"message":message}),
                )
            }
            "result" => {
                if let Some(token) = data["token"].as_str()
                    && let Some(channel) = p.automation.requests.remove(token)
                {
                    let _ = channel.send(json!({
                        "result":data["result"],
                        "error":data["error"],
                        "message":data["message"]
                    }));
                }
            }
            "error" => {
                let error = json!({
                    "code":"SCRIPT_ERROR",
                    "message":data["message"],
                    "index":data["index"],
                    "phase":data["phase"],
                    "documentId":doc
                });
                self.event("error", &p.info, json!({"error":error}))
            }
            _ => {}
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Dispatch {
    Eval(String),
    Evaluate { source: String, args: Value },
    Send { name: String, payload: Value },
}
#[tauri::command]
pub(super) async fn dispatch_script(
    caller: Webview,
    id: String,
    generation: u64,
    document_id: String,
    token: String,
    action: Dispatch,
    channel: Channel<Value>,
) -> Result<()> {
    let f = Fabric::new(caller.app_handle());
    let entry = f.find(&id)?;
    let mut p = entry.lock().await;
    p.check(generation)?;
    let owner = f
        .reg()
        .clients
        .lock()
        .unwrap()
        .get(caller.label())
        .map(|c| c.id.clone())
        .ok_or(err("HANDLE_DISPOSED"))?;
    if p.leases.get(&token) != Some(&owner) {
        return Err(err("NATIVE_UNAVAILABLE"));
    }
    if p.info.document.document_id.as_ref() != Some(&document_id) {
        return Err(err("DOCUMENT_CHANGED"));
    }
    let v = p.view(&f.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
    let body = match action {
        Dispatch::Eval(source) => format!(
            "try{{(function(){{\n{source}\n}}).call(window)}}catch(e){{c.error(null,String(e))}}"
        ),
        Dispatch::Evaluate { source, args } => format!(
            "c.run({},()=>({source})(...JSON.parse({})))",
            json!(token),
            json!(args.to_string())
        ),
        Dispatch::Send { name, payload } => {
            let policy = p
                .info
                .options
                .messaging
                .as_ref()
                .ok_or(err("BRIDGE_DISABLED"))?;
            if !policy.allowed_origins.contains(&p.automation.origin) {
                return Err(err("ORIGIN_NOT_ALLOWED"));
            }
            format!(
                "c.run({},()=>c.send({},JSON.parse({})))",
                json!(token),
                json!(name),
                json!(payload.to_string())
            )
        }
    };
    p.automation.requests.insert(token, channel);
    drop(p);
    // Check again inside the renderer. A navigation can commit after the IPC check.
    let js = format!(
        "(()=>{{const c=window.__wfControl;if(c?.id!=={})return false;{body};return true}})()",
        json!(document_id)
    );
    let (tx, rx) = oneshot::channel();
    v.with_webview(move |w| unsafe {
        if let Ok(core) = w.controller().CoreWebView2() {
            let handler =
                webview2_com::ExecuteScriptCompletedHandler::create(Box::new(move |r, value| {
                    let _ = tx.send(r.map(|_| value).map_err(native));
                    Ok(())
                }));
            let _ = core.ExecuteScript(&HSTRING::from(js), &handler);
        }
    })
    .map_err(native)?;
    match rx.await.map_err(native)??.as_str() {
        "true" => Ok(()),
        "false" => Err(err("DOCUMENT_CHANGED")),
        _ => Err(err("SCRIPT_ERROR")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(origins: Value) -> PageOptions {
        serde_json::from_value(json!({
            "id":"example", "url":"https://EXAMPLE.com:443",
            "initializationScripts":[{"source":"privateSource","allowedOrigins":origins}]
        }))
        .unwrap()
    }

    #[test]
    fn superseded_native_starts_are_ignored_until_latest_request() {
        let mut state = Automation::default();
        state.pending.extend(["a".into(), "b".into(), "b".into()]);
        assert!(!state.accept_start("unrelated"));
        assert!(!state.accept_start("a"));
        assert!(!state.accept_start("b"));
        assert!(state.accept_start("b"));
    }

    #[test]
    fn normalize_origins_and_hide_script_configuration() {
        let mut a = config(json!([
            "https://example.com",
            "https://example.com:443",
            "http://localhost:1234"
        ]));
        let mut b = config(json!(["http://localhost:1234", "https://EXAMPLE.COM/"]));
        a.normalize().unwrap();
        b.normalize().unwrap();
        assert_eq!(a, b);
        assert_eq!(a.url, "https://example.com/");
        assert!(json!(a).get("initializationScripts").is_none());
        b.initialization_scripts[0].source.clear();
        assert_eq!(a.conflict(&b).message, "initializationScripts");
    }

    #[test]
    fn reject_invalid_policies_before_building_webview() {
        for list in [
            json!([]),
            json!(["*"]),
            json!(["https://*.example.com"]),
            json!(["https://example.com/a"]),
            json!(["https://example.com?x"]),
            json!(["data:text/plain,test"]),
        ] {
            assert_eq!(
                config(list).normalize().unwrap_err().code,
                "INVALID_OPTIONS"
            );
        }
        let mut options = config(json!(["https://example.com"]));
        options.messaging = Some(FramePolicy {
            allowed_origins: vec!["https://example.com".into()],
            main_frame_only: false,
        });
        assert_eq!(
            options.normalize().unwrap_err().code,
            "UNSUPPORTED_CAPABILITY"
        );
        options.messaging = None;
        options.preload = true;
        options.keep_alive = KeepAlive::Enabled(false);
        assert_eq!(options.normalize().unwrap_err().code, "INVALID_OPTIONS");
    }
}
