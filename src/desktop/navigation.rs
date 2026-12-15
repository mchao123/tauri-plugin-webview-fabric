use super::*;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Navigation {
    Navigate(String),
    Reload,
    Back,
    Forward,
    Stop,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(super) enum Jump {
    Offset(i32),
    Entry { id: i32, native_generation: u64 },
}
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Action {
    Basic(Navigation),
    Jump(Jump),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: i32,
    pub url: String,
    pub title: String,
    #[serde(alias = "userTypedURL")]
    pub user_typed_url: String,
    pub transition_type: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySnapshot {
    pub current_index: i32,
    pub entries: Vec<HistoryEntry>,
    #[serde(default)]
    pub native_generation: u64,
}

impl HistorySnapshot {
    fn resolve(&self, jump: Jump) -> Result<i32> {
        let target = match jump {
            Jump::Offset(offset) => self
                .current_index
                .checked_add(offset)
                .and_then(|index| self.entries.get(index as usize)),
            Jump::Entry {
                id,
                native_generation,
            } => {
                if self.native_generation != native_generation {
                    return Err(err("STALE_HISTORY_ENTRY"));
                }
                self.entries.iter().find(|entry| entry.id == id)
            }
        };
        target
            .map(|entry| entry.id)
            .ok_or(err("HISTORY_UNAVAILABLE"))
    }
}

async fn command(view: &Webview, method: &str, params: Value) -> Result<Value> {
    crate::devtools::invoke(view, method, params, Duration::from_secs(3))
        .await
        .map_err(native)
}

async fn history(view: &Webview, p: &Page) -> Result<HistorySnapshot> {
    let mut snapshot: HistorySnapshot =
        serde_json::from_value(command(view, "Page.getNavigationHistory", json!({})).await?)
            .map_err(native)?;
    snapshot.native_generation = p.info.native_generation.ok_or(err("NATIVE_UNAVAILABLE"))?;
    Ok(snapshot)
}

#[tauri::command]
pub(super) async fn get_history(
    app: AppHandle,
    id: String,
    generation: u64,
) -> Result<HistorySnapshot> {
    Fabric(app).get_history(&id, generation).await
}

#[tauri::command]
pub(super) async fn clear_history(app: AppHandle, id: String, generation: u64) -> Result<PageInfo> {
    Fabric(app).clear_history(&id, generation).await
}

impl Fabric {
    /// Read the live WebView's navigation stack without waking a cold page.
    pub async fn get_history(&self, id: &str, generation: u64) -> Result<HistorySnapshot> {
        let entry = self.find(id)?;
        let p = entry.lock().await;
        p.check(generation)?;
        history(&p.view(&self.0).ok_or(err("NATIVE_UNAVAILABLE"))?, &p).await
    }

    /// Keep the current entry and discard both directions of the navigation stack.
    pub async fn clear_history(&self, id: &str, generation: u64) -> Result<PageInfo> {
        let entry = self.find(id)?;
        let mut p = entry.lock().await;
        p.check(generation)?;
        let view = p.view(&self.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
        if p.info.loading {
            return Err(err("PAGE_BUSY"));
        }
        command(&view, "Page.resetNavigationHistory", json!({})).await?;
        let snapshot = history(&view, &p).await?;
        p.info.document.can_go_back = snapshot.current_index > 0;
        p.info.document.can_go_forward =
            (snapshot.current_index + 1) < snapshot.entries.len() as i32;
        p.info.revision = serial();
        self.event("historyChanged", &p.info, json!({}));
        if snapshot.entries.len() != 1 {
            return Err(err("HISTORY_UNAVAILABLE"));
        }
        Ok(p.info.clone())
    }

    /// Visit an entry returned by get_history on this native instance.
    pub async fn go_to_entry(
        &self,
        id: &str,
        generation: u64,
        native_generation: u64,
        entry_id: i32,
    ) -> Result<PageInfo> {
        self.navigate_generation(
            id,
            generation,
            Action::Jump(Jump::Entry {
                id: entry_id,
                native_generation,
            }),
        )
        .await
    }
    /// Navigate relative to the current entry. Zero reloads the document.
    pub async fn go(&self, id: &str, generation: u64, offset: i32) -> Result<PageInfo> {
        self.navigate_generation(id, generation, Action::Jump(Jump::Offset(offset)))
            .await
    }

    pub(super) fn target(&self, url: &str) -> Result<tauri::Url> {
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
        self.navigate_generation(id, g, Action::Basic(action))
            .await
            .map(|_| ())
    }
    async fn navigate_generation(&self, id: &str, g: u64, action: Action) -> Result<PageInfo> {
        let entry = self.find(id)?;
        let mut p = entry.lock().await;
        p.check(g)?;
        let action = match action {
            Action::Basic(action) => action,
            Action::Jump(Jump::Offset(-1)) => Navigation::Back,
            Action::Jump(Jump::Offset(0)) => Navigation::Reload,
            Action::Jump(Jump::Offset(1)) => Navigation::Forward,
            Action::Jump(jump) => {
                let view = p.view(&self.0).ok_or(err("HISTORY_UNAVAILABLE"))?;
                let snapshot = history(&view, &p).await?;
                let target = snapshot.resolve(jump)?;
                if snapshot
                    .entries
                    .get(snapshot.current_index as usize)
                    .is_none_or(|e| e.id != target)
                {
                    command(
                        &view,
                        "Page.navigateToHistoryEntry",
                        json!({"entryId":target}),
                    )
                    .await?;
                    self.begin_navigation(&mut p);
                }
                return Ok(p.info.clone());
            }
        };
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
        with_controller(&v, "NAVIGATION_FAILED", move |controller| unsafe {
            let core = controller.CoreWebView2()?;
            match action {
                Navigation::Reload => core.Reload(),
                Navigation::Back => core.GoBack(),
                Navigation::Forward => core.GoForward(),
                Navigation::Stop => core.Stop(),
                Navigation::Navigate(_) => unreachable!("URL handled before controller dispatch"),
            }
        })
        .await?;
        if !stop {
            self.begin_navigation(&mut p)
        }
        Ok(p.info.clone())
    }
}
#[tauri::command]
pub(super) async fn navigate_page(
    app: AppHandle,
    id: String,
    generation: u64,
    action: Action,
) -> Result<PageInfo> {
    Fabric(app)
        .navigate_generation(&id, generation, action)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_duplicate_urls_by_id_and_checks_bounds_and_generation() {
        let snapshot: HistorySnapshot = serde_json::from_value(json!({
            "currentIndex":1, "nativeGeneration":7,
            "entries":[
                {"id":23,"url":"/","title":"one","userTypedURL":"/","transitionType":"link"},
                {"id":42,"url":"/","title":"two","userTypedURL":"/","transitionType":"link"}
            ]
        }))
        .unwrap();
        assert_eq!(snapshot.resolve(Jump::Offset(-1)).unwrap(), 23);
        assert_eq!(
            snapshot
                .resolve(Jump::Entry {
                    id: 42,
                    native_generation: 7
                })
                .unwrap(),
            42
        );
        for n in [i32::MIN, -2, 1, i32::MAX] {
            assert_eq!(
                snapshot.resolve(Jump::Offset(n)).unwrap_err().code,
                "HISTORY_UNAVAILABLE"
            );
        }
        assert_eq!(
            snapshot
                .resolve(Jump::Entry {
                    id: 42,
                    native_generation: 6
                })
                .unwrap_err()
                .code,
            "STALE_HISTORY_ENTRY"
        );
    }
}
