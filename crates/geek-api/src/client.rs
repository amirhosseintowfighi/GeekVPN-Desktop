use std::time::Duration;

use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use url::Url;

use crate::error::ApiError;
use crate::types::{
    AppUser, DeviceInfo, LinkPoll, LinkStart, PasswordRequest, PollRequest, Problem,
    RefreshRequest, SignedIn, SubscriptionCard, Tokens,
};

/// The server holds a waiting poll for up to 25 seconds
/// (`app_auth.POLL_WAIT_SECONDS`); this leaves room for a slow link on top.
const POLL_TIMEOUT: Duration = Duration::from_secs(45);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// A thin, typed client for the endpoints the desktop app uses. It holds no
/// tokens: `Session` decides which token goes with which call.
///
/// `bootstrap` is an optional SOCKS5 proxy **only for the first sign-in**
/// (direct-first, retry-via-proxy). After sign-in the VPN itself carries
/// traffic, so the bootstrap is never used again.
#[derive(Clone)]
pub struct ApiClient {
    http: reqwest::Client,
    /// `Some` only when the obfuscated bootstrap proxy decoded and
    /// `Client::builder().proxy(...)` succeeded. `None` on machines where
    /// `socks` was not compiled or the data was corrupt — then sign-in is
    /// direct-only.
    bootstrap: Option<reqwest::Client>,
    /// Subscription links on the normal route, with their own redirect rules.
    subs: reqwest::Client,
    base: Url,
}

impl ApiClient {
    pub fn new(base: Url, user_agent: &str) -> Result<Self, ApiError> {
        let http = reqwest::Client::builder()
            .user_agent(user_agent)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| ApiError::Network(e.to_string()))?;
        let bootstrap = crate::bootstrap::build_bootstrap_client(user_agent);
        let subs = subs_builder().user_agent(user_agent).build().map_err(|e| ApiError::Network(e.to_string()))?;
        Ok(Self {
            http,
            bootstrap,
            subs,
            base,
        })
    }

    /// For tests: inject a bootstrap client. Production uses `bootstrap.rs`.
    #[cfg(test)]
    pub fn with_bootstrap(mut self, client: reqwest::Client) -> Self {
        self.bootstrap = Some(client);
        self
    }

    pub(crate) fn request(&self, method: Method, path: &str) -> Result<RequestBuilder, ApiError> {
        let url = self
            .base
            .join(path)
            .map_err(|e| ApiError::Decode(e.to_string()))?;
        Ok(self.http.request(method, url).timeout(REQUEST_TIMEOUT))
    }

    /// Same URL but via the bootstrap SOCKS5 proxy, if available.
    fn bootstrap_request(&self, method: Method, path: &str) -> Option<RequestBuilder> {
        let url = self.base.join(path).ok()?;
        let client = self.bootstrap.as_ref()?;
        let timeout = if path.contains("link/poll") {
            POLL_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        };
        Some(client.request(method, url).timeout(timeout))
    }

    // -- sign-in ------------------------------------------------------------
    // Each sign-in endpoint follows direct-first, bootstrap-on-network-error.
    // RequestBuilder is not Clone, so retries rebuild the request from the same
    // arguments rather than cloning.

    pub async fn link_start(&self, device: &DeviceInfo) -> Result<LinkStart, ApiError> {
        let direct = self
            .request(Method::POST, "api/app/auth/link/start")?
            .json(device);
        match send(direct, Auth::None).await {
            Err(ApiError::Network(_)) => {
                let Some(retry) = self.bootstrap_request(Method::POST, "api/app/auth/link/start")
                else {
                    return Err(ApiError::Network(
                        "به سرور GeekVPN وصل نشدیم. اتصال اینترنت را بررسی کن و دوباره امتحان کن."
                            .into(),
                    ));
                };
                send(retry.json(device), Auth::None).await
            }
            other => other,
        }
    }

    /// One poll. With `wait` the server holds the request until the customer
    /// decides or 25 seconds pass.
    pub async fn link_poll(&self, poll_token: &str, wait: bool) -> Result<LinkPoll, ApiError> {
        let direct = self
            .request(Method::POST, "api/app/auth/link/poll")?
            .timeout(POLL_TIMEOUT)
            .json(&PollRequest { poll_token, wait });
        match send(direct, Auth::None).await {
            Err(ApiError::Network(_)) => {
                let Some(retry) = self.bootstrap_request(Method::POST, "api/app/auth/link/poll")
                else {
                    return Err(ApiError::Network(
                        "به سرور GeekVPN وصل نشدیم. اتصال اینترنت را بررسی کن و دوباره امتحان کن."
                            .into(),
                    ));
                };
                let retry = retry
                    .timeout(POLL_TIMEOUT)
                    .json(&PollRequest { poll_token, wait });
                send(retry, Auth::None).await
            }
            other => other,
        }
    }

    /// The username and password set in the bot (profile → «ورود به اپ با نام
    /// کاربری»). A wrong pair is a 401 whose Persian message says so.
    pub async fn password_login(
        &self,
        username: &str,
        password: &str,
        device: &DeviceInfo,
    ) -> Result<SignedIn, ApiError> {
        let direct = self
            .request(Method::POST, "api/app/auth/password")?
            .json(&PasswordRequest {
                username,
                password,
                device_name: &device.device_name,
                platform: &device.platform,
                app_version: &device.app_version,
            });
        match send(direct, Auth::None).await {
            Err(ApiError::Network(_)) => {
                let Some(retry) = self.bootstrap_request(Method::POST, "api/app/auth/password")
                else {
                    return Err(ApiError::Network(
                        "به سرور GeekVPN وصل نشدیم. اتصال اینترنت را بررسی کن و دوباره امتحان کن."
                            .into(),
                    ));
                };
                let retry = retry.json(&PasswordRequest {
                    username,
                    password,
                    device_name: &device.device_name,
                    platform: &device.platform,
                    app_version: &device.app_version,
                });
                send(retry, Auth::None).await
            }
            other => other,
        }
    }

    // -- the session --------------------------------------------------------

    /// Rotates the pair. The old refresh token is dead afterwards, and using
    /// it twice makes the backend revoke the whole session as stolen.
    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens, ApiError> {
        let req = self
            .request(Method::POST, "api/v1/auth/refresh")?
            .json(&RefreshRequest { refresh_token });
        send(req, Auth::Session).await
    }

    pub async fn logout(&self, access_token: &str) -> Result<(), ApiError> {
        let req = self
            .request(Method::POST, "api/v1/auth/logout")?
            .bearer_auth(access_token);
        send::<serde_json::Value>(req, Auth::Session)
            .await
            .map(|_| ())
    }

    pub async fn me(&self, access_token: &str) -> Result<AppUser, ApiError> {
        let req = self
            .request(Method::GET, "api/v1/auth/me")?
            .bearer_auth(access_token);
        send(req, Auth::Session).await
    }

    pub async fn subscriptions(
        &self,
        access_token: &str,
    ) -> Result<Vec<SubscriptionCard>, ApiError> {
        self.get_json("api/miniapp/subscriptions", access_token)
            .await
    }

    /// A subscription's body: the panel's share links, usually base64. It is
    /// public by URL (the token is in it), so no Bearer goes along.
    /// Only https:// is allowed and the body is capped at 2 MiB.
    pub async fn fetch_subscription(&self, url: &str) -> Result<String, ApiError> {
        self.fetch_subscription_meta(url, &[]).await.map(|(body, _)| body)
    }

    /// A subscription's body and what its headers say about it.
    ///
    /// Every route is tried at once and the first answer wins: the normal
    /// route (the system's proxy settings, so through the tunnel while it
    /// is on), straight out ignoring any proxy, and each of `via` (local
    /// proxy URLs such as the running connection's). A provider blocked on
    /// this network and a dead tunnel then cost nothing extra.
    pub async fn fetch_subscription_meta(&self, url: &str, via: &[String]) -> Result<(String, crate::SubMeta), ApiError> {
        let parsed = Url::parse(url).map_err(|e| ApiError::Decode(format!("bad url: {e}")))?;
        // Plain http is allowed: many panels hand out http subscription links
        // and the Android app takes them. The content is configs, not secrets
        // of ours, and it is parsed, never run.
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(ApiError::Decode("subscription url must be http(s)://".into()));
        }
        let mut clients = vec![self.subs.clone()];
        if let Ok(c) = subs_builder().no_proxy().build() {
            clients.push(c);
        }
        for p in via {
            if let Some(c) = reqwest::Proxy::all(p).ok().and_then(|p| subs_builder().proxy(p).build().ok()) {
                clients.push(c);
            }
        }
        let tries = clients.into_iter().map(|c| Box::pin(fetch_one(c, url.to_string())));
        match futures_util::future::select_ok(tries).await {
            Ok((r, _)) => Ok(r),
            Err(e) => Err(e),
        }
    }

    /// Any Mini App route (`/api/miniapp/...`) over the app's Bearer token.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        access_token: &str,
    ) -> Result<T, ApiError> {
        let req = self.request(Method::GET, path)?.bearer_auth(access_token);
        send(req, Auth::Session).await
    }

    pub async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path: &str,
        access_token: &str,
        body: &B,
    ) -> Result<T, ApiError> {
        let req = self
            .request(Method::POST, path)?
            .bearer_auth(access_token)
            .json(body);
        send(req, Auth::Session).await
    }
}

/// Whether a 401 means "this session is over" (`Session`) or is an ordinary
/// refusal with its own message (a wrong password).
#[derive(Clone, Copy)]
enum Auth {
    None,
    Session,
}

/// A public call (no token): a 401 is an ordinary refusal.
pub(crate) async fn send_public<T: DeserializeOwned>(req: RequestBuilder) -> Result<T, ApiError> {
    send(req, Auth::None).await
}

/// A Bearer call whose 401 means the session is over.
pub(crate) async fn send_session<T: DeserializeOwned>(req: RequestBuilder) -> Result<T, ApiError> {
    send(req, Auth::Session).await
}

async fn send<T: DeserializeOwned>(req: RequestBuilder, auth: Auth) -> Result<T, ApiError> {
    let resp = req.send().await?;
    let status = resp.status();
    if status.is_success() {
        return resp
            .json::<T>()
            .await
            .map_err(|e| ApiError::Decode(e.to_string()));
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(ApiError::RateLimited);
    }
    if status == StatusCode::UNAUTHORIZED && matches!(auth, Auth::Session) {
        return Err(ApiError::Unauthorized);
    }
    // A proxy or captive portal can answer with HTML; the status still counts.
    let problem: Problem = resp.json().await.unwrap_or_default();
    Err(ApiError::Http {
        status: status.as_u16(),
        title: problem.title,
        message_fa: problem.message_fa,
    })
}

/// What every route to a subscription link shares. No `Referer`: it would
/// hand the link, token included, to whoever it redirects to.
fn subs_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(crate::redirect::policy())
        .referer(false)
}

/// One route of `fetch_subscription_meta`.
async fn fetch_one(client: reqwest::Client, url: String) -> Result<(String, crate::SubMeta), ApiError> {
    const MAX: usize = 2 * 1024 * 1024;
    let mut resp = client.get(&url).timeout(REQUEST_TIMEOUT).send().await.map_err(|e| {
        if e.is_redirect() {
            ApiError::Http {
                status: e.status().map_or(302, |s| s.as_u16()),
                title: "unsafe subscription redirect".into(),
                message_fa: Some("لینک اشتراک به آدرس ناامنی هدایت می‌شود و باز نشد. از فروشنده لینک تازه بگیر.".into()),
            }
        } else {
            e.into()
        }
    })?;
    if !resp.status().is_success() {
        return Err(ApiError::Http {
            status: resp.status().as_u16(),
            title: "subscription".into(),
            message_fa: None,
        });
    }
    if resp.content_length().is_some_and(|len| len > MAX as u64) {
        return Err(ApiError::Decode("subscription too large".into()));
    }
    let meta = crate::SubMeta::from_headers(resp.headers().iter().filter_map(|(k, v)| Some((k.as_str(), v.to_str().ok()?))));
    // Read in chunks so a server that sends no length can't fill memory.
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| ApiError::Decode(e.to_string()))? {
        if bytes.len() + chunk.len() > MAX {
            return Err(ApiError::Decode("subscription too large".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8(bytes).map_err(|e| ApiError::Decode(e.to_string()))?;
    // A filtered network answers some routes with its own block page (an
    // iframe, status 200). That must not win the race over a real answer.
    let head: String = body.trim_start().chars().take(512).collect::<String>().to_ascii_lowercase();
    if head.starts_with("<!doctype") || head.starts_with("<html") || head.contains("<iframe") {
        return Err(ApiError::Decode("not a subscription (a web page came back)".into()));
    }
    Ok((body, meta))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Names on the internet, answered by a mock standing in as the proxy.
    async fn through(server: &MockServer, url: &str) -> Result<(String, crate::SubMeta), ApiError> {
        let c = subs_builder().proxy(reqwest::Proxy::all(server.uri()).unwrap()).build().unwrap();
        fetch_one(c, url.into()).await
    }

    async fn redirect(server: &MockServer, from: &str, to: &str) {
        Mock::given(path(from)).respond_with(ResponseTemplate::new(302).insert_header("location", to)).mount(server).await;
    }

    #[tokio::test]
    async fn a_moved_subscription_is_followed_without_telling_its_token() {
        let server = MockServer::start().await;
        redirect(&server, "/sub/TOKEN", "http://new.example/s").await;
        Mock::given(path("/s")).respond_with(ResponseTemplate::new(200).set_body_string("vless://x")).mount(&server).await;
        assert_eq!(through(&server, "http://old.example/sub/TOKEN").await.unwrap().0, "vless://x");
        let asked = server.received_requests().await.unwrap();
        assert_eq!(asked.len(), 2);
        assert!(asked[1].headers.get("referer").is_none());
    }

    #[tokio::test]
    async fn a_redirect_into_the_local_network_is_never_asked() {
        let server = MockServer::start().await;
        redirect(&server, "/sub", "http://192.168.1.1/reboot").await;
        let e = through(&server, "http://a.example/sub").await.unwrap_err();
        assert!(matches!(&e, ApiError::Http { title, .. } if title.contains("redirect")), "{e}");
        assert!(!e.is_transient());
        assert!(e.user_message().contains("ناامن"));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_redirect_loop_ends() {
        let server = MockServer::start().await;
        redirect(&server, "/loop", "http://a.example/loop").await;
        assert!(through(&server, "http://a.example/loop").await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 6);
    }
}
