use super::*;
use tauri::webview::cookie::{Cookie, SameSite, time::OffsetDateTime};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CookieSameSite {
    Strict,
    Lax,
    None,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CookieKey {
    pub name: String,
    pub domain: Option<String>,
    pub path: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageCookie {
    #[serde(flatten)]
    pub key: CookieKey,
    pub value: String,
    /// Unix milliseconds, or None for a session cookie.
    pub expires: Option<i64>,
    pub secure: Option<bool>,
    pub same_site: Option<CookieSameSite>,
}

impl From<Cookie<'static>> for PageCookie {
    fn from(c: Cookie<'static>) -> Self {
        Self {
            key: CookieKey {
                name: c.name().into(),
                domain: c.domain().map(String::from),
                path: c.path().map(String::from),
            },
            value: c.value().into(),
            expires: c.expires_datetime().map(|t| t.unix_timestamp() * 1000),
            secure: c.secure(),
            same_site: c.same_site().map(|site| match site {
                SameSite::Strict => CookieSameSite::Strict,
                SameSite::Lax => CookieSameSite::Lax,
                SameSite::None => CookieSameSite::None,
            }),
        }
    }
}

impl CookieKey {
    fn scope<'a>(&'a self, url: &'a tauri::Url) -> Result<(&'a str, &'a str)> {
        let host = url.host_str().ok_or(err("INVALID_URL"))?;
        let path = self.path.as_deref().unwrap_or("/");
        if self
            .domain
            .as_deref()
            .is_some_and(|d| !d.eq_ignore_ascii_case(host))
            || !path.starts_with('/')
            || path.contains([';', '\0', '\r', '\n'])
            || !url
                .path()
                .strip_prefix(path)
                .is_some_and(|rest| rest.is_empty() || path.ends_with('/') || rest.starts_with('/'))
            || self.name.is_empty()
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        {
            return Err(err("INVALID_COOKIE"));
        }
        Ok((host, path))
    }
}

impl PageCookie {
    fn native_cookie(&self, url: &tauri::Url) -> Result<Cookie<'static>> {
        let (host, path) = self.key.scope(url)?;
        let secure = self.secure.unwrap_or(url.scheme() == "https");
        if self.value.contains([';', '\0', '\r', '\n'])
            || (matches!(self.same_site, Some(CookieSameSite::None)) && !secure)
            || (secure && url.scheme() != "https")
        {
            return Err(err("INVALID_COOKIE"));
        }
        let mut cookie = Cookie::new(self.key.name.clone(), self.value.clone());
        cookie.set_domain(host.to_owned());
        cookie.set_path(path.to_owned());
        cookie.set_secure(secure);
        cookie.set_same_site(match self.same_site.unwrap_or(CookieSameSite::Lax) {
            CookieSameSite::Strict => SameSite::Strict,
            CookieSameSite::Lax => SameSite::Lax,
            CookieSameSite::None => SameSite::None,
        });
        if let Some(ms) = self.expires {
            let time = OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000))
                .map_err(|_| err("INVALID_COOKIE"))?;
            cookie.set_expires(time);
        }
        Ok(cookie)
    }
}

enum Access {
    Read,
    Write,
}

fn select_cookie(cookies: Vec<Cookie<'static>>, key: &CookieKey) -> Option<PageCookie> {
    cookies
        .into_iter()
        .filter(|c| {
            c.http_only() != Some(true)
                && c.name() == key.name
                && key
                    .domain
                    .as_deref()
                    .is_none_or(|d| c.domain().is_some_and(|host| host.eq_ignore_ascii_case(d)))
                && key.path.as_deref().is_none_or(|p| c.path() == Some(p))
        })
        .max_by_key(|c| c.path().unwrap_or("").len())
        .map(PageCookie::from)
}

impl Fabric {
    async fn with_cookies<T: Send + 'static>(
        &self,
        id: &str,
        generation: u64,
        document_id: &str,
        access: Access,
        operation: impl FnOnce(&Webview, &tauri::Url, Vec<Cookie<'static>>) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        let entry = self.find(id)?;
        let page = entry.lock().await;
        page.check(generation)?;
        let view = page.view(&self.0).ok_or(err("NATIVE_UNAVAILABLE"))?;
        if page.info.document.document_id.as_deref() != Some(document_id) {
            return Err(err("DOCUMENT_CHANGED"));
        }
        let expected = self.target(&page.info.current_url)?;
        let native_generation = page.info.native_generation;
        let current_url = page.info.current_url.clone();
        // Mutations stay serialized with navigation. Readers validate the snapshot on return.
        if matches!(access, Access::Read) {
            drop(page);
        }
        // WebView2 pumps messages while querying cookies. Keep the caller off the UI thread.
        let task = tauri::async_runtime::spawn_blocking(move || {
            let url = view.url().map_err(native)?;
            if !matches!(url.scheme(), "http" | "https") || url != expected {
                return Err(err("DOCUMENT_CHANGED"));
            }
            let cookies = view.cookies_for_url(url.clone()).map_err(native)?;
            if view.url().map_err(native)? != url {
                return Err(err("DOCUMENT_CHANGED"));
            }
            operation(&view, &url, cookies)
        });
        if matches!(access, Access::Write) {
            return task.await.map_err(native)?;
        }
        let result = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .map_err(|_| err("COOKIE_QUERY_TIMEOUT"))?
            .map_err(native)??;
        let page = entry.lock().await;
        page.check(generation)?;
        if page.info.native_generation != native_generation
            || page.info.document.document_id.as_deref() != Some(document_id)
            || page.info.current_url != current_url
        {
            return Err(err("DOCUMENT_CHANGED"));
        }
        Ok(result)
    }

    /// List non-HttpOnly cookies matching the live document URL.
    pub async fn list_cookies(
        &self,
        id: &str,
        generation: u64,
        document_id: &str,
    ) -> Result<Vec<PageCookie>> {
        self.with_cookies(
            id,
            generation,
            document_id,
            Access::Read,
            |_, _, cookies| {
                Ok(cookies
                    .into_iter()
                    .filter(|c| c.http_only() != Some(true))
                    .map(PageCookie::from)
                    .collect())
            },
        )
        .await
    }

    /// Find a visible cookie by name and optional exact domain/path. Longest path wins.
    pub async fn get_cookie(
        &self,
        id: &str,
        generation: u64,
        document_id: &str,
        key: CookieKey,
    ) -> Result<Option<PageCookie>> {
        self.with_cookies(
            id,
            generation,
            document_id,
            Access::Read,
            move |_, _, cookies| Ok(select_cookie(cookies, &key)),
        )
        .await
    }

    /// Write a host cookie for the current document.
    pub async fn set_cookie(
        &self,
        id: &str,
        generation: u64,
        document_id: &str,
        cookie: PageCookie,
    ) -> Result<()> {
        self.with_cookies(
            id,
            generation,
            document_id,
            Access::Write,
            move |view, url, cookies| {
                let item = cookie.native_cookie(url)?;
                if cookies
                    .iter()
                    .any(|c| c.name() == item.name() && c.http_only() == Some(true))
                {
                    return Err(err("COOKIE_PROTECTED"));
                }
                view.set_cookie(item).map_err(native)
            },
        )
        .await
    }

    /// Delete a matching host cookie. Missing cookies are ignored.
    pub async fn delete_cookie(
        &self,
        id: &str,
        generation: u64,
        document_id: &str,
        key: CookieKey,
    ) -> Result<()> {
        self.with_cookies(
            id,
            generation,
            document_id,
            Access::Write,
            move |view, url, cookies| {
                let (host, path) = key.scope(url)?;
                if let Some(item) = cookies.into_iter().find(|c| {
                    c.name() == key.name && c.domain() == Some(host) && c.path() == Some(path)
                }) {
                    if item.http_only() == Some(true) {
                        return Err(err("COOKIE_PROTECTED"));
                    }
                    view.delete_cookie(item).map_err(native)?;
                }
                Ok(())
            },
        )
        .await
    }
}

#[tauri::command]
pub(super) async fn list_cookies(
    app: AppHandle,
    id: String,
    generation: u64,
    document_id: String,
) -> Result<Vec<PageCookie>> {
    Fabric(app)
        .list_cookies(&id, generation, &document_id)
        .await
}

#[tauri::command]
pub(super) async fn get_cookie(
    app: AppHandle,
    id: String,
    generation: u64,
    document_id: String,
    key: CookieKey,
) -> Result<Option<PageCookie>> {
    Fabric(app)
        .get_cookie(&id, generation, &document_id, key)
        .await
}

#[tauri::command]
pub(super) async fn set_cookie(
    app: AppHandle,
    id: String,
    generation: u64,
    document_id: String,
    cookie: PageCookie,
) -> Result<()> {
    Fabric(app)
        .set_cookie(&id, generation, &document_id, cookie)
        .await
}

#[tauri::command]
pub(super) async fn delete_cookie(
    app: AppHandle,
    id: String,
    generation: u64,
    document_id: String,
    key: CookieKey,
) -> Result<()> {
    Fabric(app)
        .delete_cookie(&id, generation, &document_id, key)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_prefers_longest_visible_path_and_supports_exact_filters() {
        let cookies = vec![
            Cookie::parse("theme=hidden; Path=/docs/a; HttpOnly").unwrap(),
            Cookie::parse("theme=docs; Path=/docs").unwrap(),
            Cookie::parse("theme=root; Path=/").unwrap(),
        ];
        let mut key = CookieKey {
            name: "theme".into(),
            domain: None,
            path: None,
        };
        assert_eq!(select_cookie(cookies.clone(), &key).unwrap().value, "docs");
        key.path = Some("/".into());
        assert_eq!(select_cookie(cookies.clone(), &key).unwrap().value, "root");
        key.domain = Some("other.invalid".into());
        assert!(select_cookie(cookies, &key).is_none());
    }

    #[test]
    fn host_and_path_must_match_the_document() {
        let url = tauri::Url::parse("https://example.org/docs/page").unwrap();
        let mut key: CookieKey =
            serde_json::from_value(json!({"name":"theme","path":"/docs"})).unwrap();
        assert!(key.scope(&url).is_ok());
        key.path = Some("/doc".into());
        assert!(key.scope(&url).is_err());
        key.path = None;
        key.domain = Some("other.example.org".into());
        assert!(key.scope(&url).is_err());
    }

    #[test]
    fn native_expiry_uses_seconds_and_defaults_to_session() {
        let url = tauri::Url::parse("https://example.org/").unwrap();
        let mut item: PageCookie =
            serde_json::from_value(json!({"name":"theme","value":"dark"})).unwrap();
        let session = item.native_cookie(&url).unwrap();
        assert_eq!(session.secure(), Some(true));
        assert!(session.expires_datetime().is_none());
        item.expires = Some(2_000_000_000_999);
        assert_eq!(
            PageCookie::from(item.native_cookie(&url).unwrap()).expires,
            Some(2_000_000_000_000)
        );
        item.expires = Some(i64::MAX);
        assert!(item.native_cookie(&url).is_err());
    }
}
