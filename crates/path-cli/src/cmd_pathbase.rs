//! Shared Pathbase client helpers.
//!
//! Wraps the typed `pathbase-client` (generated from
//! `crates/pathbase-client/openapi.json` — refresh via
//! `scripts/refresh-pathbase-openapi.sh`) plus session-storage logic
//! used by `cmd_auth`, `cmd_import`, `cmd_export`, and `cmd_share`.
//! Every Pathbase HTTP call now goes through the typed client; no
//! hand-rolled reqwest left in this module. Config-dir resolution lives
//! in the sibling `config` module so `cmd_cache` (which doesn't depend
//! on reqwest and must build on emscripten) can reuse it.

use anyhow::{Context, Result, anyhow, bail};
use pathbase_client::types::ApiErrorCode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) use crate::config::PATHBASE_URL_ENV;
use crate::config::config_dir;

pub(crate) const DEFAULT_URL: &str = "https://pathbase.dev";

/// JSON blob persisted at `credentials.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredSession {
    pub url: String,
    pub token: String,
    pub user: User,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Response from `POST /api/v1/u/anon/repos/pathstash/graphs`.
/// `id` is the graph UUID; `url` is the server-rendered share URL.
#[derive(Debug, Clone)]
pub(crate) struct AnonGraphResponse {
    pub id: uuid::Uuid,
    pub url: String,
}

/// Response from `POST /api/v1/u/{owner}/repos/{repo}/graphs`.
///
/// `id` is the graph's UUID (the share token for `Unlisted` and `Public`
/// graphs). `url` is the server-rendered canonical URL clients should
/// link to. `visibility` is what the server actually applied — may
/// diverge from what the caller requested if server-side policy clamped
/// it, so callers should render based on this value rather than the
/// request.
#[derive(Debug, Clone)]
pub(crate) struct CreatedGraph {
    pub id: uuid::Uuid,
    pub url: String,
    pub visibility: pathbase_client::types::Visibility,
    /// The stored paths in document order, each with the `path.id` the
    /// document gave it and the server id the path routes address it
    /// by; empty from a server that predates the field.
    pub paths: Vec<pathbase_client::types::CreatedPath>,
}

/// The path's API resource URL on a Pathbase server,
/// `<server>/api/v1/u/<owner>/repos/<repo>/graphs/<graph>/paths/<path>`:
/// the key a `sync::RemoteRecord` sits under. One spelling per path,
/// however the parts were typed: scheme and host lowercase, no
/// trailing slash on the server, owner and repo percent-encoded
/// exactly once as in the API routes, the ids lowercase and hyphenated.
pub(crate) fn remote_path_url(
    base_url: &str,
    owner: &str,
    repo: &str,
    graph_id: &uuid::Uuid,
    path_id: &uuid::Uuid,
) -> String {
    use pathbase_client::encode_segment;
    use percent_encoding::percent_decode_str;

    let segment = |s: &str| encode_segment(&percent_decode_str(s).decode_utf8_lossy());
    let base = base_url.trim_end_matches('/');
    let server = match base.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            format!(
                "{}://{}{path}",
                scheme.to_ascii_lowercase(),
                host.to_ascii_lowercase()
            )
        }
        None => base.to_string(),
    };
    format!(
        "{server}/api/v1/u/{}/repos/{}/graphs/{}/paths/{}",
        segment(owner),
        segment(repo),
        graph_id.hyphenated(),
        path_id.hyphenated()
    )
}

// ── URL + prompt helpers ────────────────────────────────────────────────

pub(crate) fn resolve_url(cli_url: Option<String>) -> String {
    let raw = cli_url
        .or_else(|| std::env::var(PATHBASE_URL_ENV).ok())
        .unwrap_or_else(|| DEFAULT_URL.to_string());
    raw.trim_end_matches('/').to_string()
}

/// Extract `scheme://host[:port]` from a URL, dropping any path/query.
/// Returns the input unchanged if it doesn't look like a URL. Used to
/// compare a stored session's host against the upload target so we can
/// warn / fall back when the two don't agree.
pub(crate) fn host_of(url: &str) -> &str {
    let after_scheme = match url.find("://") {
        Some(i) => i + 3,
        None => return url,
    };
    match url[after_scheme..].find('/') {
        Some(off) => &url[..after_scheme + off],
        None => url,
    }
}

pub(crate) fn prompt_line(prompt: &str) -> Result<String> {
    let answer = read_answer(&mut std::io::stdin().lock(), &mut std::io::stdout(), prompt)?;
    Ok(answer.unwrap_or_default())
}

/// Write `prompt` to `output` and read one trimmed line from `input`;
/// `None` at end of input.
pub(crate) fn read_answer(
    input: &mut dyn std::io::BufRead,
    output: &mut dyn std::io::Write,
    prompt: &str,
) -> Result<Option<String>> {
    output.write_all(prompt.as_bytes())?;
    output.flush()?;
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_string()))
}

// ── HTTP layer ──────────────────────────────────────────────────────────

pub(crate) fn api_redeem(base_url: &str, code: &str) -> Result<(String, User)> {
    let body = pathbase_client::types::RedeemBody {
        code: code.to_string(),
    };
    let client = pathbase_client(base_url, None)?;
    match block_on(client.cli_redeem(&body)) {
        Ok(resp) => {
            let inner = resp.into_inner();
            let u = inner.user;
            Ok((
                inner.token,
                User {
                    id: u.id.to_string(),
                    username: u.username,
                    email: u.email,
                    display_name: u.display_name,
                },
            ))
        }
        Err(pathbase_client::Error::ErrorResponse(resp)) => match resp.status().as_u16() {
            401 => bail!("code is invalid, already used, or expired — generate a new one"),
            400 => bail!("invalid code format"),
            code => bail!("redeem failed (HTTP {code})"),
        },
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => {
            let status = resp.status();
            let body = block_on(resp.text()).unwrap_or_default();
            let msg = error_message(&body).unwrap_or_else(|| short_body(&body));
            if msg.is_empty() {
                bail!("redeem failed ({status})")
            } else {
                bail!("redeem failed ({status}): {msg}")
            }
        }
        Err(pathbase_client::Error::CommunicationError(e)) => {
            bail!("connect to {base_url}: {}", reqwest_hint(&e))
        }
        Err(e) => Err(anyhow!("redeem failed: {}", full_chain(&e))),
    }
}

/// Revoke the current bearer-token session on the server, then return.
///
/// Pathbase 1.1 dropped the dedicated `/logout` endpoint in favor of a
/// uniform sessions surface. There's no "revoke whoever made this
/// request" endpoint; the CLI has to list its own sessions, find the
/// one flagged `is_current`, and `DELETE` it by id.
///
/// Returns `Ok(())` even when the current session can't be located in
/// the response — callers always proceed to clear local credentials, so
/// failure here just means the token will rot server-side until expiry.
pub(crate) fn api_logout(base_url: &str, token: &str) -> Result<()> {
    let client = pathbase_client(base_url, Some(token))?;
    let sessions = match block_on(client.list_sessions()) {
        Ok(resp) => resp.into_inner(),
        Err(pathbase_client::Error::ErrorResponse(resp)) => {
            bail!("server returned {}", resp.status())
        }
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => {
            bail!("server returned {}", resp.status())
        }
        Err(pathbase_client::Error::CommunicationError(e)) => {
            bail!("connect to {base_url}: {}", reqwest_hint(&e))
        }
        Err(e) => bail!("connect to {base_url}: {}", full_chain(&e)),
    };
    let current = sessions
        .iter()
        .find(|s| s.is_current)
        .map(|s| s.id.as_str());
    let Some(id_str) = current else {
        // No session marked current — server accepted the token but
        // can't tell us which session it belongs to. Nothing to revoke
        // server-side; local credentials still get cleared by the caller.
        return Ok(());
    };
    let id: uuid::Uuid = id_str
        .parse()
        .with_context(|| format!("server returned a non-UUID session id: {id_str}"))?;
    match block_on(client.revoke_session(&id)) {
        Ok(_) => Ok(()),
        Err(pathbase_client::Error::ErrorResponse(resp)) => {
            bail!("server returned {}", resp.status())
        }
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => {
            bail!("server returned {}", resp.status())
        }
        Err(pathbase_client::Error::CommunicationError(e)) => {
            bail!("connect to {base_url}: {}", reqwest_hint(&e))
        }
        Err(e) => Err(anyhow!("connect to {base_url}: {}", full_chain(&e))),
    }
}

/// The server answered 401 or 403: the stored token is no good there,
/// as opposed to the server being unreachable or failing.
#[derive(Debug)]
pub(crate) struct CredentialsRejected {
    base_url: String,
    status: reqwest::StatusCode,
}

impl std::fmt::Display for CredentialsRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} rejected the stored credentials ({})",
            self.base_url, self.status
        )
    }
}

impl std::error::Error for CredentialsRejected {}

/// Errors are intentionally terse one-liners — callers compose them
/// into either a fallback notice ("note: <err>; falling back to
/// anonymous") or a propagated error with actionable next-step hints.
/// Don't bake the hints in here; otherwise the fallback notice gets
/// telephone-pole long.
pub(crate) fn api_me(base_url: &str, token: &str) -> Result<User> {
    let client = pathbase_client(base_url, Some(token))?;
    match block_on(client.get_me()) {
        Ok(resp) => {
            let u = resp.into_inner();
            Ok(User {
                id: u.id.to_string(),
                username: u.username,
                email: u.email,
                display_name: u.display_name,
            })
        }
        Err(pathbase_client::Error::ErrorResponse(resp)) => {
            let status = resp.status();
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                Err(CredentialsRejected {
                    base_url: base_url.to_string(),
                    status,
                }
                .into())
            } else {
                bail!("{base_url} returned {status} on /api/v1/users/me")
            }
        }
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => {
            let status = resp.status();
            if status == reqwest::StatusCode::FORBIDDEN {
                return Err(CredentialsRejected {
                    base_url: base_url.to_string(),
                    status,
                }
                .into());
            }
            bail!("{base_url} returned {status} on /api/v1/users/me")
        }
        Err(pathbase_client::Error::InvalidResponsePayload(_, _)) => {
            bail!("{base_url} isn't a Pathbase deployment (non-JSON /api/v1/users/me response)")
        }
        Err(pathbase_client::Error::CommunicationError(e)) => {
            bail!("connect to {base_url}: {}", reqwest_hint(&e))
        }
        Err(e) => Err(anyhow!("connect to {base_url}: {}", full_chain(&e))),
    }
}

/// Pre-resolved upload mode. Produced by [`preflight_auth`] before any
/// expensive work (session pickers, cache writes, derive passes) so that
/// callers can fail fast or fall back to anonymous mode without making
/// the user select a session and *then* discover the credentials are bad.
#[derive(Debug)]
pub(crate) enum AuthMode {
    /// Use the public anonymous endpoint. No credentials required;
    /// 5 MB cap and rate-limited.
    Anon,
    /// Use the authenticated endpoint. Credentials have already been
    /// validated against the target server via `api_me`.
    Authed { token: String, username: String },
}

/// Probe credentials and decide whether the upload should go authed or
/// anonymous, *before* any picker/derive/cache work. `required_by` names
/// what needs an authenticated upload (flags, a mode), when something
/// does. Behavior:
///
/// - `--anon` → `Anon`, no credentials check.
/// - No login stored for `base_url`'s server and nothing requires auth →
///   `Anon` with the "not logged in — uploading anonymously" notice. A
///   login for some other server is never sent here.
/// - No login stored for this server and `required_by` → an error saying
///   to log in, with no anonymous notice first.
/// - A login for this server → call `api_me` against it.
///   - On success → `Authed { token, username }`.
///   - On failure with nothing requiring auth → fall back to `Anon` with
///     a stderr notice explaining why.
///   - On failure with `required_by` → propagate the error so the user
///     knows their explicit request can't be satisfied.
pub(crate) fn preflight_auth(
    base_url: &str,
    anon: bool,
    required_by: Option<&str>,
) -> Result<AuthMode> {
    if anon {
        return Ok(AuthMode::Anon);
    }
    let stored = load_session_for(&credentials_path()?, base_url)?;

    let session = match (stored, required_by) {
        (Some(s), _) => s,
        (None, None) => {
            eprintln!(
                "note: not logged in to {base_url} — uploading anonymously (not listable). \
                 Run `path auth login --url {base_url}` for a listable upload."
            );
            return Ok(AuthMode::Anon);
        }
        (None, Some(what)) => bail!(
            "Not logged in to {base_url}: {what} needs an authenticated upload. \
             Run `path auth login --url {base_url}`."
        ),
    };

    match (api_me(base_url, &session.token), required_by) {
        (Ok(user), _) => Ok(AuthMode::Authed {
            token: session.token,
            username: user.username,
        }),
        (Err(e), Some(what)) => Err(e.context(format!(
            "{what} needs an authenticated upload. \
             Run `path auth login --url {base_url}` to authenticate against this server."
        ))),
        (Err(e), None) => {
            eprintln!("note: {e}; falling back to anonymous upload.");
            Ok(AuthMode::Anon)
        }
    }
}

/// Trim a response body to a single-line snippet for error messages.
/// Replaces newlines, collapses long bodies down to ~200 chars with an ellipsis.
fn short_body(body: &str) -> String {
    const MAX: usize = 200;
    let cleaned: String = body.replace(['\n', '\r'], " ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "<empty body>".to_string();
    }
    if trimmed.chars().count() > MAX {
        let head: String = trimmed.chars().take(MAX - 1).collect();
        format!("{head}…")
    } else {
        trimmed.to_string()
    }
}

// ── pathbase-client bridge ─────────────────────────────────────────────
//
// Pathbase's documented surface is talked to through the typed
// `pathbase-client` crate, generated at build time from `openapi.json`.
// The generated client is async; the rest of path-cli is sync, so we
// tunnel through a `OnceLock`-cached current-thread tokio runtime via
// [`block_on`]. The whole module — auth, paths, downloads, async upload
// — runs on a single reqwest version (0.13), the auth flow included:
// `cli_redeem` is in the spec, so `api_redeem` calls the generated
// method like any other operation.

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    use std::sync::OnceLock;
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let rt = RT.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime")
    });
    rt.block_on(f)
}

/// Build a `pathbase_client::Client` whose underlying reqwest client
/// carries a default `Authorization: Bearer <token>` header when one is
/// supplied. Progenitor doesn't expose a bearer-token setter, so we
/// pre-bake the header into the http client and hand it via
/// `Client::new_with_client`.
/// How long any pathbase request may take.
///
/// One flat value covered every call, and 30s is a fine ceiling for the
/// small ones — auth, listing repos, deleting a graph. It is the wrong
/// ceiling for an upload: a long agent session derives to several MB, and
/// the whole document goes up in one request. A real session hit this
/// against a *loopback* server, which is the case that should never time
/// out, and the error it produced — "request timed out after 30s — try
/// again, or shrink the upload" — invites you to shrink a conversation
/// that already happened.
///
/// So the default is generous and the value is settable. `PATH_HTTP_TIMEOUT_SECS`
/// covers every command, including the ones with no flag of their own — which
/// is what a launchd agent or a cron sweep can reach.
pub(crate) fn http_timeout() -> std::time::Duration {
    const DEFAULT_SECS: u64 = 300;
    let secs = std::env::var("PATH_HTTP_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .unwrap_or(DEFAULT_SECS);
    std::time::Duration::from_secs(secs)
}

fn pathbase_client(base_url: &str, token: Option<&str>) -> Result<pathbase_client::Client> {
    let builder = reqwest::Client::builder().timeout(http_timeout());
    pathbase_client_from(builder, base_url, token)
}

/// The streamed upload's client. The batch requests go through reqwest
/// directly: the generated client drops the status of a response whose
/// body it cannot decode, and a server without the batch routes answers
/// `404` with an empty body, which is exactly the status that selects the
/// single-request fallback. A 4 MiB body on a slow uplink has no sensible
/// total deadline, so this client bounds the connect and each read instead.
struct BatchClient {
    http: reqwest::Client,
    base_url: String,
}

impl BatchClient {
    fn new(base_url: &str, token: &str) -> Result<Self> {
        let builder = reqwest::Client::builder()
            .connect_timeout(BATCH_CONNECT_TIMEOUT)
            .read_timeout(BATCH_READ_TIMEOUT);
        Ok(Self {
            http: http_client(builder, Some(token))?,
            base_url: base_url.trim_end_matches('/').to_string(),
        })
    }

    /// `POST …/graphs/{id}/paths`: open a path from its first batch.
    fn open_route(&self, owner: &str, repo: &str, graph_id: &uuid::Uuid) -> String {
        use pathbase_client::encode_segment;
        format!(
            "{}/api/v1/u/{}/repos/{}/graphs/{graph_id}/paths",
            self.base_url,
            encode_segment(owner),
            encode_segment(repo)
        )
    }

    /// `POST …/graphs/{id}/paths/{path_id}/steps`: append a later batch.
    fn steps_route(
        &self,
        owner: &str,
        repo: &str,
        graph_id: &uuid::Uuid,
        path_id: &uuid::Uuid,
    ) -> String {
        format!("{}/{path_id}/steps", self.open_route(owner, repo, graph_id))
    }

    /// Send one batch body and decode a 2xx response as `T`.
    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &str,
    ) -> std::result::Result<T, BatchFailure> {
        let response = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/x-ndjson")
            .body(body.to_owned())
            .send()
            .await
            .map_err(BatchFailure::Transport)?;
        let status = response.status();
        let text = response.text().await.map_err(BatchFailure::Transport)?;
        decode_response(status, &text)
    }
}

impl BatchClient {
    /// `GET url` and decode a 2xx response as `T`.
    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> std::result::Result<T, BatchFailure> {
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(BatchFailure::Transport)?;
        let status = response.status();
        let text = response.text().await.map_err(BatchFailure::Transport)?;
        decode_response(status, &text)
    }
}

/// A batch route's answer: a 2xx body decoded as `T`, or why not. A 2xx
/// body that is not JSON at all is a page, not the API: a release
/// Pathbase answers routes it does not have with its web app's shell.
fn decode_response<T: serde::de::DeserializeOwned>(
    status: reqwest::StatusCode,
    text: &str,
) -> std::result::Result<T, BatchFailure> {
    if !status.is_success() {
        let body = error_body(text);
        let code = body.as_ref().and_then(|b| b.code.clone());
        let message = body
            .and_then(|b| b.error)
            .unwrap_or_else(|| short_body(text));
        return Err(BatchFailure::Status {
            status: status.as_u16(),
            code,
            message,
        });
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Err(_) => Err(BatchFailure::NotJson {
            status: status.as_u16(),
        }),
        Ok(value) => serde_json::from_value(value).map_err(|_| {
            BatchFailure::Other(format!("unexpected response body: {}", short_body(text)))
        }),
    }
}

fn pathbase_client_from(
    builder: reqwest::ClientBuilder,
    base_url: &str,
    token: Option<&str>,
) -> Result<pathbase_client::Client> {
    let client = http_client(builder, token)?;
    Ok(pathbase_client::Client::new_with_client(base_url, client))
}

fn http_client(builder: reqwest::ClientBuilder, token: Option<&str>) -> Result<reqwest::Client> {
    let mut builder = builder.user_agent(concat!("path-cli/", env!("CARGO_PKG_VERSION")));
    if let Some(t) = token {
        let mut headers = reqwest::header::HeaderMap::new();
        let mut auth = reqwest::header::HeaderValue::from_str(&format!("Bearer {t}"))
            .context("invalid characters in auth token")?;
        auth.set_sensitive(true);
        headers.insert(reqwest::header::AUTHORIZATION, auth);
        builder = builder.default_headers(headers);
    }
    builder.build().context("build pathbase http client")
}

/// Decode a toolpath JSON string into the typed `ToolpathDocument` the
/// generated upload bodies expect. A toolpath `Graph` document is a
/// `{graph, paths, meta?}` object — the parse can't fail on a
/// well-formed Graph.
fn parse_document(json: &str) -> Result<pathbase_client::types::ToolpathDocument> {
    serde_json::from_str(json).context("parse toolpath document")
}

/// Map the CLI's boolean `--public` flag to the wire-level visibility
/// the upload body expects. Public when `true`; `Unlisted` when `false`
/// — the historical "secret" semantic where the graph is addressed only
/// by its UUID share-link.
fn visibility_from_public_flag(public: bool) -> pathbase_client::types::Visibility {
    use pathbase_client::types::Visibility;
    if public {
        Visibility::Public
    } else {
        Visibility::Unlisted
    }
}

/// `POST /api/v1/u/anon/repos/pathstash/graphs` — public, rate-limited.
/// No auth. Anon graphs are always `Unlisted` (URL-addressable but
/// unlistable); the trade-off is that they aren't listable from any
/// user account. For listable uploads use [`graphs_post`] against an
/// authenticated session.
pub(crate) fn anon_graphs_post(base_url: &str, document_json: &str) -> Result<AnonGraphResponse> {
    let body = pathbase_client::types::UploadGraphBody {
        document: parse_document(document_json)?,
        name: None,
        visibility: None,
    };
    let client = pathbase_client(base_url, None)?;
    match block_on(client.create_anon_graph(&body)) {
        Ok(resp) => {
            let inner = resp.into_inner();
            Ok(AnonGraphResponse {
                id: inner.id,
                url: inner.url,
            })
        }
        Err(pathbase_client::Error::ErrorResponse(resp)) => {
            let code = resp.status().as_u16();
            match code {
                413 => bail!(
                    "anon upload exceeds the size cap — log in (`path auth login`) for a listable upload without that limit"
                ),
                429 => bail!("anon upload rate-limited; retry shortly or log in"),
                _ => {
                    // Surface the server's `ApiErrorResponse.error` (e.g. the
                    // 400 naming duplicate step IDs) instead of just the code.
                    let msg = resp.into_inner().error;
                    if msg.is_empty() {
                        bail!("anon upload failed (HTTP {code})")
                    } else {
                        bail!("anon upload failed (HTTP {code}): {msg}")
                    }
                }
            }
        }
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => {
            let status = resp.status();
            let body = block_on(resp.text()).unwrap_or_default();
            let msg = error_message(&body).unwrap_or_else(|| short_body(&body));
            if msg.is_empty() {
                bail!("anon upload failed ({status})")
            } else {
                bail!("anon upload failed ({status}): {msg}")
            }
        }
        Err(pathbase_client::Error::CommunicationError(e)) => {
            bail!("anon upload failed: {}", reqwest_hint(&e))
        }
        Err(e) => Err(anyhow!("anon upload failed: {}", full_chain(&e))),
    }
}

/// `POST /api/v1/u/{owner}/repos/{repo}/graphs` — listable upload to
/// a repo the authenticated user owns.
///
/// `name` is a free-form display label; it is **not** addressable —
/// the server addresses graphs by UUID. Pass `None` to let the server
/// default it.
///
/// `public=false` writes a secret/unlisted graph; the graph stays
/// addressable via its UUID share-link but doesn't appear in any
/// listing. `public=true` writes a `Public` graph that appears in
/// owner and public listings. The wire spec also exposes `Private`
/// (owner-only); the CLI flag is boolean so we don't surface it here.
pub(crate) fn graphs_post(
    base_url: &str,
    token: &str,
    owner: &str,
    repo: &str,
    name: Option<&str>,
    document_json: &str,
    public: bool,
) -> Result<CreatedGraph> {
    let body = pathbase_client::types::UploadGraphBody {
        document: parse_document(document_json)?,
        name: name.map(|s| s.to_string()),
        visibility: Some(visibility_from_public_flag(public)),
    };
    let client = pathbase_client(base_url, Some(token))?;
    match block_on(client.create_graph(owner, repo, &body)) {
        Ok(resp) => {
            let inner = resp.into_inner();
            Ok(CreatedGraph {
                id: inner.id,
                url: inner.url,
                visibility: inner.visibility,
                paths: inner.paths,
            })
        }
        Err(pathbase_client::Error::ErrorResponse(resp)) => {
            let code = resp.status().as_u16();
            if code == 401 {
                bail!(relogin_message(base_url))
            }
            // Declared error responses (e.g. the 400 from duplicate step IDs)
            // carry an `ApiErrorResponse { code, error }` body — surface the
            // human-readable `error` rather than just the status code.
            let body = resp.into_inner();
            let message = if body.error.is_empty() {
                format!("upload to {owner}/{repo} failed (HTTP {code})")
            } else {
                format!(
                    "upload to {owner}/{repo} failed (HTTP {code}): {}",
                    body.error
                )
            };
            Err(Refusal::error(Some(body.code.to_string()), message))
        }
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => {
            let status = resp.status();
            let body = block_on(resp.text()).unwrap_or_default();
            let parsed = error_body(&body).unwrap_or(ErrorBody {
                code: None,
                error: None,
            });
            let message = match parsed.error.as_deref().unwrap_or(&body) {
                "" => {
                    format!("upload to {owner}/{repo} returned unexpected status: HTTP {status}")
                }
                msg => format!("upload to {owner}/{repo} failed ({status}): {msg}"),
            };
            Err(Refusal::error(parsed.code, message))
        }
        Err(pathbase_client::Error::CommunicationError(e)) => {
            bail!("upload to {owner}/{repo} failed: {}", reqwest_hint(&e))
        }
        Err(e) => Err(anyhow!(
            "upload to {owner}/{repo} failed: {}",
            full_chain(&e)
        )),
    }
}

/// The server refused an upload: the API error code its answer carried,
/// if any, and the message for the user. [`refusal_code`] reads the code
/// back from the `anyhow::Error` a create returns.
#[derive(Debug)]
pub(crate) struct Refusal {
    code: Option<String>,
    message: String,
}

impl Refusal {
    fn error(code: Option<String>, message: String) -> anyhow::Error {
        anyhow::Error::new(Self { code, message })
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}

/// The API error code of an upload the server refused.
pub(crate) fn refusal_code(e: &anyhow::Error) -> Option<&str> {
    e.downcast_ref::<Refusal>()?.code.as_deref()
}

/// `DELETE /api/v1/u/{owner}/repos/{repo}/graphs/{id}`.
pub(crate) fn graphs_delete(
    base_url: &str,
    token: &str,
    owner: &str,
    repo: &str,
    graph_id: &uuid::Uuid,
) -> Result<()> {
    let client = pathbase_client(base_url, Some(token))?;
    block_on(client.delete_graph(owner, repo, graph_id))
        .map(|_| ())
        .map_err(|e| anyhow!("delete graph {graph_id}: {}", full_chain(&e)))
}

fn relogin_message(base_url: &str) -> String {
    format!(
        "{base_url} rejected your stored credentials (HTTP 401). \
         Run `path auth login --url {base_url}` to authenticate against this server, \
         or pass `--anon` to upload anonymously."
    )
}

// ── Streamed upload ─────────────────────────────────────────────────────

/// Largest request body the streamed upload sends, and the document size
/// above which an authed upload is streamed at all.
pub(crate) const BATCH_BUDGET: usize = 4 * 1024 * 1024;

const BATCH_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const BATCH_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const BATCH_RETRIES: u32 = 3;
#[cfg(not(test))]
const RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(test)]
const RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(5);

/// One request body of a streamed path upload.
#[derive(Debug, Default, PartialEq)]
struct Batch {
    body: String,
    /// Id and line size of the largest `Step` line, for the 413 message.
    largest_step: Option<(String, usize)>,
}

/// Split the output of `Path::to_jsonl_writer` into request bodies of at
/// most `budget` bytes, cut at line boundaries. `step_ids` are the ids of
/// the `Step` lines in order. The bodies concatenate back to the input;
/// nothing is added.
///
/// A step and its `Signature` lines are never separated. A batch is only
/// closed once it contains a step, which keeps `PathOpen` and the
/// `ActorDef` lines with the first step. A step larger than the budget is
/// sent in a batch of its own, over budget.
fn pack_batches(jsonl: &str, step_ids: &[&str], budget: usize) -> Vec<Batch> {
    const STEP: &str = r#"{"Step":"#;
    const STEP_SIGNATURE: &str = r#"{"Signature":{"target":"step:"#;
    let line_end = |s: &str, from: usize| s[from..].find('\n').map_or(s.len(), |i| from + i + 1);

    let mut batches = Vec::new();
    let mut cur = Batch::default();
    let mut ids = step_ids.iter().copied();
    let mut rest = jsonl;
    while !rest.is_empty() {
        let mut end = line_end(rest, 0);
        let step = if rest.starts_with(STEP) {
            ids.next().map(|id| (id, end))
        } else {
            None
        };
        if step.is_some() {
            while rest[end..].starts_with(STEP_SIGNATURE) {
                end = line_end(rest, end);
            }
        }
        let (unit, tail) = rest.split_at(end);
        rest = tail;

        let has_step = cur.largest_step.is_some();
        if has_step && cur.body.len() + unit.len() > budget {
            batches.push(std::mem::take(&mut cur));
        }
        cur.body.push_str(unit);
        if let Some((id, len)) = step
            && cur.largest_step.as_ref().is_none_or(|(_, l)| len > *l)
        {
            cur.largest_step = Some((id.to_string(), len));
        }
    }
    if !cur.body.is_empty() {
        batches.push(cur);
    }
    batches
}

/// Step indices in a stable parents-first order, or `None` when the steps
/// already are. Parents outside the path are ignored.
fn parents_first_order(steps: &[toolpath::v1::Step]) -> Option<Vec<usize>> {
    use std::collections::{HashMap, HashSet};
    let index: HashMap<&str, usize> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.step.id.as_str(), i))
        .collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let ordered = steps.iter().all(|s| {
        let ok = s
            .step
            .parents
            .iter()
            .all(|p| !index.contains_key(p.as_str()) || seen.contains(p.as_str()));
        seen.insert(s.step.id.as_str());
        ok
    });
    if ordered {
        return None;
    }

    #[derive(Clone, Copy, PartialEq)]
    enum State {
        New,
        Open,
        Done,
    }
    let mut state = vec![State::New; steps.len()];
    let mut order = Vec::with_capacity(steps.len());
    for root in 0..steps.len() {
        let mut stack = vec![root];
        while let Some(&i) = stack.last() {
            if state[i] == State::Done {
                stack.pop();
                continue;
            }
            state[i] = State::Open;
            let pending = steps[i]
                .step
                .parents
                .iter()
                .filter_map(|p| index.get(p.as_str()).copied())
                .find(|&p| state[p] == State::New);
            match pending {
                Some(p) => stack.push(p),
                None => {
                    state[i] = State::Done;
                    order.push(i);
                    stack.pop();
                }
            }
        }
    }
    Some(order)
}

enum BatchFailure {
    Transport(reqwest::Error),
    /// A non-2xx answer: the status, the `ApiErrorResponse` code when
    /// the body carries one (known to this build or not), and the
    /// message.
    Status {
        status: u16,
        code: Option<String>,
        message: String,
    },
    /// A 2xx answer whose body is not JSON.
    NotJson {
        status: u16,
    },
    Other(String),
}

impl BatchFailure {
    fn retryable(&self) -> bool {
        match self {
            BatchFailure::Transport(_) => true,
            BatchFailure::Status { status, .. } => *status >= 500,
            BatchFailure::NotJson { .. } | BatchFailure::Other(_) => false,
        }
    }

    fn describe(&self) -> String {
        match self {
            BatchFailure::Transport(e) if e.is_connect() && e.is_timeout() => {
                format!("no connection after {}s", BATCH_CONNECT_TIMEOUT.as_secs())
            }
            BatchFailure::Transport(e) if e.is_timeout() => format!(
                "no data from the server for {}s",
                BATCH_READ_TIMEOUT.as_secs()
            ),
            BatchFailure::Transport(e) => reqwest_hint(e),
            BatchFailure::Status {
                status, message, ..
            } if message.is_empty() => format!("HTTP {status}"),
            BatchFailure::Status {
                status, message, ..
            } => format!("HTTP {status}: {message}"),
            BatchFailure::NotJson { status } => {
                format!("HTTP {status} with a body that is not JSON")
            }
            BatchFailure::Other(msg) => msg.clone(),
        }
    }
}

/// Run one batch request, retrying transport errors and 5xx responses.
/// Both batch routes are idempotent for a replayed body, so a retry after
/// a lost response is safe.
fn post_batch<T: serde::de::DeserializeOwned>(
    client: &BatchClient,
    url: &str,
    body: &str,
) -> std::result::Result<T, BatchFailure> {
    with_retries(|| block_on(client.send(url, body)))
}

/// Run `request`, retrying transport errors and 5xx responses with
/// backoff, up to [`BATCH_RETRIES`] times.
fn with_retries<T>(
    request: impl Fn() -> std::result::Result<T, BatchFailure>,
) -> std::result::Result<T, BatchFailure> {
    let mut retries = 0;
    loop {
        match request() {
            Err(f) if f.retryable() && retries < BATCH_RETRIES => {
                retries += 1;
                eprintln!(
                    "  batch failed ({}); retry {retries}/{BATCH_RETRIES}",
                    f.describe()
                );
                std::thread::sleep(RETRY_BACKOFF * 2u32.pow(retries - 1));
            }
            other => return other,
        }
    }
}

/// Upload a graph too large for one request: create it with `paths: []`,
/// then send each inline path as batches of RFC-jsonl lines of at most
/// `budget` bytes. The first batch of a path opens it
/// ([`BatchClient::open_route`]); the rest append to it
/// ([`BatchClient::steps_route`]).
///
/// If any batch fails, the partly uploaded graph is deleted (best effort)
/// before the error is returned. A `404` or `405` on a path's first batch
/// means the server does not serve the batch routes; the whole document is
/// then sent with [`graphs_post`] instead. `$ref` path entries are skipped;
/// callers route documents containing them to [`graphs_post`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn graphs_post_streamed(
    base_url: &str,
    token: &str,
    owner: &str,
    repo: &str,
    name: Option<&str>,
    doc: &toolpath::v1::Graph,
    public: bool,
    budget: usize,
) -> Result<CreatedGraph> {
    let shell = toolpath::v1::Graph {
        graph: doc.graph.clone(),
        paths: Vec::new(),
        meta: doc.meta.clone(),
    };
    let shell_json = serde_json::to_string(&shell).context("serialize graph")?;
    let mut created = graphs_post(base_url, token, owner, repo, name, &shell_json, public)?;
    let graph_id = created.id;

    let client = BatchClient::new(base_url, token)?;
    match stream_paths(&client, owner, repo, &graph_id, doc, budget) {
        Ok(paths) => {
            created.paths = paths;
            Ok(created)
        }
        Err(e) => {
            if let Ok(typed) = pathbase_client(base_url, Some(token)) {
                let _ = block_on(typed.delete_graph(owner, repo, &graph_id));
            }
            match (&e.failure, e.largest_step) {
                (
                    BatchFailure::Status {
                        status: 404 | 405, ..
                    },
                    _,
                ) if e.opening_path => {
                    eprintln!(
                        "note: {base_url} does not serve streamed upload; \
                         sending the document in one request"
                    );
                    let json = serde_json::to_string(doc).context("serialize graph")?;
                    graphs_post(base_url, token, owner, repo, name, &json, public)
                }
                (BatchFailure::Status { status: 401, .. }, _) => bail!(relogin_message(base_url)),
                (BatchFailure::Status { status: 413, .. }, Some((id, len))) => {
                    let step_alone = if len * 2 > e.body_len {
                        format!("; step {id} itself is too large for one request")
                    } else {
                        String::new()
                    };
                    bail!(
                        "upload to {owner}/{repo} failed (HTTP 413): batch {} of path {} is {} bytes \
                         (largest step {id}: {len} bytes); the server refused it as too large{step_alone}",
                        e.batch_no,
                        e.path_id,
                        e.body_len
                    )
                }
                (failure, _) => {
                    let code = match failure {
                        BatchFailure::Status { code, .. } => code.clone(),
                        _ => None,
                    };
                    Err(Refusal::error(
                        code,
                        format!("upload to {owner}/{repo} failed: {}", failure.describe()),
                    ))
                }
            }
        }
    }
}

struct StreamError {
    failure: BatchFailure,
    /// The failing batch, for the 413 message.
    path_id: String,
    batch_no: usize,
    body_len: usize,
    largest_step: Option<(String, usize)>,
    /// The failing request was a path's first batch (the open route).
    opening_path: bool,
}

/// Stream each inline path of `doc` into the graph. Returns the opened
/// paths in document order, as `POST /graphs` lists them.
fn stream_paths(
    client: &BatchClient,
    owner: &str,
    repo: &str,
    graph_id: &uuid::Uuid,
    doc: &toolpath::v1::Graph,
    budget: usize,
) -> std::result::Result<Vec<pathbase_client::types::CreatedPath>, Box<StreamError>> {
    use toolpath::v1::PathOrRef;

    let paths: Vec<&toolpath::v1::Path> = doc
        .paths
        .iter()
        .filter_map(|p| match p {
            PathOrRef::Path(p) => Some(p.as_ref()),
            PathOrRef::Ref(_) => None,
        })
        .collect();
    let mut opened = Vec::with_capacity(paths.len());
    for (pi, path) in paths.iter().enumerate() {
        let reordered;
        let path = match parents_first_order(&path.steps) {
            Some(order) => {
                reordered = toolpath::v1::Path {
                    path: path.path.clone(),
                    steps: order.iter().map(|&i| path.steps[i].clone()).collect(),
                    meta: path.meta.clone(),
                };
                &reordered
            }
            None => *path,
        };
        let jsonl = path.to_jsonl_string().expect("write jsonl to memory");
        let step_ids: Vec<&str> = path.steps.iter().map(|s| s.step.id.as_str()).collect();
        let batches = pack_batches(&jsonl, &step_ids, budget);

        let mut path_id = uuid::Uuid::nil();
        for (bi, batch) in batches.iter().enumerate() {
            eprintln!(
                "Uploading path {}/{}, batch {}/{} ({} bytes)",
                pi + 1,
                paths.len(),
                bi + 1,
                batches.len(),
                batch.body.len()
            );
            let stream_error = |failure| {
                Box::new(StreamError {
                    failure,
                    path_id: path.path.id.clone(),
                    batch_no: bi + 1,
                    body_len: batch.body.len(),
                    largest_step: batch.largest_step.clone(),
                    opening_path: bi == 0,
                })
            };
            if bi == 0 {
                let url = client.open_route(owner, repo, graph_id);
                let opened: pathbase_client::types::OpenPathResponse =
                    post_batch(client, &url, &batch.body).map_err(stream_error)?;
                path_id = opened.path_id;
            } else {
                let url = client.steps_route(owner, repo, graph_id, &path_id);
                let _: pathbase_client::types::AppendStepsResponse =
                    post_batch(client, &url, &batch.body).map_err(stream_error)?;
            }
        }
        opened.push(pathbase_client::types::CreatedPath {
            id: path.path.id.clone(),
            server_id: path_id,
        });
    }
    Ok(opened)
}

/// Create a graph from `doc` (whose JSON is `body`) in `owner/repo`: one
/// request when it fits [`BATCH_BUDGET`] or cannot be streamed, else
/// [`graphs_post_streamed`]. The streamed routes take inline paths with
/// at least one step; any other document goes up in one request
/// whatever its size.
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_graph(
    base_url: &str,
    token: &str,
    owner: &str,
    repo: &str,
    name: Option<&str>,
    doc: &toolpath::v1::Graph,
    body: &str,
    public: bool,
) -> Result<CreatedGraph> {
    let streamable = doc.paths.iter().all(|p| match p {
        toolpath::v1::PathOrRef::Path(p) => !p.steps.is_empty(),
        toolpath::v1::PathOrRef::Ref(_) => false,
    });
    if body.len() <= BATCH_BUDGET || !streamable {
        graphs_post(base_url, token, owner, repo, name, body, public)
    } else {
        graphs_post_streamed(
            base_url,
            token,
            owner,
            repo,
            name,
            doc,
            public,
            BATCH_BUDGET,
        )
    }
}

// ── Append to a stored path ─────────────────────────────────────────────

/// Why a sync request to a stored path (an append, a read of its step
/// ids, a read of its graph's URL) failed. The sync client answers
/// `Frozen` with a continuation, `Gone` and `InheritedStepRedefined`
/// with a fresh graph, and `InvalidDocument` with an ids diff or a
/// fresh graph.
#[derive(Debug)]
pub(crate) enum AppendError {
    /// `409 write_to_frozen`: the path can no longer change.
    Frozen,
    /// `404 not_found`: the graph or the path is gone.
    Gone,
    /// `400 invalid_document`: a step conflicts with what is stored.
    InvalidDocument(String),
    /// `400 inherited_step_redefined`: a step's id is stored along the
    /// path's parent chain, possibly above a parent the caller cannot
    /// read.
    InheritedStepRedefined(String),
    /// Anything else, described for the user.
    Other(String),
}

impl std::fmt::Display for AppendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppendError::Frozen => f.write_str("the path is frozen"),
            AppendError::Gone => f.write_str("the path is gone"),
            AppendError::InvalidDocument(msg) => write!(f, "the server refused a step: {msg}"),
            AppendError::InheritedStepRedefined(msg) => {
                write!(f, "a step is stored along the path's parents: {msg}")
            }
            AppendError::Other(msg) => f.write_str(msg),
        }
    }
}

impl AppendError {
    /// Classify `failure` of a request to `route` (named for the user).
    /// A route answered by a page rather than the API, or by a `404` or
    /// `405` with no error code, is one the server does not have: it
    /// does not support incremental sharing. A code this build does not
    /// know is the API answering: the failure keeps the server's message.
    fn from_failure(base_url: &str, route: &str, failure: BatchFailure) -> Self {
        let raw = match &failure {
            BatchFailure::Status { code, .. } => code.as_deref(),
            _ => None,
        };
        let code = raw.and_then(|c| c.parse::<ApiErrorCode>().ok());
        match (&failure, code) {
            (BatchFailure::Status { status: 409, .. }, Some(ApiErrorCode::WriteToFrozen)) => {
                Self::Frozen
            }
            (BatchFailure::Status { status: 404, .. }, Some(ApiErrorCode::NotFound)) => Self::Gone,
            (
                BatchFailure::Status {
                    status: 400,
                    message,
                    ..
                },
                Some(ApiErrorCode::InvalidDocument),
            ) => Self::InvalidDocument(message.clone()),
            (
                BatchFailure::Status {
                    status: 400,
                    message,
                    ..
                },
                Some(ApiErrorCode::InheritedStepRedefined),
            ) => Self::InheritedStepRedefined(message.clone()),
            (BatchFailure::Status { status: 401, .. }, _) => Self::Other(relogin_message(base_url)),
            (
                BatchFailure::Status {
                    status: 404 | 405, ..
                },
                _,
            )
            | (BatchFailure::NotJson { .. }, _)
                if raw.is_none() =>
            {
                Self::Other(format!(
                    "{base_url} does not support incremental sharing: it does not serve {route}; \
                     upgrade the server"
                ))
            }
            (
                BatchFailure::Status {
                    status, message, ..
                },
                None,
            ) if raw.is_some() => Self::Other(format!(
                "{route}: HTTP {status} ({}): {message}",
                raw.unwrap_or_default()
            )),
            _ => Self::Other(format!("{route}: {}", failure.describe())),
        }
    }
}

/// Append `steps` (sent in that order, or parents first when they are
/// not) to the stored path at `path_url` (its API URL, as
/// [`remote_path_url`] spells it), then a `Head` line naming `head`.
/// `path` gives the identity and actors the lines are written with.
/// The body is the RFC JSONL writer's output for those steps without
/// its `PathOpen` and `PathClose`: the path's `ActorDef` lines, each
/// step with its `Signature` lines, and the `Head`, split into requests
/// of at most `budget` bytes as the streamed upload splits a path.
pub(crate) fn append_steps(
    base_url: &str,
    token: &str,
    path_url: &str,
    path: &toolpath::v1::Path,
    mut steps: Vec<toolpath::v1::Step>,
    head: &str,
    budget: usize,
) -> std::result::Result<(), AppendError> {
    if let Some(order) = parents_first_order(&steps) {
        steps = order.iter().map(|&i| steps[i].clone()).collect();
    }
    let actors = path.meta.as_ref().and_then(|m| m.actors.clone());
    let tail = toolpath::v1::Path {
        path: toolpath::v1::PathIdentity {
            head: head.to_string(),
            ..path.path.clone()
        },
        steps,
        meta: Some(toolpath::v1::PathMeta {
            actors,
            ..Default::default()
        }),
    };
    let jsonl = tail.to_jsonl_string().expect("write jsonl to memory");
    let after_open = jsonl.split_once('\n').map_or("", |(_, rest)| rest);
    let close = after_open
        .trim_end_matches('\n')
        .rfind('\n')
        .map_or(0, |i| i + 1);
    let body = &after_open[..close];
    let step_ids: Vec<&str> = tail.steps.iter().map(|s| s.step.id.as_str()).collect();
    let batches = pack_batches(body, &step_ids, budget);

    let client =
        BatchClient::new(base_url, token).map_err(|e| AppendError::Other(e.to_string()))?;
    let url = format!("{path_url}/steps");
    for (bi, batch) in batches.iter().enumerate() {
        if batches.len() > 1 {
            eprintln!(
                "  appending batch {}/{} ({} bytes)",
                bi + 1,
                batches.len(),
                batch.body.len()
            );
        }
        let _: pathbase_client::types::AppendStepsResponse = post_batch(&client, &url, &batch.body)
            .map_err(|f| {
                AppendError::from_failure(base_url, "the append route (POST …/steps)", f)
            })?;
    }
    Ok(())
}

/// A stored path's step ids, as the step-ids route answers.
#[derive(Debug, Deserialize)]
pub(crate) struct StepIds {
    /// The path's ids in document order; with `composed`, followed by
    /// each parent's along the chain, nearest first.
    pub(crate) step_ids: Vec<String>,
    /// The parent the caller cannot read, where the walk stopped: ids
    /// stored above it are missing from `step_ids`.
    #[serde(default)]
    pub(crate) truncated_at: Option<toolpath::v1::Parent>,
}

/// The ids of the steps stored in the path at `path_url`, in document
/// order, followed with `composed` by the ids stored along its
/// parent chain, nearest first, as far as the caller can read.
pub(crate) fn path_step_ids(
    base_url: &str,
    token: &str,
    path_url: &str,
    composed: bool,
) -> std::result::Result<StepIds, AppendError> {
    let client =
        BatchClient::new(base_url, token).map_err(|e| AppendError::Other(e.to_string()))?;
    let url = if composed {
        format!("{path_url}/step-ids?composed=true")
    } else {
        format!("{path_url}/step-ids")
    };
    with_retries(|| block_on(client.get::<StepIds>(&url)))
        .map_err(|f| AppendError::from_failure(base_url, "the step-ids route (GET …/step-ids)", f))
}

/// The server's URL for the graph holding the path at the API URL
/// `path_url`: its page, and the `uri` a child path's `parent` names it
/// by. Read from `GET …/graphs/{id}/summary`, since only the server
/// knows its public URL.
pub(crate) fn graph_url(
    base_url: &str,
    token: &str,
    path_url: &str,
) -> std::result::Result<String, AppendError> {
    #[derive(Deserialize)]
    struct Summary {
        url: String,
    }
    let graph = path_url
        .rfind("/paths/")
        .map(|cut| &path_url[..cut])
        .ok_or_else(|| AppendError::Other(format!("{path_url} is not a Pathbase path URL")))?;
    let client =
        BatchClient::new(base_url, token).map_err(|e| AppendError::Other(e.to_string()))?;
    with_retries(|| block_on(client.get::<Summary>(&format!("{graph}/summary"))))
        .map(|summary| summary.url)
        .map_err(|f| {
            AppendError::from_failure(base_url, "the graph summary route (GET …/summary)", f)
        })
}

/// An error answer's body: the API's `ApiErrorResponse`, or the part of
/// it a proxy or an older server sends (an `error` with no `code`). The
/// code is read as a string, so one newer than this build still leaves
/// the body, and its message, readable.
#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

fn error_body(body: &str) -> Option<ErrorBody> {
    serde_json::from_str(body).ok()
}

fn error_message(body: &str) -> Option<String> {
    error_body(body)?.error
}

/// Walk an error's `source()` chain and join each link's `Display`
/// with `: `. progenitor's `CommunicationError(reqwest::Error)`
/// renders as "error sending request" by default — the actually-useful
/// detail (timeout / connection refused / TLS handshake) sits two or
/// three levels down in `source()`. This surfaces it.
fn full_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut s = err.to_string();
    let mut cur = err.source();
    while let Some(c) = cur {
        s.push_str(": ");
        s.push_str(&c.to_string());
        cur = c.source();
    }
    s
}

/// Classify a `reqwest::Error` into a short hint so users can tell
/// "took too long" from "couldn't connect" from "server hung up." Falls
/// back to the full source chain when no specific hint applies.
fn reqwest_hint(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return "request timed out after 30s — try again, or shrink the upload".to_string();
    }
    if err.is_connect() {
        return format!("couldn't connect to server: {}", full_chain(err));
    }
    if err.is_body() {
        return format!("body error: {}", full_chain(err));
    }
    if err.is_decode() {
        return format!("response decode error: {}", full_chain(err));
    }
    full_chain(err)
}

/// `POST /api/v1/u/{owner}/repos` — create a repo owned by the
/// authenticated user. Owner must match the caller's username.
/// Visibility defaults to `Public` per server spec; we don't override
/// it here because the only documented caller (`run_pathbase_inner`)
/// uses this to ensure the user's `pathstash` exists, and `pathstash`
/// is system-pinned to `Unlisted` by direct DB seeding regardless of
/// what this endpoint asks for.
///
/// Treats 409 (already exists) as success so callers can use this
/// idempotently to ensure a repo exists before uploading to it.
pub(crate) fn repos_post(base_url: &str, token: &str, owner: &str, name: &str) -> Result<()> {
    let body = pathbase_client::types::CreateRepoBody {
        name: name.to_string(),
        description: None,
        associated_url: None,
        visibility: None,
    };
    let client = pathbase_client(base_url, Some(token))?;
    match block_on(client.create_repo(owner, &body)) {
        Ok(_) => Ok(()),
        Err(pathbase_client::Error::ErrorResponse(resp)) => match resp.status().as_u16() {
            401 => bail!(relogin_message(base_url)),
            409 => Ok(()),
            code => bail!("creating repo {name} failed (HTTP {code})"),
        },
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => match resp.status().as_u16() {
            409 => Ok(()),
            code => bail!("creating repo {name} returned unexpected status: HTTP {code}"),
        },
        Err(pathbase_client::Error::CommunicationError(e)) => {
            bail!("creating repo {name} failed: {}", reqwest_hint(&e))
        }
        Err(e) => Err(anyhow!("creating repo {name} failed: {}", full_chain(&e))),
    }
}

/// `GET /api/v1/u/{owner}/repos/{repo}/graphs/{id}/download` — fetch
/// the reconstructed Graph document by UUID.
///
/// `id` must be a graph UUID (parsed before the wire call). Pathbase 1.1
/// addresses graphs by UUID only; the old slug-style references aren't
/// resolvable here. `Private` graphs 404 unless the caller is
/// owner-authenticated; `Public` and `Unlisted` graphs are readable by
/// anyone with the UUID.
///
/// Returns a serialized JSON string. The generated client decodes into
/// `serde_json::Map`, which we re-serialize on the way out — keys may
/// be reordered relative to the server's bytes, but the consumer parses
/// to `Graph` and re-serializes anyway, so byte-fidelity isn't a real
/// requirement.
pub(crate) fn graphs_download(
    base_url: &str,
    token: Option<&str>,
    owner: &str,
    repo: &str,
    id: &str,
) -> Result<String> {
    let uuid: uuid::Uuid = id
        .parse()
        .with_context(|| format!("not a valid graph UUID: {id}"))?;
    let client = pathbase_client(base_url, token)?;
    match block_on(client.download_graph(owner, repo, &uuid)) {
        Ok(resp) => {
            let map = resp.into_inner();
            serde_json::to_string(&map).context("re-serializing downloaded graph")
        }
        Err(pathbase_client::Error::ErrorResponse(resp)) => match resp.status() {
            reqwest::StatusCode::NOT_FOUND => bail!(
                "{owner}/{repo}/{id} not found on {base_url} (or it's a private graph \
                 and you're not the owner — run `path auth login --url {base_url}`)"
            ),
            status => bail!("download of {owner}/{repo}/{id} failed ({status})"),
        },
        Err(pathbase_client::Error::UnexpectedResponse(resp)) => {
            let status = resp.status();
            let body = block_on(resp.text()).unwrap_or_default();
            let msg = error_message(&body).unwrap_or_else(|| short_body(&body));
            bail!("download of {owner}/{repo}/{id} failed ({status}): {msg}")
        }
        Err(pathbase_client::Error::CommunicationError(e)) => bail!(
            "download of {owner}/{repo}/{id} failed: {}",
            reqwest_hint(&e)
        ),
        Err(e) => Err(anyhow!(
            "download of {owner}/{repo}/{id} failed: {}",
            full_chain(&e)
        )),
    }
}

// ── File storage ────────────────────────────────────────────────────────

pub(crate) fn credentials_path() -> Result<PathBuf> {
    Ok(config_dir()?.join(crate::config::CREDENTIALS_FILE_NAME))
}

/// On-disk shape of `credentials.json`: one login per server.
///
/// The top-level `url`/`token`/`user` are the most recent login — the
/// server commands default to when neither `--url` nor `$PATHBASE_URL`
/// names one — and are exactly the single-session object older
/// binaries wrote and still read (they ignore `sessions`). `sessions`
/// holds every login, keyed by [`session_key`]. A file with no
/// `sessions` is the old format and reads as a one-entry map.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CredentialsFile {
    #[serde(flatten)]
    current: StoredSession,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    sessions: BTreeMap<String, StoredSession>,
}

impl CredentialsFile {
    fn new(current: StoredSession) -> Self {
        let mut sessions = BTreeMap::new();
        sessions.insert(session_key(&current.url), current.clone());
        Self { current, sessions }
    }

    /// Every login, including an old-format file's single one.
    fn all(&self) -> BTreeMap<String, StoredSession> {
        let mut all = self.sessions.clone();
        all.entry(session_key(&self.current.url))
            .or_insert_with(|| self.current.clone());
        all
    }
}

/// Map key for a server: `scheme://host[:port]`, lowercased, so
/// `https://Pathbase.dev/` and `https://pathbase.dev` are one login and
/// `http://` and `https://` on the same host are two.
pub(crate) fn session_key(url: &str) -> String {
    host_of(url.trim_end_matches('/')).to_ascii_lowercase()
}

fn read_credentials(path: &Path) -> Result<Option<CredentialsFile>> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(None),
        Ok(s) => Ok(Some(serde_json::from_str(&s).with_context(|| {
            format!("decode credentials at {}", path.display())
        })?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("read {}: {e}", path.display())),
    }
}

/// Record a login and make it the most recent one. Logins to other
/// servers are kept.
pub(crate) fn store_session(path: &Path, s: &StoredSession) -> Result<()> {
    let mut file = match read_credentials(path)? {
        Some(existing) => CredentialsFile {
            current: s.clone(),
            sessions: existing.all(),
        },
        None => CredentialsFile::new(s.clone()),
    };
    file.sessions.insert(session_key(&s.url), s.clone());
    write_credentials(path, &file)
}

fn write_credentials(path: &Path, file: &CredentialsFile) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("credentials path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }

    let payload = serde_json::to_string_pretty(file)?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // Open already restricted to 0600 so there is never a moment
        // where the token exists world/group-readable under a permissive
        // umask. `truncate` rather than `create_new`: the file is
        // rewritten in place on every login.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        // `mode` only applies when the file is created; tighten a file
        // that already existed before any token is written into it.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod {}", path.display()))?;
        f.write_all(payload.as_bytes())
            .with_context(|| format!("write {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, payload).with_context(|| format!("write {}", path.display()))?;
    }
    Ok(())
}

/// The most recent login, whichever server it was for.
pub(crate) fn load_session(path: &Path) -> Result<Option<StoredSession>> {
    Ok(read_credentials(path)?.map(|f| f.current))
}

/// The login for `url`'s server, if there is one. Never returns another
/// server's token.
pub(crate) fn load_session_for(path: &Path, url: &str) -> Result<Option<StoredSession>> {
    let key = session_key(url);
    Ok(read_credentials(path)?.and_then(|f| f.all().remove(&key)))
}

/// Every stored login, ordered by server.
pub(crate) fn load_all_sessions(path: &Path) -> Result<Vec<StoredSession>> {
    Ok(read_credentials(path)?
        .map(|f| f.all().into_values().collect())
        .unwrap_or_default())
}

/// Forget the login for `url`'s server and keep the others. If it was
/// the most recent one, the next remaining login takes its place; if
/// none remain, the file is removed.
pub(crate) fn clear_session_for(path: &Path, url: &str) -> Result<()> {
    let Some(file) = read_credentials(path)? else {
        return Ok(());
    };
    let key = session_key(url);
    let mut sessions = file.all();
    sessions.remove(&key);
    let current = if session_key(&file.current.url) == key {
        match sessions.values().next() {
            Some(next) => next.clone(),
            None => return clear_session(path),
        }
    } else {
        file.current
    };
    write_credentials(path, &CredentialsFile { current, sessions })
}

/// The server a stored-login command acts on: `--url`, then
/// `$PATHBASE_URL`, then the most recent login, then the default.
pub(crate) fn resolve_session_url(cli_url: Option<String>) -> String {
    if cli_url.is_some() || std::env::var(PATHBASE_URL_ENV).is_ok() {
        return resolve_url(cli_url);
    }
    credentials_path()
        .ok()
        .and_then(|p| load_session(&p).ok().flatten())
        .map(|s| s.url)
        .unwrap_or_else(|| resolve_url(None))
}

pub(crate) fn clear_session(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow!("remove {}: {e}", path.display())),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn sample() -> StoredSession {
        StoredSession {
            url: "https://pathbase.dev".into(),
            token: "tok".into(),
            user: User {
                id: "u1".into(),
                username: "alice".into(),
                email: Some("alice@example.com".into()),
                display_name: None,
            },
        }
    }

    #[test]
    fn resolve_url_prefers_cli_flag() {
        let got = resolve_url(Some("https://example.com/".into()));
        assert_eq!(got, "https://example.com");
    }

    #[test]
    fn host_of_strips_path() {
        assert_eq!(host_of("https://pathbase.dev"), "https://pathbase.dev");
        assert_eq!(host_of("https://pathbase.dev/"), "https://pathbase.dev");
        assert_eq!(
            host_of("https://pathbase.dev/api/v1/traces"),
            "https://pathbase.dev"
        );
        assert_eq!(
            host_of("http://127.0.0.1:9000/foo"),
            "http://127.0.0.1:9000"
        );
        assert_eq!(host_of("not-a-url"), "not-a-url");
    }

    #[test]
    fn short_body_handles_empty_and_whitespace() {
        assert_eq!(short_body(""), "<empty body>");
        assert_eq!(short_body("   \n\t  "), "<empty body>");
    }

    #[test]
    fn short_body_collapses_newlines_to_spaces() {
        assert_eq!(short_body("line1\nline2\r\nline3"), "line1 line2  line3");
    }

    #[test]
    fn short_body_truncates_long_input_with_ellipsis() {
        let long = "x".repeat(500);
        let s = short_body(&long);
        assert_eq!(s.chars().count(), 200);
        assert!(s.ends_with('…'));
    }

    #[test]
    fn store_then_load_roundtrips_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        assert!(load_session(&path).unwrap().is_none());
        store_session(&path, &sample()).unwrap();
        let back = load_session(&path).unwrap().unwrap();
        assert_eq!(back.user.username, "alice");
        assert_eq!(back.token, "tok");
    }

    #[test]
    fn store_creates_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("nested")
            .join("dir")
            .join("credentials.json");
        store_session(&path, &sample()).unwrap();
        assert!(path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn store_sets_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        store_session(&path, &sample()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "expected 0600 on credentials file, got {mode:o}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn store_tightens_an_existing_permissive_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        store_session(&path, &sample()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600 after rewrite, got {mode:o}");
    }

    #[test]
    fn clear_on_missing_file_is_ok() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.json");
        assert!(clear_session(&path).is_ok());
    }

    fn session_at(url: &str, username: &str, token: &str) -> StoredSession {
        StoredSession {
            url: url.into(),
            token: token.into(),
            user: User {
                id: format!("id-{username}"),
                username: username.into(),
                email: None,
                display_name: None,
            },
        }
    }

    #[test]
    fn session_key_normalizes_case_and_trailing_slash_but_keeps_scheme() {
        assert_eq!(session_key("https://Pathbase.dev/"), "https://pathbase.dev");
        assert_eq!(
            session_key("http://pathbase.localhost"),
            "http://pathbase.localhost"
        );
        assert_ne!(
            session_key("http://pathbase.dev"),
            session_key("https://pathbase.dev")
        );
        assert_eq!(
            session_key("http://127.0.0.1:9000/api"),
            "http://127.0.0.1:9000"
        );
    }

    #[test]
    fn old_single_session_file_reads_as_one_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        // Exactly what binaries before per-server logins wrote.
        std::fs::write(
            &path,
            r#"{"url":"https://pathbase.dev","token":"old","user":{"id":"1","username":"alice"}}"#,
        )
        .unwrap();
        assert_eq!(load_session(&path).unwrap().unwrap().token, "old");
        assert_eq!(
            load_session_for(&path, "https://pathbase.dev/")
                .unwrap()
                .unwrap()
                .token,
            "old"
        );
        assert!(
            load_session_for(&path, "http://pathbase.localhost")
                .unwrap()
                .is_none()
        );
        assert_eq!(load_all_sessions(&path).unwrap().len(), 1);
    }

    #[test]
    fn logins_to_two_servers_are_kept_side_by_side() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        store_session(&path, &session_at("https://pathbase.dev", "alice", "prod")).unwrap();
        store_session(
            &path,
            &session_at("http://pathbase.localhost", "dev", "local"),
        )
        .unwrap();

        let prod = load_session_for(&path, "https://pathbase.dev")
            .unwrap()
            .unwrap();
        let local = load_session_for(&path, "http://pathbase.localhost")
            .unwrap()
            .unwrap();
        assert_eq!(
            (prod.token.as_str(), local.token.as_str()),
            ("prod", "local")
        );
        // The most recent login is the default.
        assert_eq!(load_session(&path).unwrap().unwrap().token, "local");
        assert_eq!(load_all_sessions(&path).unwrap().len(), 2);
    }

    #[test]
    fn relogin_to_same_server_replaces_its_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        store_session(&path, &session_at("https://pathbase.dev", "alice", "a")).unwrap();
        store_session(&path, &session_at("https://pathbase.dev/", "alice", "b")).unwrap();
        let all = load_all_sessions(&path).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].token, "b");
    }

    #[test]
    fn new_file_stays_readable_as_a_single_session() {
        // Older binaries decode the whole file as one `StoredSession`;
        // the top level must stay the most recent login.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        store_session(&path, &session_at("https://pathbase.dev", "alice", "prod")).unwrap();
        store_session(
            &path,
            &session_at("http://pathbase.localhost", "dev", "local"),
        )
        .unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let old_reader: StoredSession = serde_json::from_str(&raw).unwrap();
        assert_eq!(old_reader.token, "local");
    }

    #[test]
    fn logout_of_one_server_keeps_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        store_session(&path, &session_at("https://pathbase.dev", "alice", "prod")).unwrap();
        store_session(
            &path,
            &session_at("http://pathbase.localhost", "dev", "local"),
        )
        .unwrap();

        // Logging out of the default promotes the remaining login.
        clear_session_for(&path, "http://pathbase.localhost").unwrap();
        assert!(
            load_session_for(&path, "http://pathbase.localhost")
                .unwrap()
                .is_none()
        );
        assert_eq!(load_session(&path).unwrap().unwrap().token, "prod");

        clear_session_for(&path, "https://pathbase.dev").unwrap();
        assert!(!path.exists(), "last logout removes the file");
    }

    #[test]
    fn logout_of_unknown_server_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        store_session(&path, &session_at("https://pathbase.dev", "alice", "prod")).unwrap();
        clear_session_for(&path, "http://elsewhere.test").unwrap();
        assert_eq!(load_session(&path).unwrap().unwrap().token, "prod");
        assert!(clear_session_for(&dir.path().join("missing.json"), "https://x.test").is_ok());
    }

    #[test]
    fn load_empty_file_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        std::fs::write(&path, "").unwrap();
        assert!(load_session(&path).unwrap().is_none());
    }

    // ── Mock HTTP server ─────────────────────────────────────────────

    /// A canned HTTP/1.1 responder. Binds to 127.0.0.1 on a free port and
    /// serves one connection per scripted response: reads one request
    /// (headers + body), writes the response, closes.
    pub(crate) struct MockServer {
        port: u16,
        thread: Option<std::thread::JoinHandle<Vec<Vec<u8>>>>,
    }

    impl MockServer {
        pub(crate) fn start(status_line: &'static str, body: &'static str) -> Self {
            Self::start_sequence(vec![(status_line, body.to_string())])
        }

        /// Serve `responses` in order, one connection each. An empty status
        /// line closes that connection without responding.
        pub(crate) fn start_sequence(responses: Vec<(&'static str, String)>) -> Self {
            Self::start_raw(
                responses
                    .into_iter()
                    .map(|(status_line, body)| Self::response(status_line, &body))
                    .collect(),
            )
        }

        /// Write each response verbatim, one connection each. An empty
        /// response closes that connection without writing.
        pub(crate) fn start_raw(responses: Vec<String>) -> Self {
            use std::net::TcpListener;

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let thread = std::thread::spawn(move || {
                responses
                    .into_iter()
                    .map(|response| {
                        let (stream, _addr) = listener.accept().unwrap();
                        Self::serve(stream, &response)
                    })
                    .collect()
            });
            MockServer {
                port,
                thread: Some(thread),
            }
        }

        /// A complete JSON response, or nothing for an empty status line.
        pub(crate) fn response(status_line: &str, body: &str) -> String {
            if status_line.is_empty() {
                return String::new();
            }
            format!(
                "{status_line}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        }

        fn serve(mut stream: std::net::TcpStream, response: &str) -> Vec<u8> {
            use std::io::{BufRead, BufReader, Write};
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                req.extend_from_slice(line.as_bytes());
                if line == "\r\n" {
                    break;
                }
            }
            let content_length = req
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let line = std::str::from_utf8(line).ok()?;
                    let (name, value) = line.trim_end_matches('\r').split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if content_length > 0 {
                use std::io::Read;
                let mut body_buf = vec![0u8; content_length];
                reader.read_exact(&mut body_buf).ok();
                req.extend_from_slice(&body_buf);
            }

            if !response.is_empty() {
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
            req
        }

        pub(crate) fn base(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        pub(crate) fn request(self) -> Vec<u8> {
            self.requests().remove(0)
        }

        pub(crate) fn requests(mut self) -> Vec<Vec<u8>> {
            self.thread.take().unwrap().join().unwrap()
        }
    }

    const TEST_UUID: &str = "fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537";
    const TEST_REPO_UUID: &str = "00000000-0000-0000-0000-000000000002";

    /// A `GraphDocumentResponse` body for mock-server responses. Progenitor
    /// strictly validates response shapes against the OpenAPI schema, so the
    /// mock has to return every required field even though the CLI only reads
    /// a few. A bare-minimum toolpath document parses cleanly as
    /// `ToolpathDocument` (`{graph, paths}`).
    pub(crate) fn graph_document_json() -> String {
        format!(
            r#"{{
                "id": "{TEST_UUID}",
                "repo_id": "{TEST_REPO_UUID}",
                "toolpath_id": "tp-1",
                "document": {{"graph": {{"id":"g"}}, "paths": []}},
                "path_count": 0,
                "url": "https://pathbase.dev/u/alex/pathstash/graphs/{TEST_UUID}",
                "visibility": "unlisted",
                "mutability": "mutable",
                "created_at": "2024-01-01T00:00:00Z",
                "updated_at": "2024-01-01T00:00:00Z"
            }}"#
        )
    }

    /// A `GraphCreatedResponse` body: [`graph_document_json`] plus the
    /// stored paths, `(path.id, server_id)` each.
    pub(crate) fn graph_created_json(paths: &[(&str, &str)]) -> String {
        let mut body: serde_json::Value = serde_json::from_str(&graph_document_json()).unwrap();
        body["document"] = serde_json::json!({});
        body["path_count"] = serde_json::json!(paths.len());
        body["paths"] = paths
            .iter()
            .map(|(id, server_id)| serde_json::json!({"id": id, "server_id": server_id}))
            .collect();
        body.to_string()
    }

    #[test]
    fn remote_path_url_encodes_owner_and_repo_under_the_server() {
        let graph_id: uuid::Uuid = TEST_UUID.parse().unwrap();
        let path_id: uuid::Uuid = PATH_ID.parse().unwrap();
        assert_eq!(
            remote_path_url("https://pathbase.dev/", "a b", "r/s", &graph_id, &path_id),
            format!(
                "https://pathbase.dev/api/v1/u/a%20b/repos/r%2Fs/graphs/{TEST_UUID}/paths/{PATH_ID}"
            )
        );
        assert_eq!(
            remote_path_url(
                "http://127.0.0.1:8080",
                "me",
                "pathstash",
                &graph_id,
                &path_id
            ),
            format!(
                "http://127.0.0.1:8080/api/v1/u/me/repos/pathstash/graphs/{TEST_UUID}/paths/{PATH_ID}"
            )
        );
    }

    /// The same path reached through differently typed parts gets one
    /// key: the server's case and trailing slash, an already-encoded
    /// owner or repo, and the ids' case all normalise away.
    #[test]
    fn remote_path_url_is_one_spelling_per_path() {
        let graph_id: uuid::Uuid = TEST_UUID.parse().unwrap();
        let path_id: uuid::Uuid = PATH_ID.parse().unwrap();
        let key = remote_path_url("https://pathbase.dev", "a b", "r/s", &graph_id, &path_id);
        assert_eq!(
            remote_path_url(
                "HTTPS://Pathbase.DEV/",
                "a%20b",
                "r%2Fs",
                &TEST_UUID.to_uppercase().parse().unwrap(),
                &PATH_ID.to_uppercase().parse().unwrap()
            ),
            key
        );
        assert_eq!(
            remote_path_url("https://pathbase.dev//", "a b", "r/s", &graph_id, &path_id),
            key
        );
        // A path under the host is the server's, not the key's, and keeps its case.
        assert_eq!(
            remote_path_url("HTTP://Host:8080/Base/", "me", "r", &graph_id, &path_id),
            format!("http://host:8080/Base/api/v1/u/me/repos/r/graphs/{TEST_UUID}/paths/{PATH_ID}")
        );
    }

    #[test]
    fn graphs_post_returns_the_stored_paths() {
        let server = MockServer::start(
            "HTTP/1.1 201 Created",
            Box::leak(graph_created_json(&[("p1", PATH_ID)]).into_boxed_str()),
        );
        let created = graphs_post(
            &server.base(),
            "tok",
            "alex",
            "pathstash",
            None,
            r#"{"graph":{"id":"g"},"paths":[]}"#,
            false,
        )
        .unwrap();
        assert_eq!(created.paths.len(), 1);
        assert_eq!(created.paths[0].id, "p1");
        assert_eq!(created.paths[0].server_id.to_string(), PATH_ID);
    }

    #[test]
    fn graphs_post_accepts_a_response_without_paths() {
        let server = MockServer::start(
            "HTTP/1.1 201 Created",
            Box::leak(graph_document_json().into_boxed_str()),
        );
        let created = graphs_post(
            &server.base(),
            "tok",
            "alex",
            "pathstash",
            None,
            r#"{"graph":{"id":"g"},"paths":[]}"#,
            false,
        )
        .unwrap();
        assert!(created.paths.is_empty());
    }

    #[test]
    fn graphs_post_wraps_document_with_name_and_visibility() {
        let server = MockServer::start(
            "HTTP/1.1 201 Created",
            Box::leak(graph_document_json().into_boxed_str()),
        );
        let created = graphs_post(
            &server.base(),
            "tok",
            "alex",
            "pathstash",
            Some("my-graph"),
            r#"{"graph":{"id":"g"},"paths":[]}"#,
            false,
        )
        .unwrap();
        assert_eq!(created.id.to_string(), TEST_UUID);
        assert_eq!(
            created.visibility,
            pathbase_client::types::Visibility::Unlisted
        );

        let req = String::from_utf8(server.request()).unwrap();
        assert!(
            req.starts_with("POST /api/v1/u/alex/repos/pathstash/graphs "),
            "got: {req}"
        );
        assert!(
            req.to_lowercase().contains("authorization: bearer tok"),
            "got: {req}"
        );
        assert!(req.contains(r#""name":"my-graph""#), "got: {req}");
        assert!(req.contains(r#""visibility":"unlisted""#), "got: {req}");
        assert!(
            req.contains(r#""document":{"graph":{"id":"g"},"paths":[]}"#),
            "got: {req}"
        );
    }

    #[test]
    fn graphs_post_401_surfaces_relogin_message() {
        let server = MockServer::start(
            "HTTP/1.1 401 Unauthorized",
            r#"{"code":"unauthorized","error":"bad"}"#,
        );
        let base = server.base();
        let err = graphs_post(
            &base,
            "tok",
            "alex",
            "pathstash",
            None,
            r#"{"graph":{"id":"g"},"paths":[]}"#,
            false,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&base), "expected base URL in error: {msg}");
        assert!(
            msg.contains("path auth login --url"),
            "expected re-auth hint: {msg}"
        );
        assert!(msg.contains("--anon"), "expected --anon hint: {msg}");
    }

    #[test]
    fn graphs_post_5xx_includes_server_message() {
        let server = MockServer::start(
            "HTTP/1.1 500 Internal Server Error",
            r#"{"error":"database is on fire"}"#,
        );
        let err = graphs_post(
            &server.base(),
            "tok",
            "alex",
            "pathstash",
            None,
            r#"{"graph":{"id":"g"},"paths":[]}"#,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("database is on fire"), "{err}");
    }

    /// Anon upload returns a `GraphDocumentResponse` whose `url` field
    /// is the canonical share link. We expose that field to callers.
    #[test]
    fn anon_graphs_post_wraps_document_and_omits_auth() {
        let server = MockServer::start(
            "HTTP/1.1 201 Created",
            Box::leak(graph_document_json().into_boxed_str()),
        );
        let resp = anon_graphs_post(&server.base(), r#"{"graph":{"id":"g"},"paths":[]}"#).unwrap();
        assert_eq!(resp.id.to_string(), TEST_UUID);
        assert!(resp.url.ends_with(TEST_UUID));

        let req = String::from_utf8(server.request()).unwrap();
        assert!(
            req.starts_with("POST /api/v1/u/anon/repos/pathstash/graphs "),
            "got: {req}"
        );
        assert!(
            !req.to_lowercase().contains("authorization:"),
            "anon must not send auth header: {req}"
        );
        assert!(
            req.contains(r#""document":{"graph":{"id":"g"},"paths":[]}"#),
            "got: {req}"
        );
    }

    #[test]
    fn anon_graphs_post_413_advises_login() {
        let server = MockServer::start(
            "HTTP/1.1 413 Payload Too Large",
            r#"{"code":"bad_request","error":"body too large"}"#,
        );
        let err =
            anon_graphs_post(&server.base(), r#"{"graph":{"id":"g"},"paths":[]}"#).unwrap_err();
        assert!(err.to_string().contains("size cap"), "{err}");
        assert!(err.to_string().contains("path auth login"), "{err}");
    }

    #[test]
    fn repos_post_treats_409_as_success() {
        let server = MockServer::start(
            "HTTP/1.1 409 Conflict",
            r#"{"code":"conflict","error":"already exists"}"#,
        );
        repos_post(&server.base(), "tok", "alex", "pathstash").unwrap();
    }

    /// Download decodes through `serde_json::Map` and re-serializes, so
    /// keys may be reordered relative to the server's bytes. The
    /// downstream cache writer (`write_cached`) round-trips through
    /// `Graph` and writes pretty-printed JSON anyway, so the only
    /// invariant we care about is "the JSON parses to the same value".
    #[test]
    fn graphs_download_returns_body_as_json() {
        let body = r#"{"graph":{"id":"g"},"paths":[{"path":{"id":"p1","head":"s1"},"steps":[]}]}"#;
        let server = MockServer::start("HTTP/1.1 200 OK", body);
        let got =
            graphs_download(&server.base(), Some("tok"), "alex", "pathstash", TEST_UUID).unwrap();
        let got_v: serde_json::Value = serde_json::from_str(&got).unwrap();
        let want_v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            got_v, want_v,
            "downloaded body should parse to the same value"
        );

        let req = String::from_utf8(server.request()).unwrap();
        let expected_path =
            format!("GET /api/v1/u/alex/repos/pathstash/graphs/{TEST_UUID}/download ");
        assert!(req.starts_with(&expected_path), "got: {req}");
        assert!(
            req.to_lowercase().contains("authorization: bearer tok"),
            "got: {req}"
        );
    }

    #[test]
    fn graphs_download_404_says_not_found() {
        let server = MockServer::start(
            "HTTP/1.1 404 Not Found",
            r#"{"code":"not_found","error":"graph not found"}"#,
        );
        let err = graphs_download(&server.base(), Some("tok"), "alex", "pathstash", TEST_UUID)
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn graphs_download_rejects_non_uuid_id() {
        // Don't even make the network call when the id obviously can't
        // be a graph id under the 1.1+ wire scheme.
        let err = graphs_download(
            "http://127.0.0.1:1",
            Some("tok"),
            "alex",
            "pathstash",
            "my-old-slug",
        )
        .unwrap_err();
        assert!(err.to_string().contains("not a valid graph UUID"), "{err}");
    }

    // ── preflight_auth ────────────────────────────────────────────────
    //
    // The preflight is the gate that decides authed-vs-anon BEFORE the
    // share picker runs, so a credential rejection shouldn't make the
    // user pick a session and *then* fail. These tests use
    // TOOLPATH_CONFIG_DIR + a tempdir-credentials file to drive the
    // logged-in path through the same MockServer used elsewhere.

    pub(crate) fn write_credentials(dir: &std::path::Path, url: &str) {
        let creds = StoredSession {
            url: url.to_string(),
            token: "tok".into(),
            user: User {
                id: "u1".into(),
                username: "alice".into(),
                email: None,
                display_name: None,
            },
        };
        store_session(&dir.join(crate::config::CREDENTIALS_FILE_NAME), &creds).unwrap();
    }

    pub(crate) fn me_response_body(username: &str) -> String {
        // The generated User type requires id (uuid), username, created_at,
        // updated_at. Mock the bare minimum that parses cleanly.
        format!(
            r#"{{"id":"00000000-0000-0000-0000-000000000001","username":"{username}","created_at":"2024-01-01T00:00:00Z","updated_at":"2024-01-01T00:00:00Z"}}"#
        )
    }

    /// Cleared TOOLPATH_CONFIG_DIR + no `--anon` + no auth-requiring flags
    /// → preflight returns Anon with the "not logged in" notice.
    #[test]
    fn preflight_anon_when_logged_out_and_no_auth_flags() {
        let cfg = tempfile::tempdir().unwrap();
        let _g = EnvGuard::set("TOOLPATH_CONFIG_DIR", cfg.path().to_str().unwrap());
        let mode = preflight_auth("https://pathbase.dev", false, None).unwrap();
        assert!(matches!(mode, AuthMode::Anon));
    }

    /// Stored credentials AND host matches AND api_me succeeds → Authed.
    #[test]
    fn preflight_authed_when_credentials_validate() {
        let server = MockServer::start(
            "HTTP/1.1 200 OK",
            Box::leak(me_response_body("alice").into_boxed_str()),
        );
        let cfg = tempfile::tempdir().unwrap();
        let _g = EnvGuard::set("TOOLPATH_CONFIG_DIR", cfg.path().to_str().unwrap());
        write_credentials(cfg.path(), &server.base());
        let base = server.base();
        let mode = preflight_auth(&base, false, None).unwrap();
        match mode {
            AuthMode::Authed { username, .. } => assert_eq!(username, "alice"),
            AuthMode::Anon => panic!("expected Authed, got Anon"),
        }
    }

    /// Stored credentials but api_me rejects with 401 + no auth-requiring
    /// flags → fall back to Anon (don't error).
    #[test]
    fn preflight_falls_back_to_anon_on_401_without_auth_flags() {
        let server = MockServer::start("HTTP/1.1 401 Unauthorized", "{}");
        let cfg = tempfile::tempdir().unwrap();
        let _g = EnvGuard::set("TOOLPATH_CONFIG_DIR", cfg.path().to_str().unwrap());
        write_credentials(cfg.path(), &server.base());
        let base = server.base();
        let mode = preflight_auth(&base, false, None).unwrap();
        assert!(matches!(mode, AuthMode::Anon));
    }

    /// Stored credentials but api_me rejects + needs_auth=true → propagate
    /// the error so the user knows --repo/--public/--slug can't be honored.
    #[test]
    fn preflight_propagates_401_when_auth_required() {
        let server = MockServer::start("HTTP/1.1 401 Unauthorized", "{}");
        let cfg = tempfile::tempdir().unwrap();
        let _g = EnvGuard::set("TOOLPATH_CONFIG_DIR", cfg.path().to_str().unwrap());
        write_credentials(cfg.path(), &server.base());
        let base = server.base();
        let err = preflight_auth(&base, false, Some("--repo")).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("--repo"), "expected mention of --repo: {msg}");
    }

    /// `--anon` short-circuits past every check.
    #[test]
    fn preflight_anon_flag_skips_credentials_check() {
        // Even with valid credentials in place, --anon returns Anon without
        // calling api_me (no MockServer needed — would 404).
        let cfg = tempfile::tempdir().unwrap();
        let _g = EnvGuard::set("TOOLPATH_CONFIG_DIR", cfg.path().to_str().unwrap());
        write_credentials(cfg.path(), "https://pathbase.dev");
        let mode = preflight_auth("https://pathbase.dev", true, None).unwrap();
        assert!(matches!(mode, AuthMode::Anon));
    }

    /// Test-helper guard for `std::env::set_var`. Process env is shared
    /// across all `cargo test` threads, so concurrent tests that mutate or
    /// read *any* env var would race — `std::env::set_var`/`var_os` are not
    /// thread-safe. `EnvGuard` serializes against every other env-touching
    /// test in the crate via the *shared* [`crate::config::TEST_ENV_LOCK`]
    /// (held for the guard's lifetime), not a private lock: these tests set
    /// `TOOLPATH_CONFIG_DIR`, which `cmd_resume`/`cmd_cache`/`cmd_export`
    /// also read/write under that same lock. A separate mutex here would
    /// only exclude EnvGuard users from each other while still racing those
    /// modules. Drop restores the prior value.
    struct EnvGuard {
        key: String,
        prior: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }
    impl EnvGuard {
        fn set(key: &str, val: &str) -> Self {
            // PoisonError on a previously-panicked test still gives us a
            // valid lock — recover the inner guard and proceed.
            let lock = crate::config::TEST_ENV_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prior = std::env::var_os(key);
            // SAFETY: TEST_ENV_LOCK serializes this against every other
            // env-touching test in the crate, so no concurrent
            // set_var/var_os on the shared environ can occur.
            unsafe {
                std::env::set_var(key, val);
            }
            Self {
                key: key.to_string(),
                prior,
                _lock: lock,
            }
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.prior {
                    Some(v) => std::env::set_var(&self.key, v),
                    None => std::env::remove_var(&self.key),
                }
            }
        }
    }
    // ── Streamed upload ──────────────────────────────────────────────

    fn signature(sig: &str) -> toolpath::v1::Signature {
        toolpath::v1::Signature {
            signer: "human:alex".to_string(),
            key: "key-1".to_string(),
            scope: "author".to_string(),
            sig: sig.to_string(),
            timestamp: None,
        }
    }

    /// A linear path `s0 → s1 → …` whose step lines are roughly
    /// `step_bytes` long. `s1` carries two signatures and the path one.
    fn stream_path(steps: usize, step_bytes: usize) -> toolpath::v1::Path {
        use toolpath::v1::{Path, PathIdentity, PathMeta, Step, StepMeta};
        let steps: Vec<Step> = (0..steps)
            .map(|i| {
                let mut step = Step::new(format!("s{i}"), "human:alex", "2024-01-01T00:00:00Z")
                    .with_raw_change("src/main.rs", "x".repeat(step_bytes));
                if i > 0 {
                    step = step.with_parent(format!("s{}", i - 1));
                }
                if i == 1 {
                    step.meta = Some(StepMeta {
                        signatures: vec![signature("step-a"), signature("step-b")],
                        ..Default::default()
                    });
                }
                step
            })
            .collect();
        Path {
            path: PathIdentity {
                id: "p".to_string(),
                base: None,
                head: steps.last().unwrap().step.id.clone(),
                graph_ref: None,
                parent: None,
            },
            steps,
            meta: Some(PathMeta {
                title: Some("streamed".to_string()),
                signatures: vec![signature("path-a")],
                ..Default::default()
            }),
        }
    }

    fn pack(path: &toolpath::v1::Path, budget: usize) -> Vec<Batch> {
        let ids: Vec<&str> = path.steps.iter().map(|s| s.step.id.as_str()).collect();
        pack_batches(&path.to_jsonl_string().unwrap(), &ids, budget)
    }

    fn step_lines(batch: &Batch) -> usize {
        batch
            .body
            .lines()
            .filter(|l| l.starts_with(r#"{"Step":"#))
            .count()
    }

    #[test]
    fn pack_batches_concatenation_is_the_writer_output() {
        let path = stream_path(12, 200);
        let batches = pack(&path, 1000);
        assert!(batches.len() > 3, "got {} batches", batches.len());
        for b in &batches {
            assert!(b.body.len() <= 1000, "batch is {} bytes", b.body.len());
            assert!(b.body.ends_with('\n'));
        }

        let all: String = batches.iter().map(|b| b.body.as_str()).collect();
        assert_eq!(all, path.to_jsonl_string().unwrap());
    }

    #[test]
    fn pack_batches_sends_an_oversized_step_alone() {
        let mut path = stream_path(6, 200);
        path.steps[3] = toolpath::v1::Step::new("s3", "human:alex", "2024-01-01T00:00:00Z")
            .with_parent("s2")
            .with_raw_change("src/main.rs", "y".repeat(5000));
        let batches = pack(&path, 1000);

        let big = batches
            .iter()
            .find(|b| b.body.contains(r#""id":"s3""#))
            .unwrap();
        assert_eq!(step_lines(big), 1);
        assert!(big.body.len() > 1000);
        let (id, len) = big.largest_step.clone().unwrap();
        assert_eq!(id, "s3");
        assert_eq!(len, big.body.lines().next().unwrap().len() + 1);
        assert_eq!(big.body.lines().count(), 1);

        let all: String = batches.iter().map(|b| b.body.as_str()).collect();
        let read = toolpath::v1::Path::from_jsonl_str(&all).unwrap();
        assert_eq!(read.steps.len(), 6);
    }

    #[test]
    fn pack_batches_keeps_signatures_with_their_step() {
        let path = stream_path(4, 200);
        let line_len = |needle: &str| {
            let jsonl = path.to_jsonl_string().unwrap();
            jsonl.lines().find(|l| l.contains(needle)).unwrap().len() + 1
        };
        // Room for s1's step line and one signature, but not both signatures.
        let budget = line_len(r#""id":"s1""#) + line_len("step-a") + 10;
        let batches = pack(&path, budget);

        let with_s1 = batches
            .iter()
            .find(|b| b.body.contains(r#""id":"s1""#))
            .unwrap();
        assert!(with_s1.body.contains("step-a"));
        assert!(with_s1.body.contains("step-b"));
        assert_eq!(step_lines(with_s1), 1);
    }

    #[test]
    fn pack_batches_keeps_path_open_with_the_first_step() {
        let path = stream_path(3, 200);
        let batches = pack(&path, 50);
        assert!(batches[0].body.starts_with(r#"{"PathOpen":"#));
        assert_eq!(step_lines(&batches[0]), 1);
    }

    #[test]
    fn parents_first_order_leaves_ordered_steps_alone() {
        let path = stream_path(5, 10);
        assert!(parents_first_order(&path.steps).is_none());

        let external = vec![
            toolpath::v1::Step::new("a", "human:alex", "2024-01-01T00:00:00Z")
                .with_parent("not-in-this-path"),
        ];
        assert!(parents_first_order(&external).is_none());
    }

    #[test]
    fn parents_first_order_moves_only_what_it_must() {
        let step = |id: &str, parent: Option<&str>| {
            let s = toolpath::v1::Step::new(id, "human:alex", "2024-01-01T00:00:00Z");
            match parent {
                Some(p) => s.with_parent(p),
                None => s,
            }
        };
        let steps = vec![
            step("a", None),
            step("c", Some("b")),
            step("b", Some("a")),
            step("d", Some("a")),
        ];
        let order = parents_first_order(&steps).unwrap();
        let ids: Vec<&str> = order.iter().map(|&i| steps[i].step.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c", "d"]);
    }

    fn request_line(req: &[u8]) -> String {
        let text = String::from_utf8_lossy(req);
        text.lines().next().unwrap_or_default().to_string()
    }

    fn request_body(req: &[u8]) -> String {
        let text = String::from_utf8_lossy(req);
        text.split_once("\r\n\r\n").unwrap().1.to_string()
    }

    const PATH_ID: &str = "11111111-1111-1111-1111-111111111111";
    const GRAPH_ROUTE: &str =
        "/api/v1/u/alex/repos/pathstash/graphs/fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537";

    /// The server's answer to a path's first batch: the steps it newly
    /// stored (none for a replayed body) and the head, `null` until the
    /// batch with the `Head` line.
    pub(crate) fn path_opened(inserted: usize, head: Option<&str>) -> String {
        serde_json::json!({"path_id": PATH_ID, "inserted": inserted, "head": head}).to_string()
    }

    pub(crate) fn steps_appended(inserted: usize, head: Option<&str>) -> String {
        serde_json::json!({"inserted": inserted, "head": head}).to_string()
    }

    fn post_streamed(
        server: &MockServer,
        path: &toolpath::v1::Path,
        budget: usize,
    ) -> Result<CreatedGraph> {
        let doc = toolpath::v1::Graph::from_path(path.clone());
        graphs_post_streamed(
            &server.base(),
            "tok",
            "alex",
            "pathstash",
            Some("big"),
            &doc,
            false,
            budget,
        )
    }

    #[test]
    fn graphs_post_streamed_returns_the_opened_paths() {
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("HTTP/1.1 201 Created", path_opened(1, Some("step-001"))),
        ]);
        let path = crate::projection::test_support::make_convo_path("claude-code://s");
        let created = post_streamed(&server, &path, BATCH_BUDGET).unwrap();
        assert_eq!(created.paths.len(), 1);
        assert_eq!(created.paths[0].id, path.path.id);
        assert_eq!(created.paths[0].server_id.to_string(), PATH_ID);
    }

    #[test]
    fn graphs_post_streamed_sends_graph_then_batches() {
        let path = stream_path(8, 200);
        let batches = pack(&path, 1000);
        assert!(batches.len() >= 3);

        let last = batches.len() - 1;
        let mut responses = vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            (
                "HTTP/1.1 201 Created",
                path_opened(step_lines(&batches[0]), None),
            ),
        ];
        responses.extend(batches[1..].iter().enumerate().map(|(i, b)| {
            let head = (i + 1 == last).then_some("s7");
            ("HTTP/1.1 200 OK", steps_appended(step_lines(b), head))
        }));
        let server = MockServer::start_sequence(responses);

        let created = post_streamed(&server, &path, 1000).unwrap();
        assert_eq!(created.id.to_string(), TEST_UUID);

        let reqs = server.requests();
        assert_eq!(reqs.len(), batches.len() + 1);

        assert_eq!(
            request_line(&reqs[0]),
            "POST /api/v1/u/alex/repos/pathstash/graphs HTTP/1.1"
        );
        let create: serde_json::Value = serde_json::from_str(&request_body(&reqs[0])).unwrap();
        assert_eq!(create["name"], "big");
        assert_eq!(create["visibility"], "unlisted");
        assert_eq!(create["document"]["paths"], serde_json::json!([]));
        assert_eq!(create["document"]["graph"]["id"], "p");

        assert_eq!(
            request_line(&reqs[1]),
            format!("POST {GRAPH_ROUTE}/paths HTTP/1.1")
        );
        for (req, batch) in reqs[1..].iter().zip(&batches) {
            let head = String::from_utf8_lossy(req).to_lowercase();
            assert!(
                head.contains("content-type: application/x-ndjson"),
                "{head}"
            );
            assert!(head.contains("authorization: bearer tok"), "{head}");
            assert_eq!(request_body(req), batch.body);
        }
        for req in &reqs[2..] {
            assert_eq!(
                request_line(req),
                format!(
                    "POST {GRAPH_ROUTE}/paths/11111111-1111-1111-1111-111111111111/steps HTTP/1.1"
                )
            );
        }
    }

    #[test]
    fn graphs_post_streamed_reorders_children_sent_before_parents() {
        let mut path = stream_path(3, 50);
        path.steps.swap(1, 2);
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("HTTP/1.1 201 Created", path_opened(3, Some("s2"))),
        ]);
        post_streamed(&server, &path, BATCH_BUDGET).unwrap();

        let body = request_body(&server.requests()[1]);
        let s1 = body.find(r#""id":"s1""#).unwrap();
        let s2 = body.find(r#""id":"s2""#).unwrap();
        assert!(s1 < s2, "{body}");
    }

    #[test]
    fn graphs_post_streamed_retries_dropped_response_and_5xx() {
        let path = stream_path(2, 50);
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("", String::new()),
            (
                "HTTP/1.1 503 Service Unavailable",
                r#"{"error":"busy"}"#.into(),
            ),
            ("HTTP/1.1 200 OK", path_opened(0, Some("s1"))),
        ]);
        post_streamed(&server, &path, BATCH_BUDGET).unwrap();

        let reqs = server.requests();
        assert_eq!(reqs.len(), 4);
        for req in &reqs[1..] {
            assert_eq!(
                request_line(req),
                format!("POST {GRAPH_ROUTE}/paths HTTP/1.1")
            );
            assert_eq!(request_body(req), request_body(&reqs[1]));
        }
    }

    #[test]
    fn graphs_post_streamed_retries_a_response_cut_before_its_body() {
        let path = stream_path(2, 50);
        let headers_only =
            MockServer::response("HTTP/1.1 201 Created", &path_opened(2, Some("s1")))
                .split_once("\r\n\r\n")
                .map(|(head, _)| format!("{head}\r\n\r\n"))
                .unwrap();
        let server = MockServer::start_raw(vec![
            MockServer::response("HTTP/1.1 201 Created", &graph_document_json()),
            headers_only,
            MockServer::response("HTTP/1.1 201 Created", &path_opened(0, Some("s1"))),
        ]);
        post_streamed(&server, &path, BATCH_BUDGET).unwrap();

        let reqs = server.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(request_body(&reqs[2]), request_body(&reqs[1]));
    }

    #[test]
    fn graphs_post_streamed_gives_up_after_three_retries_and_deletes() {
        let path = stream_path(2, 50);
        let busy = || {
            (
                "HTTP/1.1 503 Service Unavailable",
                r#"{"error":"busy"}"#.to_string(),
            )
        };
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            busy(),
            busy(),
            busy(),
            busy(),
            ("HTTP/1.1 204 No Content", String::new()),
        ]);
        let err = post_streamed(&server, &path, BATCH_BUDGET).unwrap_err();
        assert!(err.to_string().contains("HTTP 503: busy"), "{err}");

        let reqs = server.requests();
        assert_eq!(
            request_line(&reqs[5]),
            format!("DELETE {GRAPH_ROUTE} HTTP/1.1")
        );
    }

    #[test]
    fn graphs_post_streamed_deletes_graph_after_a_400() {
        let path = stream_path(8, 200);
        let opened = path_opened(step_lines(&pack(&path, 1000)[0]), None);
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("HTTP/1.1 201 Created", opened),
            (
                "HTTP/1.1 400 Bad Request",
                r#"{"code":"bad_request","error":"line 2: malformed Step"}"#.into(),
            ),
            ("HTTP/1.1 204 No Content", String::new()),
        ]);
        let err = post_streamed(&server, &path, 1000).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("alex/pathstash"), "{msg}");
        assert!(msg.contains("HTTP 400: line 2: malformed Step"), "{msg}");

        let reqs = server.requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(
            request_line(&reqs[3]),
            format!("DELETE {GRAPH_ROUTE} HTTP/1.1")
        );
        assert!(
            String::from_utf8_lossy(&reqs[3])
                .to_lowercase()
                .contains("authorization: bearer tok")
        );
    }

    #[test]
    fn graphs_post_streamed_413_names_the_batch_and_its_largest_step() {
        let mut path = stream_path(3, 50);
        path.steps[2] = toolpath::v1::Step::new("s2", "human:alex", "2024-01-01T00:00:00Z")
            .with_parent("s1")
            .with_raw_change("src/main.rs", "y".repeat(5000));
        let batches = pack(&path, BATCH_BUDGET);
        assert_eq!(batches.len(), 1);
        let body_len = batches[0].body.len();
        let (_, step_len) = batches[0].largest_step.clone().unwrap();
        assert!(step_len * 2 > body_len);

        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("HTTP/1.1 413 Payload Too Large", String::new()),
            ("HTTP/1.1 204 No Content", String::new()),
        ]);
        let err = post_streamed(&server, &path, BATCH_BUDGET).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("HTTP 413"), "{msg}");
        assert!(
            msg.contains(&format!(
                "batch 1 of path p is {body_len} bytes (largest step s2: {step_len} bytes)"
            )),
            "{msg}"
        );
        assert!(msg.contains("step s2 itself is too large"), "{msg}");
        assert_eq!(server.requests().len(), 3);
    }

    #[test]
    fn graphs_post_streamed_413_on_a_normal_batch_does_not_blame_the_step() {
        let path = stream_path(12, 50);
        let batches = pack(&path, 1000);
        let body_len = batches[1].body.len();
        let (step_id, step_len) = batches[1].largest_step.clone().unwrap();
        assert!(step_len * 2 < body_len);

        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            (
                "HTTP/1.1 201 Created",
                path_opened(step_lines(&batches[0]), None),
            ),
            ("HTTP/1.1 413 Payload Too Large", String::new()),
            ("HTTP/1.1 204 No Content", String::new()),
        ]);
        let err = post_streamed(&server, &path, 1000).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&format!(
                "batch 2 of path p is {body_len} bytes (largest step {step_id}: {step_len} bytes); \
                 the server refused it as too large"
            )),
            "{msg}"
        );
        assert!(!msg.contains("itself is too large"), "{msg}");
        assert_eq!(server.requests().len(), 4);
    }

    #[test]
    fn graphs_post_streamed_falls_back_when_the_open_route_is_missing() {
        let path = stream_path(8, 200);
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("HTTP/1.1 405 Method Not Allowed", String::new()),
            ("HTTP/1.1 204 No Content", String::new()),
            ("HTTP/1.1 201 Created", graph_document_json()),
        ]);
        let created = post_streamed(&server, &path, 1000).unwrap();
        assert_eq!(created.id.to_string(), TEST_UUID);

        let reqs = server.requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(
            request_line(&reqs[2]),
            format!("DELETE {GRAPH_ROUTE} HTTP/1.1")
        );
        assert_eq!(
            request_line(&reqs[3]),
            "POST /api/v1/u/alex/repos/pathstash/graphs HTTP/1.1"
        );
        let full: serde_json::Value = serde_json::from_str(&request_body(&reqs[3])).unwrap();
        assert_eq!(full["name"], "big");
        assert_eq!(
            full["document"],
            serde_json::to_value(toolpath::v1::Graph::from_path(path)).unwrap()
        );
    }

    #[test]
    fn graphs_post_streamed_falls_back_on_a_server_without_mutability() {
        let path = stream_path(8, 200);
        let older = graph_document_json().replace(r#""mutability": "mutable","#, "");
        assert!(!older.contains("mutability"));
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", older.clone()),
            ("HTTP/1.1 404 Not Found", String::new()),
            ("HTTP/1.1 204 No Content", String::new()),
            ("HTTP/1.1 201 Created", older),
        ]);
        let created = post_streamed(&server, &path, 1000).unwrap();
        assert_eq!(created.id.to_string(), TEST_UUID);
        let reqs = server.requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(
            request_line(&reqs[3]),
            "POST /api/v1/u/alex/repos/pathstash/graphs HTTP/1.1"
        );
    }

    #[test]
    fn graphs_post_streamed_does_not_fall_back_on_a_400_from_open() {
        let path = stream_path(8, 200);
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            (
                "HTTP/1.1 400 Bad Request",
                r#"{"code":"bad_request","error":"line 1: not a PathOpen"}"#.into(),
            ),
            ("HTTP/1.1 204 No Content", String::new()),
        ]);
        let err = post_streamed(&server, &path, 1000).unwrap_err();
        assert!(err.to_string().contains("line 1: not a PathOpen"), "{err}");

        let reqs = server.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(
            request_line(&reqs[2]),
            format!("DELETE {GRAPH_ROUTE} HTTP/1.1")
        );
    }

    #[test]
    fn graphs_post_streamed_does_not_fall_back_on_a_404_from_a_later_batch() {
        let path = stream_path(8, 200);
        let opened = path_opened(step_lines(&pack(&path, 1000)[0]), None);
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("HTTP/1.1 201 Created", opened),
            (
                "HTTP/1.1 404 Not Found",
                r#"{"code":"not_found","error":"no such path"}"#.into(),
            ),
            ("HTTP/1.1 204 No Content", String::new()),
        ]);
        let err = post_streamed(&server, &path, 1000).unwrap_err();
        assert!(err.to_string().contains("HTTP 404: no such path"), "{err}");
        assert_eq!(server.requests().len(), 4);
    }

    #[test]
    fn graphs_post_streamed_percent_encodes_owner_and_repo() {
        let path = stream_path(2, 50);
        let server = MockServer::start_sequence(vec![
            ("HTTP/1.1 201 Created", graph_document_json()),
            ("HTTP/1.1 201 Created", path_opened(2, Some("s1"))),
        ]);
        let doc = toolpath::v1::Graph::from_path(path);
        graphs_post_streamed(
            &server.base(),
            "tok",
            "al ex",
            "path/stash",
            None,
            &doc,
            false,
            BATCH_BUDGET,
        )
        .unwrap();
        assert_eq!(
            request_line(&server.requests()[1]),
            format!("POST /api/v1/u/al%20ex/repos/path%2Fstash/graphs/{TEST_UUID}/paths HTTP/1.1")
        );
    }

    // ── Append ───────────────────────────────────────────────────────

    /// An append over budget goes as several requests to `…/steps`:
    /// actor definitions first, each step with its signatures, the
    /// `Head` last, no `PathOpen`, `PathClose` or path signature.
    #[test]
    fn append_steps_batches_the_tail_and_ends_with_head() {
        use crate::fake_pathbase::FakePathbase;
        let fake = FakePathbase::start();
        let mut path = stream_path(8, 200);
        let mut actors = std::collections::HashMap::new();
        actors.insert("human:alex".to_string(), Default::default());
        path.meta.as_mut().unwrap().actors = Some(actors);
        let mut first = path.clone();
        first.steps.truncate(1);
        first.path.head = "s0".into();
        let doc = toolpath::v1::Graph::from_path(first);
        let created = create_graph(
            &fake.base(),
            "tok",
            "alex",
            "x",
            None,
            &doc,
            &doc.to_json().unwrap(),
            false,
        )
        .unwrap();
        let url = remote_path_url(
            &fake.base(),
            "alex",
            "x",
            &created.id,
            &created.paths[0].server_id,
        );
        fake.clear_log();

        let tail = path.steps[1..8].to_vec();
        append_steps(&fake.base(), "tok", &url, &path, tail, "s7", 1000).unwrap();
        let writes = fake.writes();
        assert!(writes.len() >= 3, "{} requests", writes.len());
        assert!(
            writes
                .iter()
                .all(|w| w.target == format!("{}/steps", &url[url.find("/api").unwrap()..]))
        );
        let sent: Vec<String> = writes.iter().flat_map(|w| w.step_ids()).collect();
        assert_eq!(sent, (1..8).map(|i| format!("s{i}")).collect::<Vec<_>>());
        assert!(
            writes[0].body.starts_with(r#"{"ActorDef":"#),
            "{}",
            writes[0].body
        );
        for (i, w) in writes.iter().enumerate() {
            assert!(!w.body.contains("PathOpen") && !w.body.contains("PathClose"));
            assert!(!w.body.contains(r#""target":"path""#));
            let heads = if i + 1 == writes.len() {
                vec!["s7".to_string()]
            } else {
                vec![]
            };
            assert_eq!(w.heads(), heads);
        }
        assert!(
            writes
                .iter()
                .any(|w| w.body.contains(r#""target":"step:s1""#))
        );
        let stored = fake.path_at(&url).unwrap();
        assert_eq!(stored.step_ids().len(), 8);
        assert_eq!(stored.head.as_deref(), Some("s7"));
    }

    #[test]
    fn append_errors_are_classified_by_status_and_code() {
        let status = |status: u16, code: Option<&str>| BatchFailure::Status {
            status,
            code: code.map(String::from),
            message: "m".into(),
        };
        let b = "https://h";
        let classify = |f| AppendError::from_failure(b, "the step-ids route", f);
        assert!(matches!(
            classify(status(409, Some("write_to_frozen"))),
            AppendError::Frozen
        ));
        assert!(matches!(
            classify(status(404, Some("not_found"))),
            AppendError::Gone
        ));
        assert!(matches!(
            classify(status(400, Some("invalid_document"))),
            AppendError::InvalidDocument(m) if m == "m"
        ));
        assert!(matches!(
            classify(status(400, Some("inherited_step_redefined"))),
            AppendError::InheritedStepRedefined(m) if m == "m"
        ));
        assert!(matches!(
            classify(status(400, Some("bad_request"))),
            AppendError::Other(_)
        ));
        assert!(matches!(
            classify(status(409, Some("conflict"))),
            AppendError::Other(_)
        ));
        // A code newer than this build: the server's message, never an
        // unsupported server, and a 404 is not a deleted graph.
        for status_code in [400, 404, 409] {
            let AppendError::Other(msg) = classify(status(status_code, Some("path_deleted")))
            else {
                panic!("an unknown code is reported as it came");
            };
            assert_eq!(
                msg,
                format!("the step-ids route: HTTP {status_code} (path_deleted): m")
            );
        }
        for unsupported in [status(404, None), BatchFailure::NotJson { status: 200 }] {
            let AppendError::Other(msg) = classify(unsupported) else {
                panic!("a route the server does not have is not a deleted graph");
            };
            assert!(
                msg.contains("does not support incremental sharing")
                    && msg.contains("the step-ids route"),
                "{msg}"
            );
        }
    }

    #[test]
    fn an_error_body_with_an_unknown_code_keeps_its_code_and_message() {
        let failure = decode_response::<serde_json::Value>(
            reqwest::StatusCode::NOT_FOUND,
            r#"{"code":"path_deleted","error":"the path was deleted"}"#,
        );
        let Err(BatchFailure::Status {
            status,
            code,
            message,
        }) = failure
        else {
            panic!("an error status");
        };
        assert_eq!(
            (status, code.as_deref(), message.as_str()),
            (404, Some("path_deleted"), "the path was deleted")
        );
    }

    #[test]
    fn a_page_where_the_api_should_answer_is_not_json() {
        let ok = reqwest::StatusCode::OK;
        let page = decode_response::<serde_json::Value>(ok, "<!doctype html><html></html>");
        assert!(matches!(page, Err(BatchFailure::NotJson { status: 200 })));
        #[derive(Debug, Deserialize)]
        struct Wanted {
            #[allow(dead_code)]
            step_ids: Vec<String>,
        }
        let wrong = decode_response::<Wanted>(ok, r#"{"other":1}"#);
        assert!(matches!(wrong, Err(BatchFailure::Other(_))));
    }
}
