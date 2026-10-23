//! Host-only authentication. Rig owns OAuth; Demi owns UI, transport and private storage.
use bytes::Bytes;
use futures_util::StreamExt;
use rig_core::providers::chatgpt::auth::{AuthSource, Authenticator, DeviceCodeHandler};
use rig_http::http_client::{
    self, HttpClientExt, LazyBody, MultipartForm, Request, Response, StreamingResponse,
};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, watch};

pub const LOGIN_NEEDED: &str = "ChatGPT sign-in needed: use /login (Escape closes recovery). Login never resumes/retries work. No API-key fallback.";
const MAX_CACHE: u64 = 64 * 1024;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Transient UI state only. Never serialized, logged, or sent to the durable transcript.
#[derive(Clone)]
pub enum LoginStatus {
    Starting,
    DeviceCode {
        verification_uri: String,
        user_code: String,
    },
    Success,
    Failed,
    Expired,
}
impl std::fmt::Debug for LoginStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Starting => "Starting",
            Self::DeviceCode { .. } => "DeviceCode(<private>)",
            Self::Success => "Success",
            Self::Failed => "Failed",
            Self::Expired => "Expired",
        })
    }
}

/// One retained login worker. Abort requests cancellation; callers must still join it.
/// Dropping the owner aborts as a last-resort guard, never detaching authentication work.
pub struct LoginTask {
    pub status: watch::Receiver<LoginStatus>,
    worker: tokio::task::JoinHandle<()>,
}
impl LoginTask {
    pub fn cancel(&self) {
        self.worker.abort();
    }
    pub fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }
    /// True only when the retained worker exited normally (rather than abort/panic).
    pub async fn join(&mut self) -> bool {
        (&mut self.worker).await.is_ok()
    }
    #[doc(hidden)]
    pub fn from_test_worker(
        status: watch::Receiver<LoginStatus>,
        worker: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self { status, worker }
    }
}
impl Drop for LoginTask {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

/// Shared across every configured subscription model. Construction does not read a cache,
/// refresh credentials, contact a provider, or start a task.
pub struct CodexAuth {
    path: PathBuf,
    http: AuthHttp,
    // Serialize login, refresh and rejected-token updates across all routed models.
    // Keep at most one bounded token; never expose it in status or diagnostics.
    rejected: Mutex<Option<String>>,
    cached: Authenticator,
    needs_login: AtomicBool,
}
pub(crate) struct Credential {
    pub token: String,
    pub account: Option<String>,
    pub secrets: Vec<String>,
}
impl CodexAuth {
    pub fn from_env() -> Result<Arc<Self>, &'static str> {
        let path = cache_path_from(
            std::env::var_os("XDG_STATE_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
        )
        .ok_or("Private ChatGPT cache path unavailable; set an absolute XDG_STATE_HOME or HOME.")?;
        Self::at_cache_path(path)
    }
    /// Explicit native-host cache location. Does not inspect or create it until requested work.
    pub fn at_cache_path(path: PathBuf) -> Result<Arc<Self>, &'static str> {
        Self::new(path, AuthHttp::production()?)
    }
    fn new(path: PathBuf, http: AuthHttp) -> Result<Arc<Self>, &'static str> {
        if !path.is_absolute() {
            return Err("Private ChatGPT cache path unavailable.");
        }
        let cached = Authenticator::new(
            AuthSource::OAuth,
            Some(path.clone()),
            DeviceCodeHandler::new(|_| {}),
            false,
        );
        Ok(Arc::new(Self {
            path,
            http,
            rejected: Mutex::new(None),
            cached,
            needs_login: AtomicBool::new(false),
        }))
    }
    #[cfg(test)]
    pub(crate) fn for_tests(path: PathBuf, base: String) -> Arc<Self> {
        let http = AuthHttp {
            client: rig_reqwest::reqwest::Client::builder()
                .no_proxy()
                .redirect(rig_reqwest::reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            loopback: Some(base),
        };
        Self::new(path, http).unwrap()
    }
    pub(super) async fn require_login(&self, token: &str) {
        let mut rejected = self.rejected.lock().await;
        // A delayed 401 from another model must not invalidate a newer session.
        if let Ok((_, record)) = read_cache(&self.path, false)
            && record["access_token"].as_str() == Some(token)
        {
            *rejected = Some(token.to_owned());
            self.needs_login.store(true, Ordering::Relaxed);
        }
    }
    pub fn needs_login(&self) -> bool {
        self.needs_login.load(Ordering::Relaxed)
    }
    pub fn start_login(self: &Arc<Self>) -> LoginTask {
        self.spawn_login(LOGIN_TIMEOUT)
    }
    fn spawn_login(self: &Arc<Self>, deadline: Duration) -> LoginTask {
        let (sender, status) = watch::channel(LoginStatus::Starting);
        let auth = Arc::clone(self);
        let worker = tokio::spawn(async move {
            let result = tokio::time::timeout(deadline, async {
                let mut rejected = auth.rejected.lock().await;
                prepare_cache(&auth.path)?;
                if let Some(token) = rejected.as_deref() {
                    expire_rejected(&auth.path, token)?;
                }
                let prompts = sender.clone();
                // A custom callback is mandatory: Rig's default prints over raw-mode stdout.
                let handler = DeviceCodeHandler::new(move |prompt| {
                    if prompt.verification_uri == "https://auth.openai.com/codex/device"
                        && !prompt.user_code.is_empty()
                        && prompt.user_code.len() <= 32
                        && prompt
                            .user_code
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        prompts.send_replace(LoginStatus::DeviceCode {
                            verification_uri: prompt.verification_uri,
                            user_code: prompt.user_code,
                        });
                    }
                });
                let login =
                    Authenticator::new(AuthSource::OAuth, Some(auth.path.clone()), handler, true);
                let context = login.auth_context(&auth.http).await.map_err(|_| ())?;
                check_cache(&auth.path)?;
                if rejected.as_deref() == Some(context.access_token.expose()) {
                    return Err(());
                }
                *rejected = None;
                auth.needs_login.store(false, Ordering::Relaxed);
                Ok::<_, ()>(())
            })
            .await;
            sender.send_replace(match result {
                Ok(Ok(())) => LoginStatus::Success,
                Ok(Err(())) => LoginStatus::Failed,
                Err(_) => LoginStatus::Expired,
            });
        });
        LoginTask { status, worker }
    }
    pub(super) async fn credential(&self) -> Result<Credential, ()> {
        let mut rejected = self.rejected.lock().await;
        let result = self.resolve_credential(rejected.as_deref()).await;
        if result.is_ok() {
            *rejected = None;
        }
        self.needs_login.store(result.is_err(), Ordering::Relaxed);
        result
    }
    async fn resolve_credential(&self, rejected: Option<&str>) -> Result<Credential, ()> {
        prepare_cache(&self.path)?;
        let (_, record) = read_cache(&self.path, false)?;
        if rejected.is_some() && record["access_token"].as_str() == rejected {
            return Err(());
        }
        let mut secrets = check_cache(&self.path)?;
        let context = self.cached.auth_context(&self.http).await.map_err(|_| ())?;
        secrets.extend(check_cache(&self.path)?);
        let token = context.access_token.expose().to_owned();
        if token.is_empty() || token.len() > 16 * 1024 || token.contains(['\r', '\n']) {
            return Err(());
        }
        secrets.push(token.clone());
        if let Some(account) = &context.account_id {
            secrets.push(account.clone());
        }
        Ok(Credential {
            token,
            account: context.account_id,
            secrets,
        })
    }
}

/// No Codex CLI/Pi state is consulted. Relative XDG values are ignored.
pub fn cache_path_from(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    xdg.map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            home.map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/state"))
        })
        .map(|p| p.join("demi/auth/chatgpt.json"))
}

// Rig writes directly to its supplied file (not an atomic/private creator). Precreate it
// with 0600 inside owned 0700 directories and validate before every Rig access. Refuse
// symlinks, special files, hard links, foreign ownership and broad modes rather than
// chmod/delete unrelated existing state. This is not protection against a hostile same UID.
fn prepare_cache(path: &Path) -> Result<(), ()> {
    let parent = path.parent().ok_or(())?;
    for directory in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if directory.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(directory) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                // An untrusted writer of an ancestor could replace our 0700 subtree
                // while OAuth is waiting, before Rig writes by path. Sticky /tmp is
                // safe for owned children; an arbitrary writable ancestor is not.
                if meta.mode() & 0o022 != 0
                    && !(meta.mode() & 0o1000 != 0
                        && (meta.uid() == 0 || meta.uid() == unsafe { libc::geteuid() }))
                {
                    return Err(());
                }
            }
            Ok(_) => return Err(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(directory)
                    .map_err(|_| ())?;
            }
            Err(_) => return Err(()),
        }
    }
    for directory in [parent, parent.parent().ok_or(())?] {
        let meta = fs::symlink_metadata(directory).map_err(|_| ())?;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(());
        }
    }
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(b"{}").map_err(|_| ())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(()),
    }
    check_cache(path).map(|_| ())
}
fn read_cache(path: &Path, writable: bool) -> Result<(fs::File, serde_json::Value), ()> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(writable)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| ())?;
    let meta = file.metadata().map_err(|_| ())?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.len() > MAX_CACHE
    {
        return Err(());
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_CACHE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 > MAX_CACHE {
        return Err(());
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
    let Some(record) = value.as_object() else {
        return Err(());
    };
    if record.iter().any(|(key, value)| match key.as_str() {
        "access_token" | "refresh_token" | "id_token" | "account_id" => {
            !value.is_null() && !value.is_string()
        }
        "expires_at" => !value.is_null() && value.as_i64().is_none(),
        _ => true,
    }) {
        return Err(());
    }
    Ok((file, value))
}

// Rig 0.44 has no public invalidation API. Only explicit login may bypass its
// cached-valid shortcut, and only for the exact rejected access token. Keep every
// other record field, using the validated private descriptor under the shared lock.
fn expire_rejected(path: &Path, rejected: &str) -> Result<(), ()> {
    let (mut file, mut record) = read_cache(path, true)?;
    if record["access_token"].as_str() != Some(rejected) {
        return Ok(());
    }
    record["expires_at"] = serde_json::json!(0);
    let bytes = serde_json::to_vec(&record).map_err(|_| ())?;
    if bytes.len() as u64 > MAX_CACHE {
        return Err(());
    }
    file.rewind().map_err(|_| ())?;
    file.write_all(&bytes).map_err(|_| ())?;
    file.set_len(bytes.len() as u64).map_err(|_| ())
}

fn check_cache(path: &Path) -> Result<Vec<String>, ()> {
    let (_, value) = read_cache(path, false)?;
    Ok(["access_token", "refresh_token", "id_token", "account_id"]
        .into_iter()
        .filter_map(|key| {
            value
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect())
}

#[derive(Clone)]
struct AuthHttp {
    client: rig_reqwest::reqwest::Client,
    #[cfg(test)]
    loopback: Option<String>,
}
fn safe_http_error() -> http_client::Error {
    http_client::Error::instance(std::io::Error::other("ChatGPT authentication unavailable"))
}
impl AuthHttp {
    fn production() -> Result<Self, &'static str> {
        let client = rig_reqwest::reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(rig_reqwest::reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| "ChatGPT authentication transport unavailable.")?;
        Ok(Self {
            client,
            #[cfg(test)]
            loopback: None,
        })
    }
}
impl HttpClientExt for AuthHttp {
    #[allow(clippy::manual_async_fn)]
    fn send<T, U>(
        &self,
        req: Request<T>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        T: Into<Bytes> + Send,
        U: From<Bytes> + Send + 'static,
    {
        let this = self.clone();
        let (parts, body) = req.into_parts();
        let body: Bytes = body.into();
        async move {
            let url = parts.uri.to_string();
            if !matches!(
                url.as_str(),
                "https://auth.openai.com/api/accounts/deviceauth/usercode"
                    | "https://auth.openai.com/api/accounts/deviceauth/token"
                    | "https://auth.openai.com/oauth/token"
            ) {
                return Err(safe_http_error());
            }
            #[cfg(test)]
            let url = this
                .loopback
                .as_ref()
                .map(|base| format!("{base}{}", parts.uri.path()))
                .unwrap_or(url);
            let reply = this
                .client
                .request(parts.method, url)
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(|_| safe_http_error())?;
            let status = reply.status();
            // Refresh needs exactly the invalid_grant classification to permit explicit
            // reauthentication. Decode at most 64 KiB locally, then discard every raw field.
            let refresh_error = !status.is_success()
                && parts.uri.path() == "/oauth/token"
                && matches!(status.as_u16(), 400 | 401);
            if !status.is_success() && !refresh_error {
                return Err(http_client::Error::non_success_with_details(
                    status,
                    Default::default(),
                    String::new(),
                ));
            }
            let mut stream = reply.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| safe_http_error())?;
                if bytes.len().saturating_add(chunk.len()) > MAX_CACHE as usize {
                    return Err(safe_http_error());
                }
                bytes.extend_from_slice(&chunk);
            }
            if !status.is_success() {
                let invalid_grant = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|v| {
                        v.get("error")
                            .and_then(|e| e.as_str())
                            .map(|e| e == "invalid_grant")
                    })
                    .unwrap_or(false);
                let safe = if invalid_grant {
                    "{\"error\":\"invalid_grant\"}"
                } else {
                    ""
                };
                return Err(http_client::Error::non_success_with_details(
                    status,
                    Default::default(),
                    safe.into(),
                ));
            }
            let body: LazyBody<U> = Box::pin(async move { Ok(U::from(Bytes::from(bytes))) });
            Response::builder()
                .body(body)
                .map_err(|_| safe_http_error())
        }
    }
    #[allow(clippy::manual_async_fn)]
    fn send_multipart<U>(
        &self,
        _: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        U: From<Bytes> + Send + 'static,
    {
        async { Err(safe_http_error()) }
    }
    #[allow(clippy::manual_async_fn)]
    fn send_streaming<T>(
        &self,
        _: Request<T>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send
    where
        T: Into<Bytes> + Send,
    {
        async { Err(safe_http_error()) }
    }
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
