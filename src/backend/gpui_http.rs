//! Echo-owned `gpui::http_client::HttpClient` implementation on Echo's `reqwest 0.13`.
//!
//! Replaces Zed's `reqwest_client` crate (which stayed in `zed-industries/zed`
//! after GPUI moved to `zed-industries/gpui`), removing `zed-reqwest`,
//! `http_client_tls`, and the `reqwest_client` fork patches.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::io::AsyncRead;
use gpui::http_client::{
    AsyncBody, HttpClient, Inner as BodyInner, RedirectPolicy, RequestTimeout, Url, http,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
const HTTP2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MAX_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(30);
const FOLLOW_ALL_REDIRECT_LIMIT: usize = 100;

/// Finite-media HTTP client used by GPUI's URI image/SVG loader.
///
/// Requests execute on a Tokio runtime handle owned by this client, and
/// response body reads re-enter that handle on every poll so `reqwest`'s
/// idle-read timer never constructs a Tokio sleep outside a reactor when GPUI
/// polls the `AsyncBody` on its independent background executor.
pub struct EchoGpuiHttpClient {
    follow_all_client: reqwest::Client,
    no_follow_client: reqwest::Client,
    runtime: tokio::runtime::Handle,
    user_agent: Option<http::HeaderValue>,
    proxy: Option<Url>,
}

impl EchoGpuiHttpClient {
    /// Build a client using strict Echo proxy routing (ignoring `NO_PROXY`),
    /// matching Echo's other HTTP clients.
    pub fn new(
        proxy: Option<Url>,
        user_agent: &str,
        read_timeout: Option<Duration>,
    ) -> gpui::Result<Self> {
        crate::backend::http::ensure_rustls_crypto_provider();

        let runtime = tokio::runtime::Handle::try_current()
            .unwrap_or_else(|_| crate::backend::bridge::get_runtime().handle().clone());

        let user_agent_header = http::HeaderValue::from_str(user_agent)?;

        let follow_all_client = build_client(
            proxy.as_ref(),
            &user_agent_header,
            read_timeout,
            reqwest::redirect::Policy::limited(FOLLOW_ALL_REDIRECT_LIMIT),
        )?;
        let no_follow_client = build_client(
            proxy.as_ref(),
            &user_agent_header,
            read_timeout,
            reqwest::redirect::Policy::none(),
        )?;

        Ok(Self {
            follow_all_client,
            no_follow_client,
            runtime,
            user_agent: Some(user_agent_header),
            proxy,
        })
    }

    fn client_for_policy(&self, policy: &RedirectPolicy) -> &reqwest::Client {
        match policy {
            RedirectPolicy::NoFollow => &self.no_follow_client,
            RedirectPolicy::FollowLimit(_) | RedirectPolicy::FollowAll => &self.follow_all_client,
        }
    }
}

fn build_client(
    proxy: Option<&Url>,
    user_agent: &http::HeaderValue,
    read_timeout: Option<Duration>,
    redirect_policy: reqwest::redirect::Policy,
) -> gpui::Result<reqwest::Client> {
    let mut default_headers = reqwest::header::HeaderMap::new();
    default_headers.insert(reqwest::header::USER_AGENT, user_agent.clone());

    let mut builder = reqwest::Client::builder()
        .default_headers(default_headers)
        .connect_timeout(CONNECT_TIMEOUT)
        .tcp_keepalive(TCP_KEEPALIVE)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .http2_keep_alive_interval(Some(HTTP2_KEEP_ALIVE_INTERVAL))
        .http2_keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT)
        .http2_keep_alive_while_idle(true)
        .redirect(redirect_policy);

    if let Some(timeout) = read_timeout {
        builder = builder.read_timeout(timeout);
    }
    if let Some(proxy_url) = proxy {
        let proxy = reqwest::Proxy::all(proxy_url.as_str())?;
        builder = builder.proxy(proxy);
    }

    Ok(builder.build()?)
}

fn redact_reqwest_error(err: reqwest::Error) -> String {
    err.without_url().to_string()
}

fn convert_headers_to_reqwest(headers: &http::HeaderMap) -> reqwest::header::HeaderMap {
    let mut out = reqwest::header::HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        out.append(name.clone(), value.clone());
    }
    out
}

impl HttpClient for EchoGpuiHttpClient {
    fn user_agent(&self) -> Option<&http::HeaderValue> {
        self.user_agent.as_ref()
    }

    fn proxy(&self) -> Option<&Url> {
        self.proxy.as_ref()
    }

    fn send(
        &self,
        req: http::Request<AsyncBody>,
    ) -> BoxFuture<'static, gpui::Result<http::Response<AsyncBody>>> {
        let (parts, body) = req.into_parts();
        let redirect_policy = parts
            .extensions
            .get::<RedirectPolicy>()
            .cloned()
            .unwrap_or_default();
        let request_timeout = parts
            .extensions
            .get::<RequestTimeout>()
            .map(|t| t.0.min(DEFAULT_MAX_ATTEMPT_TIMEOUT))
            .unwrap_or(DEFAULT_MAX_ATTEMPT_TIMEOUT);

        let client = self.client_for_policy(&redirect_policy).clone();
        let runtime = self.runtime.clone();

        Box::pin(async move {
            let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())?;
            let uri_str = parts.uri.to_string();
            let mut request = client
                .request(method, uri_str)
                .headers(convert_headers_to_reqwest(&parts.headers))
                .timeout(request_timeout);

            match body.0 {
                BodyInner::Empty => {}
                BodyInner::Bytes(cursor) => {
                    let pos = cursor.position() as usize;
                    let bytes = cursor.into_inner();
                    let start = pos.min(bytes.len());
                    request = request.body(bytes.slice(start..));
                }
                BodyInner::AsyncReader(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "streaming request bodies are not supported by EchoGpuiHttpClient",
                    )
                    .into());
                }
            }

            let join = runtime.spawn(async move { request.send().await });
            let response = match AbortOnDrop(join).await {
                Ok(Ok(response)) => response,
                Ok(Err(err)) => {
                    return Err(io::Error::other(redact_reqwest_error(err)).into());
                }
                Err(join_err) => {
                    return Err(io::Error::other(join_err.to_string()).into());
                }
            };

            let status = response.status();
            let version = response.version();
            let headers = response.headers().clone();

            let mut builder = http::Response::builder().status(status).version(version);
            if let Some(resp_headers) = builder.headers_mut() {
                for (name, value) in &headers {
                    resp_headers.append(name.clone(), value.clone());
                }
            }

            let body = AsyncBody::from_reader(ChunkedBodyReader::new(response, runtime));
            Ok(builder.body(body)?)
        })
    }
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, tokio::task::JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Adapts `reqwest::Response::chunk()` to `futures::AsyncRead` without enabling
/// `reqwest/stream`, re-entering the owning Tokio runtime on every poll.
struct ChunkedBodyReader {
    runtime: tokio::runtime::Handle,
    state: parking_lot::Mutex<ReaderState>,
    buffer: Vec<u8>,
    offset: usize,
}

enum ReaderState {
    Idle(Option<reqwest::Response>),
    Reading(
        Pin<
            Box<
                dyn Future<Output = (reqwest::Response, Result<Option<Vec<u8>>, reqwest::Error>)>
                    + Send,
            >,
        >,
    ),
    Done,
}

impl ChunkedBodyReader {
    fn new(response: reqwest::Response, runtime: tokio::runtime::Handle) -> Self {
        Self {
            runtime,
            state: parking_lot::Mutex::new(ReaderState::Idle(Some(response))),
            buffer: Vec::new(),
            offset: 0,
        }
    }
}

impl AsyncRead for ChunkedBodyReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        loop {
            if this.offset < this.buffer.len() {
                let remaining = &this.buffer[this.offset..];
                let to_copy = remaining.len().min(buf.len());
                buf[..to_copy].copy_from_slice(&remaining[..to_copy]);
                this.offset += to_copy;
                if this.offset == this.buffer.len() {
                    this.buffer.clear();
                    this.offset = 0;
                }
                return Poll::Ready(Ok(to_copy));
            }

            let _guard = this.runtime.enter();
            let state = this.state.get_mut();
            match state {
                ReaderState::Done => return Poll::Ready(Ok(0)),
                ReaderState::Idle(slot) => {
                    let Some(mut response) = slot.take() else {
                        *state = ReaderState::Done;
                        return Poll::Ready(Ok(0));
                    };
                    let fut = Box::pin(async move {
                        let result = response.chunk().await.map(|opt| opt.map(|b| b.to_vec()));
                        (response, result)
                    });
                    *state = ReaderState::Reading(fut);
                }
                ReaderState::Reading(fut) => match fut.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready((response, Ok(Some(chunk)))) => {
                        *state = ReaderState::Idle(Some(response));
                        if !chunk.is_empty() {
                            this.buffer = chunk;
                            this.offset = 0;
                        }
                    }
                    Poll::Ready((_response, Ok(None))) => {
                        *state = ReaderState::Done;
                        return Poll::Ready(Ok(0));
                    }
                    Poll::Ready((_response, Err(err))) => {
                        *state = ReaderState::Done;
                        return Poll::Ready(Err(io::Error::other(redact_reqwest_error(err))));
                    }
                },
            }
        }
    }
}
