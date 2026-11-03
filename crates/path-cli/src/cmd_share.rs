//! `path share` — interactive Pathbase upload across installed agent
//! harnesses. See `docs/superpowers/specs/2026-05-07-path-share-command-design.md`.

#![cfg(not(target_os = "emscripten"))]

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::Args;
use std::path::PathBuf;

use crate::artifact::ArtifactType;
use crate::harness::{
    Harness, HarnessBundle, is_not_found_claude, is_not_found_codex, is_not_found_copilot,
    is_not_found_cursor, is_not_found_gemini, is_not_found_opencode, is_not_found_pi,
};
use crate::remote::RepoSpec;

#[derive(Args, Debug)]
pub struct ShareArgs {
    /// Pathbase server URL (defaults to the stored session's server)
    #[arg(long)]
    pub url: Option<String>,

    /// Force the anonymous endpoint, ignoring any stored credentials
    #[arg(long, conflicts_with_all = ["repo", "public"])]
    pub anon: bool,

    /// Target a specific repo as `owner/name` instead of `<you>/pathstash`
    #[arg(long, value_parser = crate::remote::parse_repo_spec)]
    pub repo: Option<RepoSpec>,

    /// Human-readable display label for the uploaded graph
    /// (defaults to the toolpath document id). Free-form; not used
    /// in the URL — graphs are addressed by UUID server-side.
    #[arg(long, alias = "slug")]
    pub name: Option<String>,

    /// Mark the uploaded graph public (default: unlisted, addressable only by UUID)
    #[arg(long)]
    pub public: bool,

    /// Narrow the picker to one harness, or skip the picker entirely
    /// when used with --session.
    #[arg(long, value_enum)]
    pub harness: Option<Harness>,

    /// Skip the picker. Requires --harness; requires --project for
    /// claude/gemini/pi.
    #[arg(long, requires = "harness")]
    pub session: Option<String>,

    /// Override cwd-as-project. Filters the picker to sessions tied to
    /// this project across all harnesses.
    #[arg(long)]
    pub project: Option<PathBuf>,

    /// Skip writing the cache; derive in-memory only
    #[arg(long)]
    pub no_cache: bool,

    /// Seconds to allow the upload before giving up (default 300).
    ///
    /// A long session derives to several MB and goes up in one request, so
    /// the ceiling that suits every other call is the wrong one here. Sets
    /// `PATH_HTTP_TIMEOUT_SECS` for this invocation; export that directly for
    /// commands that have no flag, or for an agent that runs `share` for you.
    #[arg(long, value_name = "SECS")]
    pub timeout: Option<u64>,

    /// Share every session in scope instead of picking one: new ones are
    /// created, shared ones get the steps they gained since, unchanged
    /// ones are left alone. Requires login.
    #[arg(long, conflicts_with_all = ["session", "anon", "project", "name", "no_cache"])]
    pub all: bool,

    /// With --all: only sessions whose project directory is under this path
    #[arg(long, requires = "all", value_name = "DIR")]
    pub project_under: Option<PathBuf>,

    /// With --all: print what would be shared and stop
    #[arg(long, requires = "all")]
    pub dry_run: bool,

    /// With --all: skip the confirmation prompt
    #[arg(long, short = 'y', requires = "all")]
    pub yes: bool,
}

/// The flags that need an authenticated upload, for the preflight's
/// messages.
pub(crate) const AUTH_FLAGS: &str = "--repo / --public / --name";

/// One artifact surfaced by a provider — today always an agent session.
/// Rows feed both the unified `share` picker and `p cache sync`.
#[derive(Debug, Clone)]
pub(crate) struct ArtifactRow {
    pub(crate) artifact_type: ArtifactType,
    /// Project path for keyed providers; `None` for codex/opencode.
    pub(crate) path: Option<String>,
    /// Recorded cwd from the session (codex/opencode only).
    pub(crate) cwd: Option<String>,
    pub(crate) session_id: String,
    pub(crate) title: String,
    pub(crate) last_activity: Option<DateTime<Utc>>,
    /// Message count — populated only for harness artifact types
    /// (agent sessions); `None` for future non-session artifact kinds.
    pub(crate) message_count: Option<usize>,
    pub(crate) matches_cwd: bool,
}

/// Aggregate sessions across the harnesses in `bundle`, ranked so that
/// rows whose project (or recorded cwd) canonicalizes to `cwd` come
/// first, sorted by descending `last_activity`.
///
/// Filters: `harness_filter` keeps only rows from one harness; `project_filter`
/// keeps only rows whose project (for keyed) or cwd (for session-keyed)
/// canonicalizes to that path.
pub(crate) fn gather_artifacts(
    bundle: &HarnessBundle,
    cwd: &std::path::Path,
    harness_filter: Option<ArtifactType>,
    project_filter: Option<&std::path::Path>,
) -> Vec<ArtifactRow> {
    let mut rows = Vec::new();
    let canonical_cwd = canonicalize_or_self(cwd);
    let canonical_project = project_filter.map(canonicalize_or_self);

    let want = |h: ArtifactType| harness_filter.is_none_or(|f| f == h);

    if want(ArtifactType::Claude)
        && let Some(mgr) = &bundle.claude
    {
        collect_claude(mgr, &canonical_cwd, canonical_project.as_deref(), &mut rows);
    }
    if want(ArtifactType::Gemini)
        && let Some(mgr) = &bundle.gemini
    {
        collect_gemini(mgr, &canonical_cwd, canonical_project.as_deref(), &mut rows);
    }
    if want(ArtifactType::Pi)
        && let Some(mgr) = &bundle.pi
    {
        collect_pi(mgr, &canonical_cwd, canonical_project.as_deref(), &mut rows);
    }
    if want(ArtifactType::Codex)
        && let Some(mgr) = &bundle.codex
    {
        collect_codex(mgr, &canonical_cwd, canonical_project.as_deref(), &mut rows);
    }
    if want(ArtifactType::Copilot)
        && let Some(mgr) = &bundle.copilot
    {
        collect_copilot(mgr, &canonical_cwd, canonical_project.as_deref(), &mut rows);
    }
    if want(ArtifactType::Opencode)
        && let Some(mgr) = &bundle.opencode
    {
        collect_opencode(mgr, &canonical_cwd, canonical_project.as_deref(), &mut rows);
    }
    if want(ArtifactType::Cursor)
        && let Some(mgr) = &bundle.cursor
    {
        collect_cursor(mgr, &canonical_cwd, canonical_project.as_deref(), &mut rows);
    }

    rows.sort_by(|a, b| {
        b.matches_cwd
            .cmp(&a.matches_cwd)
            .then_with(|| b.last_activity.cmp(&a.last_activity))
    });
    rows
}

fn canonicalize_or_self(p: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn paths_match(a: &std::path::Path, b: &std::path::Path) -> bool {
    canonicalize_or_self(a) == canonicalize_or_self(b)
}

fn collect_claude(
    mgr: &toolpath_claude::ClaudeConvo,
    canonical_cwd: &std::path::Path,
    project_filter: Option<&std::path::Path>,
    out: &mut Vec<ArtifactRow>,
) {
    let projects = match mgr.list_projects() {
        Ok(ps) if !ps.is_empty() => ps,
        Ok(_) => return,
        Err(e) if is_not_found_claude(&e) => return,
        Err(e) => {
            eprintln!("warning: claude aggregation failed: {e}");
            return;
        }
    };
    for project in projects {
        let project_path = std::path::Path::new(&project);
        if let Some(filter) = project_filter
            && !paths_match(project_path, filter)
        {
            continue;
        }
        let metas = match mgr.list_conversation_metadata(&project) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("warning: claude project {project} failed: {e}");
                continue;
            }
        };
        let matches_cwd = paths_match(project_path, canonical_cwd);
        for m in metas {
            out.push(ArtifactRow {
                artifact_type: ArtifactType::Claude,
                path: Some(m.project_path),
                cwd: None,
                session_id: m.session_id,
                title: m
                    .first_user_message
                    .unwrap_or_else(|| "(no prompt)".to_string()),
                last_activity: m.last_activity,
                message_count: Some(m.message_count),
                matches_cwd,
            });
        }
    }
}

fn collect_gemini(
    mgr: &toolpath_gemini::GeminiConvo,
    canonical_cwd: &std::path::Path,
    project_filter: Option<&std::path::Path>,
    out: &mut Vec<ArtifactRow>,
) {
    let projects = match mgr.list_projects() {
        Ok(ps) if !ps.is_empty() => ps,
        Ok(_) => return,
        Err(e) if is_not_found_gemini(&e) => return,
        Err(e) => {
            eprintln!("warning: gemini aggregation failed: {e}");
            return;
        }
    };
    for project in projects {
        let project_path = std::path::Path::new(&project);
        if let Some(filter) = project_filter
            && !paths_match(project_path, filter)
        {
            continue;
        }
        let metas = match mgr.list_conversation_metadata(&project) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("warning: gemini project {project} failed: {e}");
                continue;
            }
        };
        let matches_cwd = paths_match(project_path, canonical_cwd);
        for m in metas {
            out.push(ArtifactRow {
                artifact_type: ArtifactType::Gemini,
                path: Some(m.project_path),
                cwd: None,
                session_id: m.session_uuid,
                title: m
                    .first_user_message
                    .unwrap_or_else(|| "(no prompt)".to_string()),
                last_activity: m.last_activity,
                message_count: Some(m.message_count),
                matches_cwd,
            });
        }
    }
}

fn collect_pi(
    mgr: &toolpath_pi::PiConvo,
    canonical_cwd: &std::path::Path,
    project_filter: Option<&std::path::Path>,
    out: &mut Vec<ArtifactRow>,
) {
    let projects = match mgr.list_projects() {
        Ok(ps) if !ps.is_empty() => ps,
        Ok(_) => return,
        Err(e) if is_not_found_pi(&e) => return,
        Err(e) => {
            eprintln!("warning: pi aggregation failed: {e}");
            return;
        }
    };
    for project in projects {
        let project_path = std::path::Path::new(&project);
        if let Some(filter) = project_filter
            && !paths_match(project_path, filter)
        {
            continue;
        }
        let metas = match mgr.list_sessions(&project) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("warning: pi project {project} failed: {e}");
                continue;
            }
        };
        let matches_cwd = paths_match(project_path, canonical_cwd);
        for m in metas {
            // Pi's SessionMeta.timestamp is the session *start*, so it
            // never moves as the session grows; prefer the file's mtime
            // as the change-detecting last_activity, falling back to
            // the header timestamp when the stat fails.
            let last_activity = std::fs::metadata(&m.file_path)
                .and_then(|md| md.modified())
                .ok()
                .map(DateTime::<Utc>::from)
                .or_else(|| {
                    chrono::DateTime::parse_from_rfc3339(&m.timestamp)
                        .ok()
                        .map(|d| d.with_timezone(&Utc))
                });
            out.push(ArtifactRow {
                artifact_type: ArtifactType::Pi,
                path: Some(project.clone()),
                cwd: None,
                session_id: m.id,
                title: m
                    .first_user_message
                    .unwrap_or_else(|| "(no prompt)".to_string()),
                last_activity,
                message_count: Some(m.entry_count),
                matches_cwd,
            });
        }
    }
}

fn collect_codex(
    mgr: &toolpath_codex::CodexConvo,
    canonical_cwd: &std::path::Path,
    project_filter: Option<&std::path::Path>,
    out: &mut Vec<ArtifactRow>,
) {
    let metas = match mgr.list_sessions() {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => return,
        Err(e) if is_not_found_codex(&e) => return,
        Err(e) => {
            eprintln!("warning: codex aggregation failed: {e}");
            return;
        }
    };
    for m in metas {
        let cwd_str = m.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
        if let Some(filter) = project_filter {
            let stored = match cwd_str.as_deref() {
                Some(s) => std::path::PathBuf::from(s),
                None => continue,
            };
            if !paths_match(&stored, filter) {
                continue;
            }
        }
        let matches_cwd = m
            .cwd
            .as_deref()
            .map(|p| paths_match(p, canonical_cwd))
            .unwrap_or(false);
        out.push(ArtifactRow {
            artifact_type: ArtifactType::Codex,
            path: None,
            cwd: cwd_str,
            session_id: m.id,
            title: m
                .first_user_message
                .unwrap_or_else(|| "(no prompt)".to_string()),
            last_activity: m.last_activity,
            message_count: Some(m.line_count),
            matches_cwd,
        });
    }
}

fn collect_copilot(
    mgr: &toolpath_copilot::CopilotConvo,
    canonical_cwd: &std::path::Path,
    project_filter: Option<&std::path::Path>,
    out: &mut Vec<ArtifactRow>,
) {
    let metas = match mgr.list_sessions() {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => return,
        Err(e) if is_not_found_copilot(&e) => return,
        Err(e) => {
            eprintln!("warning: copilot aggregation failed: {e}");
            return;
        }
    };
    for m in metas {
        // Copilot stores cwd as a String (from session.start `context.cwd`).
        let stored = m.cwd.as_deref().map(std::path::PathBuf::from);
        if let Some(filter) = project_filter {
            match &stored {
                Some(p) if paths_match(p, filter) => {}
                _ => continue,
            }
        }
        let matches_cwd = stored
            .as_deref()
            .map(|p| paths_match(p, canonical_cwd))
            .unwrap_or(false);
        out.push(ArtifactRow {
            artifact_type: ArtifactType::Copilot,
            path: None,
            cwd: m.cwd,
            session_id: m.id,
            title: m
                .first_user_message
                .unwrap_or_else(|| "(no prompt)".to_string()),
            last_activity: m.last_activity,
            message_count: Some(m.line_count),
            matches_cwd,
        });
    }
}

fn collect_opencode(
    mgr: &toolpath_opencode::OpencodeConvo,
    canonical_cwd: &std::path::Path,
    project_filter: Option<&std::path::Path>,
    out: &mut Vec<ArtifactRow>,
) {
    let metas = match mgr.io().list_session_metadata(None) {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => return,
        Err(e) if is_not_found_opencode(&e) => return,
        Err(e) => {
            eprintln!("warning: opencode aggregation failed: {e}");
            return;
        }
    };
    for m in metas {
        if let Some(filter) = project_filter
            && !paths_match(&m.directory, filter)
        {
            continue;
        }
        let matches_cwd = paths_match(&m.directory, canonical_cwd);
        let cwd_str = m.directory.to_string_lossy().into_owned();
        let title = match (&m.first_user_message, m.title.is_empty()) {
            (Some(s), _) if !s.is_empty() => s.clone(),
            (_, false) => m.title.clone(),
            _ => "(no prompt)".to_string(),
        };
        out.push(ArtifactRow {
            artifact_type: ArtifactType::Opencode,
            path: None,
            cwd: Some(cwd_str),
            session_id: m.id,
            title,
            last_activity: m.last_activity,
            message_count: Some(m.message_count),
            matches_cwd,
        });
    }
}

fn collect_cursor(
    mgr: &toolpath_cursor::CursorConvo,
    canonical_cwd: &std::path::Path,
    project_filter: Option<&std::path::Path>,
    out: &mut Vec<ArtifactRow>,
) {
    let metas = match mgr.io().list_session_metadata() {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => return,
        Err(e) if is_not_found_cursor(&e) => return,
        Err(e) => {
            eprintln!("warning: cursor aggregation failed: {e}");
            return;
        }
    };
    for m in metas {
        // Cursor stores each composer's workspace as the absolute
        // path of the folder Cursor.app was open on. Sessions
        // without a workspace (numeric/remote workspace ids) are
        // dropped from the picker — we can't tell what they're
        // tied to.
        let Some(workspace) = m.workspace_path.as_ref() else {
            continue;
        };
        if let Some(filter) = project_filter
            && !paths_match(workspace, filter)
        {
            continue;
        }
        let matches_cwd = paths_match(workspace, canonical_cwd);
        let cwd_str = workspace.to_string_lossy().into_owned();
        let title = match (&m.first_user_message, &m.name) {
            (Some(s), _) if !s.is_empty() => s.clone(),
            (_, Some(n)) if !n.is_empty() => n.clone(),
            _ => "(no prompt)".to_string(),
        };
        out.push(ArtifactRow {
            artifact_type: ArtifactType::Cursor,
            path: None,
            cwd: Some(cwd_str),
            session_id: m.id,
            title,
            last_activity: m.last_activity,
            message_count: Some(m.message_count),
            matches_cwd,
        });
    }
}

pub fn run(args: ShareArgs) -> Result<()> {
    // Set before any client is built: `http_timeout` reads this, and every
    // pathbase call in this process goes through one client constructor. Doing
    // it here rather than threading a Duration keeps the eight call sites — all
    // of them small requests that never needed a knob — untouched.
    if let Some(secs) = args.timeout {
        // SAFETY: single-threaded startup, before any client or task exists.
        unsafe { std::env::set_var("PATH_HTTP_TIMEOUT_SECS", secs.to_string()) };
    }

    let harness = match args.harness {
        Some(h) => Some(h.artifact_type().with_context(|| {
            format!(
                "`share --harness {}` is not supported: toolpath writes its chats for \
                 `path resume` but does not read them yet",
                h.name()
            )
        })?),
        None => None,
    };

    if args.session.is_some() && harness.is_none() {
        anyhow::bail!("--session requires --harness");
    }

    // Build upload args + base URL once and reuse for both the explicit
    // path and the picker path. `needs_auth` decides whether preflight
    // can fall back to anon on credential failure.
    let upload_args = crate::cmd_export::PathbaseUploadArgs {
        url: args.url.clone(),
        anon: args.anon,
        repo: args.repo.clone(),
        name: args.name.clone(),
        public: args.public,
    };
    let base_url = crate::cmd_export::resolve_upload_base_url(&upload_args);
    let needs_auth =
        (upload_args.repo.is_some() || upload_args.public || upload_args.name.is_some())
            .then_some(AUTH_FLAGS);

    if let (Some(h), Some(session)) = (harness, &args.session) {
        // Explicit-args: validate creds before derive so a credential
        // failure doesn't waste the derive/cache work.
        let auth = crate::cmd_pathbase::preflight_auth(&base_url, upload_args.anon, needs_auth)?;
        return share_explicit(h, session.as_str(), &args, auth, base_url);
    }

    if args.all {
        let crate::cmd_pathbase::AuthMode::Authed { token, username } =
            crate::cmd_pathbase::preflight_auth(&base_url, false, Some("`share --all`"))?
        else {
            unreachable!("an authentication preflight that requires auth never goes anonymous");
        };
        return crate::share_all::run(
            crate::share_all::AllArgs {
                harness,
                project_under: args.project_under.clone(),
                url: args.url.clone(),
                repo: args.repo.clone(),
                public: args.public,
                dry_run: args.dry_run,
                yes: args.yes,
            },
            base_url,
            token,
            username,
        );
    }

    let cwd = std::env::current_dir()?;
    let bundle = HarnessBundle::from_environment();
    let project_filter = args.project.as_deref();
    let rows = gather_artifacts(&bundle, &cwd, harness, project_filter);

    if rows.is_empty() {
        return bail_no_sessions(&bundle, project_filter);
    }

    if !crate::fuzzy::available() {
        eprintln!(
            "Interactive `path share` needs `fzf` on PATH and a TTY.\n\
             \n\
             Manual recipe:\n  \
             path import <harness>      # writes a cache entry, prints its id\n  \
             path export pathbase --input <id>"
        );
        anyhow::bail!("fzf unavailable; run `path import <harness>` then `path export pathbase`");
    }

    // We have rows AND fzf available — now validate credentials before
    // making the user pick a session. If preflight returns Anon (either
    // explicit --anon, no creds + no auth flags, or auth probe failed
    // and fell back), the picker still fires with that knowledge baked in.
    let auth = crate::cmd_pathbase::preflight_auth(&base_url, upload_args.anon, needs_auth)?;

    let lines: Vec<String> = rows.iter().map(format_picker_row).collect();
    let header = format!("share an agent session (Enter = upload to {base_url})");
    let opts = crate::fuzzy::PickOptions {
        with_nth: "4",
        prompt: "share> ",
        preview: Some("{exe} show --ansi {1} --project {2} --session {3}"),
        // Stacked layout: preview above the list, list below. Fits narrow
        // terminals better than the default side-by-side and gives the
        // session preview the full terminal width to render `path show`.
        preview_window: "up:60%:wrap-word",
        header: Some(&header),
        tiebreak: "index",
        multi: false,
    };
    let line = match crate::fuzzy::pick(&lines, &opts)? {
        crate::fuzzy::PickResult::Selected(v) => match v.into_iter().next() {
            Some(l) => l,
            // Selected with an empty payload should not happen (fzf exits 0
            // only when at least one row was confirmed), but treat it like
            // no-match for safety.
            None => return Ok(()),
        },
        // No row matched the query — exit 0, same as today, no extra noise.
        crate::fuzzy::PickResult::NoMatch => return Ok(()),
        // Esc / Ctrl-C: deliberate user cancel. Signal to the shell with
        // exit 130 so it's distinguishable from a successful share.
        crate::fuzzy::PickResult::Cancelled => std::process::exit(130),
    };
    let (h, key, session, title) = parse_picker_row(&line)
        .ok_or_else(|| anyhow::anyhow!("internal: failed to parse picker row"))?;

    let explicit = ShareArgs {
        url: args.url.clone(),
        anon: args.anon,
        repo: args.repo.clone(),
        name: args.name.clone(),
        public: args.public,
        harness: h.harness(),
        session: None, // unused by share_explicit
        project: if h.path_keyed() {
            Some(PathBuf::from(&key))
        } else {
            None
        },
        no_cache: args.no_cache,
        // Already applied to the environment by `run`, so this is only carried
        // for completeness — the picker path uploads through the same client.
        timeout: args.timeout,
        all: false,
        project_under: None,
        dry_run: false,
        yes: false,
    };
    // Show the conversation title in the confirmation line; the session id
    // is opaque and doesn't help the user verify they picked the right
    // thing. `{:?}` adds the surrounding quotes per the spec.
    eprintln!("Picked {} session {:?}", h.name(), title);
    share_explicit(h, &session, &explicit, auth, base_url)
}

fn bail_no_sessions(
    bundle: &HarnessBundle,
    project_filter: Option<&std::path::Path>,
) -> Result<()> {
    if let Some(p) = project_filter {
        anyhow::bail!(
            "No agent sessions found in project {}. Run without --project to see sessions across all projects.",
            p.display()
        );
    }

    let mut summary = String::from("No agent sessions found.\n");
    // Pad harness names so the path column lines up: "opencode:" is the
    // longest at 9 chars (8 + colon).
    let home = crate::config::home_dir();
    summary.push_str(&format_status_line(
        "claude",
        &harness_status_claude(bundle, home.as_deref()),
    ));
    summary.push_str(&format_status_line(
        "gemini",
        &harness_status_gemini(bundle, home.as_deref()),
    ));
    summary.push_str(&format_status_line(
        "codex",
        &harness_status_codex(bundle, home.as_deref()),
    ));
    summary.push_str(&format_status_line(
        "copilot",
        &harness_status_copilot(bundle, home.as_deref()),
    ));
    summary.push_str(&format_status_line(
        "opencode",
        &harness_status_opencode(bundle, home.as_deref()),
    ));
    summary.push_str(&format_status_line(
        "cursor",
        &harness_status_cursor(bundle, home.as_deref()),
    ));
    summary.push_str(&format_status_line(
        "pi",
        &harness_status_pi(bundle, home.as_deref()),
    ));
    eprint!("{summary}");
    anyhow::bail!("no shareable sessions");
}

/// Human-readable status of a harness's on-disk store: either the (possibly
/// home-relative) path with a "(0 sessions)" hint, or the path with a
/// "not found" hint when the directory/database is absent.
#[derive(Debug, PartialEq, Eq)]
struct HarnessStatus {
    /// Display path (tilde-prefixed when under `$HOME`).
    path: String,
    /// True when the path exists on disk.
    exists: bool,
}

impl HarnessStatus {
    fn render(&self) -> String {
        if self.exists {
            format!("{} (0 sessions)", self.path)
        } else {
            format!("{} not found", self.path)
        }
    }

    /// Status when the resolver itself failed (e.g. no $HOME).
    fn unresolved() -> Self {
        Self {
            path: "<no home directory>".to_string(),
            exists: false,
        }
    }
}

/// Format a single status line, padding the harness name so that the path
/// column lines up across all five rows. The longest name is "opencode" (8).
fn format_status_line(name: &str, status: &HarnessStatus) -> String {
    format!("  {:<9} {}\n", format!("{name}:"), status.render())
}

fn harness_status_claude(bundle: &HarnessBundle, home: Option<&std::path::Path>) -> HarnessStatus {
    let Some(mgr) = &bundle.claude else {
        return HarnessStatus::unresolved();
    };
    match mgr.resolver().projects_dir() {
        Ok(p) => HarnessStatus {
            path: crate::config::home_relative(&p, home),
            exists: p.exists(),
        },
        Err(_) => HarnessStatus::unresolved(),
    }
}

fn harness_status_gemini(bundle: &HarnessBundle, home: Option<&std::path::Path>) -> HarnessStatus {
    let Some(mgr) = &bundle.gemini else {
        return HarnessStatus::unresolved();
    };
    match mgr.resolver().tmp_dir() {
        Ok(p) => HarnessStatus {
            path: crate::config::home_relative(&p, home),
            exists: p.exists(),
        },
        Err(_) => HarnessStatus::unresolved(),
    }
}

fn harness_status_codex(bundle: &HarnessBundle, home: Option<&std::path::Path>) -> HarnessStatus {
    let Some(mgr) = &bundle.codex else {
        return HarnessStatus::unresolved();
    };
    match mgr.resolver().sessions_root() {
        Ok(p) => HarnessStatus {
            path: crate::config::home_relative(&p, home),
            exists: p.exists(),
        },
        Err(_) => HarnessStatus::unresolved(),
    }
}

fn harness_status_copilot(bundle: &HarnessBundle, home: Option<&std::path::Path>) -> HarnessStatus {
    let Some(mgr) = &bundle.copilot else {
        return HarnessStatus::unresolved();
    };
    match mgr.resolver().session_state_dir() {
        Ok(p) => HarnessStatus {
            path: crate::config::home_relative(&p, home),
            exists: p.exists(),
        },
        Err(_) => HarnessStatus::unresolved(),
    }
}

fn harness_status_opencode(
    bundle: &HarnessBundle,
    home: Option<&std::path::Path>,
) -> HarnessStatus {
    let Some(mgr) = &bundle.opencode else {
        return HarnessStatus::unresolved();
    };
    match mgr.resolver().db_path() {
        Ok(p) => HarnessStatus {
            path: crate::config::home_relative(&p, home),
            exists: p.exists(),
        },
        Err(_) => HarnessStatus::unresolved(),
    }
}

fn harness_status_pi(bundle: &HarnessBundle, home: Option<&std::path::Path>) -> HarnessStatus {
    let Some(mgr) = &bundle.pi else {
        return HarnessStatus::unresolved();
    };
    let p = mgr.resolver().sessions_dir().to_path_buf();
    HarnessStatus {
        path: crate::config::home_relative(&p, home),
        exists: p.exists(),
    }
}

fn harness_status_cursor(bundle: &HarnessBundle, home: Option<&std::path::Path>) -> HarnessStatus {
    let Some(mgr) = &bundle.cursor else {
        return HarnessStatus::unresolved();
    };
    match mgr.resolver().db_path() {
        Ok(p) => HarnessStatus {
            path: crate::config::home_relative(&p, home),
            exists: p.exists(),
        },
        Err(_) => HarnessStatus::unresolved(),
    }
}

/// The harnesses whose session store exists on this machine.
pub(crate) fn installed_harnesses(bundle: &HarnessBundle) -> Vec<Harness> {
    Harness::ALL
        .into_iter()
        .filter(|h| {
            let status = match h {
                Harness::Claude => harness_status_claude(bundle, None),
                Harness::Gemini => harness_status_gemini(bundle, None),
                Harness::Codex => harness_status_codex(bundle, None),
                Harness::Opencode => harness_status_opencode(bundle, None),
                Harness::Cursor => harness_status_cursor(bundle, None),
                Harness::Pi => harness_status_pi(bundle, None),
                Harness::Copilot => harness_status_copilot(bundle, None),
                Harness::CursorAgent => return false,
            };
            status.exists
        })
        .collect()
}

fn share_explicit(
    harness: ArtifactType,
    session: &str,
    args: &ShareArgs,
    auth: crate::cmd_pathbase::AuthMode,
    base_url: String,
) -> Result<()> {
    let project = match (harness.path_keyed(), args.project.as_ref()) {
        (true, Some(p)) => Some(p.to_string_lossy().into_owned()),
        (true, None) => anyhow::bail!(
            "--project required when --harness is {} and --session is set",
            harness.name()
        ),
        (false, _) => None,
    };

    // When the manifest shows this exact source state is already in the
    // cache, read the cached doc instead of re-deriving: a derive would
    // reproduce it byte for byte.
    let cached = if args.no_cache {
        None
    } else {
        crate::sync::fresh_cache_id(
            &HarnessBundle::from_environment(),
            harness,
            project.as_deref(),
            session,
        )
    };
    // The session's records sit under the id sync enumerates (a Claude
    // chain's head, a Codex rollout's full id), which the caller's
    // `session` need not be; its stamp was taken before the source was
    // read, so steps written meanwhile count as not yet sent.
    let (doc, record_id, stamp, summary) = match cached {
        Some((cache_id, stamp)) => {
            let doc_path = crate::cache::cache_path(&cache_id)?;
            let body = std::fs::read_to_string(&doc_path)
                .with_context(|| format!("Failed to read {}", doc_path.display()))?;
            let doc = toolpath::v1::Graph::from_json(&body)
                .with_context(|| format!("Failed to parse {}", doc_path.display()))?;
            eprintln!(
                "Cache is current for {} session {cache_id}; uploading without re-deriving",
                harness.name()
            );
            let summary = format!("{} session {}", harness.name(), cache_id);
            (doc, session.to_string(), stamp, summary)
        }
        None => {
            let derived = derive_session(harness, project.as_deref(), session)?;
            if !args.no_cache {
                cache_derived(harness, &derived)?;
            }
            let summary = format!("{} session {}", harness.name(), derived.cache_id);
            let (record_id, stamp) = match &derived.provenance {
                Some(source) => (source.id.clone(), (source.modified, source.size)),
                None => (session.to_string(), (None, None)),
            };
            (derived.doc, record_id, stamp, summary)
        }
    };

    let session_dir = project
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| doc_session_dir(&doc));
    let dest = resolve_destination(args, &auth, base_url, session_dir)?;
    let (token, username) = match auth {
        crate::cmd_pathbase::AuthMode::Authed { token, username } => (token, username),
        // Nobody owns an anonymous graph, so nothing records it and
        // nothing appends to it: the whole session goes up as it is.
        crate::cmd_pathbase::AuthMode::Anon => {
            let upload = crate::cmd_export::PathbaseUploadArgs {
                url: args.url.clone(),
                anon: true,
                repo: None,
                name: args.name.clone(),
                public: args.public,
            };
            crate::cmd_export::run_pathbase_inner(
                crate::cmd_pathbase::AuthMode::Anon,
                dest.base_url,
                upload,
                &doc.to_json()?,
                &summary,
            )?;
            return Ok(());
        }
    };
    let path = doc
        .single_path()
        .ok_or_else(|| anyhow::anyhow!("{summary} did not derive to a single path"))?;
    let destination = authed_destination(&dest, token, username, args.name.clone(), args.public)?;
    let config_dir = crate::config::config_dir()?;
    let outcome = crate::share_append::push(
        &config_dir,
        &destination,
        &crate::share_append::Session {
            artifact_type: harness,
            id: &record_id,
            path,
            stamp,
        },
        false,
    )?;
    if outcome == crate::share_append::Outcome::Empty {
        eprintln!("{summary}: nothing to share yet: the session has no steps");
        return Ok(());
    }
    eprintln!(
        "{summary} → {}: {}",
        destination.display(),
        outcome.describe()
    );
    let url = match outcome.url() {
        Some(url) => Some(url.to_string()),
        None => recorded_graph_url(&config_dir, &destination, harness, &record_id),
    };
    if let Some(url) = url {
        println!("{url}");
    }
    Ok(())
}

/// The page of the graph the session's record on `dest` points into, as
/// the server names it; `None` (with a note) when it cannot be read.
fn recorded_graph_url(
    config_dir: &std::path::Path,
    dest: &crate::share_append::Destination,
    harness: ArtifactType,
    id: &str,
) -> Option<String> {
    let remotes = crate::sync::load_remotes(config_dir).ok()?;
    let (key, _) = remotes.at(harness, id, &dest.probe())?;
    match crate::cmd_pathbase::graph_url(&dest.base_url, &dest.token, key) {
        Ok(url) => Some(url),
        Err(e) => {
            eprintln!("note: could not read the graph's URL: {e}");
            None
        }
    }
}

/// The authed destination `dest` names: its repo, or the user's
/// `pathstash`, created on demand.
pub(crate) fn authed_destination(
    dest: &ShareDestination,
    token: String,
    username: String,
    name: Option<String>,
    public: bool,
) -> Result<crate::share_append::Destination> {
    let (owner, repo) = match &dest.repo {
        Some(spec) => (spec.owner.clone(), spec.name.clone()),
        None => {
            crate::cmd_pathbase::repos_post(&dest.base_url, &token, &username, "pathstash")?;
            (username, "pathstash".to_string())
        }
    };
    Ok(crate::share_append::Destination {
        base_url: dest.base_url.clone(),
        token,
        owner,
        repo,
        name,
        public,
    })
}

/// Write a fresh derive to the cache and the sync manifest. `path share`
/// is "ship the current state of this session", so the cache entry
/// always reflects what was just shared (`--no-cache` skips this).
fn cache_derived(harness: ArtifactType, derived: &crate::derive::DerivedDoc) -> Result<()> {
    let path = crate::cache::write_cached(&derived.cache_id, &derived.doc, true)?;
    // Transitional: `share` does not take `&Config` yet; load one for
    // the engine. A load failure degrades like a manifest-write failure.
    if let Some(stub) = &derived.provenance
        && let Err(e) = crate::config::Config::load()
            .and_then(|config| crate::sync::record_artifact(&config, stub, &derived.cache_id))
    {
        eprintln!("warning: sync manifest not updated: {e}");
    }
    eprintln!(
        "Cached {} session → {} ({})",
        harness.name(),
        derived.cache_id,
        path.display()
    );
    Ok(())
}

/// The directory a derived session document belongs to: its single
/// path's `base.uri` when that's a `file://` URI (conversation derives
/// record the session's cwd there). This is how session-keyed harnesses
/// (codex/opencode/copilot/cursor), which carry no `--project`, feed the
/// configured-repo lookup.
pub(crate) fn doc_session_dir(doc: &toolpath::v1::Graph) -> Option<PathBuf> {
    let base = doc.single_path()?.path.base.as_ref()?;
    let dir = base.uri.strip_prefix("file://")?;
    if dir.is_empty() {
        return None;
    }
    Some(PathBuf::from(dir))
}

/// Where an upload goes: the repo (`None` = the pathstash default) and
/// the server it lives on.
#[derive(Debug)]
pub(crate) struct ShareDestination {
    pub(crate) repo: Option<RepoSpec>,
    pub(crate) base_url: String,
}

/// Apply the configured remote to the upload destination. `--repo` wins;
/// explicit `--anon` skips config entirely (anonymous uploads have no
/// repo); otherwise a remote configured for the session's directory
/// applies (see `share_config`). A URL-form remote also carries the
/// server, which replaces `base_url` unless `--url` was given — flags
/// win. A configured remote needs an authed upload, so hitting one while
/// unauthenticated is an error rather than a silent fall-through to the
/// anonymous endpoint; a cross-server remote rides the stored token and
/// lets the upload's own 401 handling surface a re-login hint.
fn resolve_destination(
    args: &ShareArgs,
    auth: &crate::cmd_pathbase::AuthMode,
    base_url: String,
    session_dir: Option<PathBuf>,
) -> Result<ShareDestination> {
    if args.repo.is_some() || args.anon {
        return Ok(ShareDestination {
            repo: args.repo.clone(),
            base_url,
        });
    }
    let Some(dir) = session_dir else {
        return Ok(ShareDestination {
            repo: None,
            base_url,
        });
    };
    let Some(found) = crate::share_config::resolve_remote(&dir)? else {
        return Ok(ShareDestination {
            repo: None,
            base_url,
        });
    };
    if matches!(auth, crate::cmd_pathbase::AuthMode::Anon) {
        let login_url = found
            .base_url
            .as_ref()
            .map(|u| format!(" --url {u}"))
            .unwrap_or_default();
        anyhow::bail!(
            "sessions in {} are configured to upload to {} ({}), which requires login.\n\
             Run `path auth login{login_url}`, or pass --anon to upload anonymously instead.",
            dir.display(),
            found.display,
            found.origin,
        );
    }
    let base_url = match (&args.url, found.base_url) {
        (None, Some(remote_url)) => remote_url,
        _ => base_url,
    };
    eprintln!("Sharing to {} ({})", found.display, found.origin);
    Ok(ShareDestination {
        repo: Some(found.repo),
        base_url,
    })
}

/// Build the TSV line fed to the picker. Three hidden parser-only
/// columns lead the row (harness key, project/cwd, session id); a
/// fourth column carries the pre-formatted display string from
/// `fuzzy::render_row`; a fifth carries the raw title so
/// `parse_picker_row` can recover it without reparsing the display.
///
/// The display column is space-padded rather than tab-separated so the
/// columns line up consistently across pickers — terminal tab stops
/// produce ugly variable gaps in both fzf and skim.
fn format_picker_row(row: &ArtifactRow) -> String {
    let key = row
        .path
        .clone()
        .or_else(|| row.cwd.clone())
        .unwrap_or_default();
    let scope = if row.matches_cwd { "·" } else { " " };
    let leading = format!("{scope} {}", row.artifact_type.padded_name());
    let display = render_row(
        Some(&leading),
        row.last_activity,
        &row.message_count
            .map(|c| count(c, "msgs"))
            .unwrap_or_default(),
        Some(&project_short(&key)),
        &row.title,
    );
    let title = clean_for_picker_display(&row.title);
    format!(
        "{}\t{}\t{}\t{}\t{}",
        row.artifact_type.name(),
        tab_safe(&key),
        tab_safe(&row.session_id),
        display,
        tab_safe(&title),
    )
}

/// Inverse of [`format_picker_row`] — pulls (harness, key, session,
/// title) back out of the line the picker returned. Returns `None` if
/// the line is malformed.
fn parse_picker_row(line: &str) -> Option<(ArtifactType, String, String, String)> {
    let mut parts = line.split('\t');
    let h = ArtifactType::parse(parts.next()?)?;
    let key = parts.next()?.to_string();
    let session = parts.next()?.to_string();
    if session.is_empty() {
        return None;
    }
    // Skip the pre-formatted display column (col 4) to reach the raw
    // title at col 5.
    let title = parts.nth(1).unwrap_or("").to_string();
    Some((h, key, session, title))
}

use crate::fuzzy::{clean_for_picker_display, count, project_short, render_row, tab_safe};

fn derive_session(
    harness: ArtifactType,
    project: Option<&str>,
    session: &str,
) -> Result<crate::derive::DerivedDoc> {
    // Transitional: `share` does not take `&Config` yet; load one for
    // the derive helpers.
    let config = crate::config::Config::load()?;
    match harness {
        ArtifactType::Claude => {
            crate::derive::derive_claude_session(&config, project.expect("path_keyed"), session)
        }
        ArtifactType::Gemini => {
            crate::derive::derive_gemini_session(&config, project.expect("path_keyed"), session)
        }
        ArtifactType::Copilot => crate::derive::derive_copilot_session(&config, session),
        ArtifactType::Pi => {
            crate::derive::derive_pi_session(&config, project.expect("path_keyed"), session, None)
        }
        ArtifactType::Codex => crate::derive::derive_codex_session(&config, session),
        ArtifactType::Opencode => crate::derive::derive_opencode_session(&config, session, false),
        ArtifactType::Cursor => crate::derive::derive_cursor_session(&config, session),
        ArtifactType::Vibe => crate::derive::derive_vibe_session(&config, session),
        ArtifactType::Git => {
            anyhow::bail!("share only handles agent sessions; git artifacts go through `p import`")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::Path;
    use tempfile::TempDir;

    fn write_claude_session(claude_dir: &Path, project_slug: &str, session: &str, prompt: &str) {
        let project_dir = claude_dir.join("projects").join(project_slug);
        std::fs::create_dir_all(&project_dir).unwrap();
        let user = format!(
            r#"{{"type":"user","uuid":"u-{session}","timestamp":"2024-01-02T00:00:00Z","cwd":"/test/project","message":{{"role":"user","content":"{prompt}"}}}}"#
        );
        let asst = format!(
            r#"{{"type":"assistant","uuid":"a-{session}","timestamp":"2024-01-02T00:00:01Z","message":{{"role":"assistant","content":"hi"}}}}"#
        );
        std::fs::write(
            project_dir.join(format!("{session}.jsonl")),
            format!("{user}\n{asst}\n"),
        )
        .unwrap();
    }

    fn claude_only_bundle(home: &Path) -> HarnessBundle {
        let claude_dir = home.join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let resolver = toolpath_claude::PathResolver::new().with_claude_dir(&claude_dir);
        HarnessBundle {
            claude: Some(toolpath_claude::ClaudeConvo::with_resolver(resolver)),
            ..Default::default()
        }
    }

    #[test]
    fn gather_artifacts_includes_claude_rows_for_a_project() {
        let temp = TempDir::new().unwrap();
        write_claude_session(
            &temp.path().join(".claude"),
            "-test-project",
            "abc-session-one",
            "Add a feature",
        );
        let bundle = claude_only_bundle(temp.path());
        let cwd = Path::new("/test/project");
        let rows = gather_artifacts(&bundle, cwd, None, None);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].artifact_type, ArtifactType::Claude);
        assert_eq!(rows[0].session_id, "abc-session-one");
        assert_eq!(rows[0].path.as_deref(), Some("/test/project"));
        assert!(rows[0].matches_cwd, "cwd should match the project path");
    }

    #[test]
    fn gather_artifacts_marks_non_matching_project_rows() {
        let temp = TempDir::new().unwrap();
        write_claude_session(
            &temp.path().join(".claude"),
            "-test-project",
            "abc-session-one",
            "Add a feature",
        );
        let bundle = claude_only_bundle(temp.path());
        let cwd = Path::new("/some/other/place");
        let rows = gather_artifacts(&bundle, cwd, None, None);

        assert_eq!(rows.len(), 1);
        assert!(!rows[0].matches_cwd);
    }

    #[test]
    fn gather_artifacts_skips_harness_with_no_home_dir() {
        // Empty bundle => no rows, no panic.
        let bundle = HarnessBundle::default();
        let rows = gather_artifacts(&bundle, Path::new("/anywhere"), None, None);
        assert!(rows.is_empty());
    }

    #[test]
    fn gather_artifacts_filters_by_harness() {
        let temp = TempDir::new().unwrap();
        write_claude_session(
            &temp.path().join(".claude"),
            "-test-project",
            "abc-session-one",
            "hi",
        );
        let bundle = claude_only_bundle(temp.path());
        let cwd = Path::new("/test/project");
        let rows = gather_artifacts(&bundle, cwd, Some(ArtifactType::Codex), None);
        assert!(rows.is_empty(), "filter to codex must drop claude rows");
    }

    fn codex_only_bundle(home: &Path) -> HarnessBundle {
        let codex_dir = home.join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        let resolver = toolpath_codex::PathResolver::new().with_codex_dir(&codex_dir);
        HarnessBundle {
            codex: Some(toolpath_codex::CodexConvo::with_resolver(resolver)),
            ..Default::default()
        }
    }

    fn write_codex_session(codex_dir: &Path, id: &str, cwd: &str) {
        // Date-bucketed layout: ~/.codex/sessions/YYYY/MM/DD/rollout-*-<id>.jsonl
        let dir = codex_dir.join("sessions/2026/05/07");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("rollout-2026-05-07T00-00-00-{id}.jsonl"));
        let meta = format!(
            r#"{{"timestamp":"2026-05-07T00:00:00Z","type":"session_meta","payload":{{"id":"{id}","timestamp":"2026-05-07T00:00:00Z","cwd":"{cwd}","originator":"codex-tui","cli_version":"test","source":"cli","model_provider":"openai"}}}}"#
        );
        let user = r#"{"timestamp":"2026-05-07T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}"#;
        std::fs::write(file, format!("{meta}\n{user}\n")).unwrap();
    }

    #[test]
    fn gather_artifacts_includes_codex_rows_with_cwd_match() {
        let temp = TempDir::new().unwrap();
        write_codex_session(
            &temp.path().join(".codex"),
            "00000000-0000-0000-0000-0000000000aa",
            "/work/proj",
        );
        let bundle = codex_only_bundle(temp.path());
        let rows = gather_artifacts(&bundle, Path::new("/work/proj"), None, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].artifact_type, ArtifactType::Codex);
        assert_eq!(rows[0].cwd.as_deref(), Some("/work/proj"));
        assert!(rows[0].matches_cwd);
    }

    fn copilot_only_bundle(home: &Path) -> HarnessBundle {
        let copilot_dir = home.join(".copilot");
        std::fs::create_dir_all(&copilot_dir).unwrap();
        let resolver = toolpath_copilot::PathResolver::new().with_copilot_dir(&copilot_dir);
        HarnessBundle {
            copilot: Some(toolpath_copilot::CopilotConvo::with_resolver(resolver)),
            ..Default::default()
        }
    }

    fn write_copilot_session(copilot_dir: &Path, id: &str, cwd: &str) {
        // ~/.copilot/session-state/<id>/events.jsonl (cwd under session.start.context)
        let dir = copilot_dir.join("session-state").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let start = format!(
            r#"{{"type":"session.start","timestamp":"2026-07-01T00:00:00Z","data":{{"copilotVersion":"1.0.67","context":{{"cwd":"{cwd}"}}}}}}"#
        );
        let user =
            r#"{"type":"user.message","timestamp":"2026-07-01T00:00:01Z","data":{"content":"hi"}}"#;
        std::fs::write(dir.join("events.jsonl"), format!("{start}\n{user}\n")).unwrap();
    }

    #[test]
    fn gather_sessions_includes_copilot_rows_with_cwd_match() {
        let temp = TempDir::new().unwrap();
        write_copilot_session(&temp.path().join(".copilot"), "sess-aa", "/work/proj");
        let bundle = copilot_only_bundle(temp.path());
        let rows = gather_artifacts(&bundle, Path::new("/work/proj"), None, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].artifact_type, ArtifactType::Copilot);
        assert_eq!(rows[0].cwd.as_deref(), Some("/work/proj"));
        assert!(rows[0].matches_cwd);
    }

    #[test]
    fn gather_sessions_filters_to_copilot() {
        let temp = TempDir::new().unwrap();
        write_copilot_session(&temp.path().join(".copilot"), "sess-aa", "/work/proj");
        let bundle = copilot_only_bundle(temp.path());
        // Filtering to a different harness drops the copilot row.
        let rows = gather_artifacts(
            &bundle,
            Path::new("/work/proj"),
            Some(ArtifactType::Codex),
            None,
        );
        assert!(rows.is_empty());
    }

    #[test]
    fn gather_artifacts_ranks_cwd_matches_first() {
        // Two claude sessions: one in cwd (older), one elsewhere (newer).
        // Despite the elsewhere row being newer, the cwd-match must come first.
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        write_claude_session(&claude_dir, "-cwd-project", "in-cwd-session", "hi");
        // Bump activity on the not-in-cwd session by writing a later timestamp.
        let not_dir = claude_dir.join("projects").join("-other-project");
        std::fs::create_dir_all(&not_dir).unwrap();
        std::fs::write(
            not_dir.join("not-in-cwd-session.jsonl"),
            r#"{"type":"user","uuid":"u-x","timestamp":"2030-01-01T00:00:00Z","cwd":"/other/project","message":{"role":"user","content":"later"}}"#.to_string()
                + "\n",
        )
        .unwrap();
        let bundle = claude_only_bundle(temp.path());
        let rows = gather_artifacts(&bundle, Path::new("/cwd/project"), None, None);

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].session_id, "in-cwd-session");
        assert!(rows[0].matches_cwd);
        assert!(!rows[1].matches_cwd);
    }

    #[test]
    #[cfg(unix)]
    fn paths_match_canonicalizes_through_symlink() {
        // `paths_match` is the function that produces `ArtifactRow.matches_cwd`
        // (collect_* all delegate to it). Without canonicalization, a user who
        // navigated to a project via a symlink would see their cwd-row sink
        // in the picker because the symlink path string ≠ the project path
        // string. Verify both arguments are canonicalized.
        //
        // Note: we test `paths_match` directly rather than going through
        // `gather_artifacts` because Claude's project-dir slug encoding is
        // lossy (sanitize_project_path: '/', '_', '.' → '-'; unsanitize: only
        // '-' → '/'). On macOS, tempdir paths contain '.' and end up under
        // /private/var/..., so the unsanitized slug never round-trips back to
        // the real on-disk path. This direct test covers the canonicalization
        // bug regardless of platform-specific tempdir layouts.
        let temp = TempDir::new().unwrap();
        let real_project = temp.path().join("real-project");
        std::fs::create_dir_all(&real_project).unwrap();
        let symlink_path = temp.path().join("symlink-to-project");
        std::os::unix::fs::symlink(&real_project, &symlink_path).unwrap();

        // Sanity-check the setup: the symlink and its target are different
        // string-paths but resolve to the same canonical path.
        assert_ne!(real_project, symlink_path);
        assert_eq!(
            std::fs::canonicalize(&real_project).unwrap(),
            std::fs::canonicalize(&symlink_path).unwrap(),
        );

        // The actual property under test.
        assert!(
            paths_match(&real_project, &symlink_path),
            "paths_match must canonicalize both sides so symlink == target"
        );
        // And symmetric.
        assert!(
            paths_match(&symlink_path, &real_project),
            "paths_match must be symmetric across the symlink"
        );
    }

    #[test]
    fn parse_picker_row_roundtrips_keyed() {
        let row = ArtifactRow {
            artifact_type: ArtifactType::Claude,
            path: Some("/tmp/proj".to_string()),
            cwd: None,
            session_id: "sess-abc".to_string(),
            title: "Hello\tworld".to_string(),
            last_activity: None,
            message_count: None,
            matches_cwd: true,
        };
        let line = format_picker_row(&row);
        let (harness, key, session, title) = parse_picker_row(&line).unwrap();
        assert_eq!(harness, ArtifactType::Claude);
        assert_eq!(key, "/tmp/proj");
        assert_eq!(session, "sess-abc");
        // tab_safe replaces the tab with a space, but the title content
        // otherwise round-trips.
        assert_eq!(title, "Hello world");
    }

    #[test]
    fn parse_picker_row_roundtrips_session_keyed() {
        let row = ArtifactRow {
            artifact_type: ArtifactType::Codex,
            path: None,
            cwd: Some("/work/proj".to_string()),
            session_id: "0190abcd".to_string(),
            title: "(no prompt)".to_string(),
            last_activity: None,
            message_count: None,
            matches_cwd: false,
        };
        let line = format_picker_row(&row);
        let (harness, key, session, title) = parse_picker_row(&line).unwrap();
        assert_eq!(harness, ArtifactType::Codex);
        assert_eq!(key, "/work/proj"); // codex has no project; cwd carried as the keyed slot
        assert_eq!(session, "0190abcd");
        assert_eq!(title, "(no prompt)");
    }

    #[test]
    fn parse_picker_row_carries_title_with_unicode() {
        let row = ArtifactRow {
            artifact_type: ArtifactType::Gemini,
            path: Some("/work/proj".to_string()),
            cwd: None,
            session_id: "11111111-2222-3333-4444-555555555555".to_string(),
            title: "Add the share command — finally".to_string(),
            last_activity: None,
            message_count: None,
            matches_cwd: true,
        };
        let line = format_picker_row(&row);
        let (_, _, _, title) = parse_picker_row(&line).unwrap();
        assert_eq!(title, "Add the share command — finally");
    }

    #[test]
    fn harness_status_renders_existing_path_with_zero_sessions() {
        let s = HarnessStatus {
            path: "~/.claude/projects".to_string(),
            exists: true,
        };
        assert_eq!(s.render(), "~/.claude/projects (0 sessions)");
    }

    #[test]
    fn harness_status_renders_missing_path_as_not_found() {
        let s = HarnessStatus {
            path: "~/.gemini/tmp".to_string(),
            exists: false,
        };
        assert_eq!(s.render(), "~/.gemini/tmp not found");
    }

    #[test]
    fn format_status_line_pads_for_alignment() {
        let s = HarnessStatus {
            path: "~/.codex/sessions".to_string(),
            exists: true,
        };
        // "claude:" (7) needs 2 trailing spaces; "opencode:" (9) needs 0;
        // "pi:" (3) needs 6. The visible-path column should always start at
        // the same offset.
        let claude_line = format_status_line("claude", &s);
        let opencode_line = format_status_line("opencode", &s);
        let pi_line = format_status_line("pi", &s);
        let offset = |line: &str| line.find('~').unwrap();
        assert_eq!(offset(&claude_line), offset(&opencode_line));
        assert_eq!(offset(&claude_line), offset(&pi_line));
    }

    #[test]
    fn harness_status_for_missing_claude_dir_reports_not_found() {
        // Bundle whose claude resolver points at a directory that doesn't
        // exist on disk; the status should still resolve a path and report
        // it as missing rather than going through the `unresolved` branch.
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude"); // never created
        let resolver = toolpath_claude::PathResolver::new().with_claude_dir(&claude_dir);
        let bundle = HarnessBundle {
            claude: Some(toolpath_claude::ClaudeConvo::with_resolver(resolver)),
            ..Default::default()
        };
        let status = harness_status_claude(&bundle, None);
        assert!(!status.exists, "missing dir must report exists=false");
        assert!(
            status.path.contains("projects"),
            "path must include the projects subdir (got {:?})",
            status.path
        );
    }

    #[test]
    fn harness_status_for_present_claude_dir_reports_existence() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        std::fs::create_dir_all(claude_dir.join("projects")).unwrap();
        let resolver = toolpath_claude::PathResolver::new().with_claude_dir(&claude_dir);
        let bundle = HarnessBundle {
            claude: Some(toolpath_claude::ClaudeConvo::with_resolver(resolver)),
            ..Default::default()
        };
        let status = harness_status_claude(&bundle, None);
        assert!(status.exists);
    }

    #[test]
    fn installed_harnesses_are_those_whose_store_exists() {
        let temp = TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".claude/projects")).unwrap();
        let mut bundle = claude_only_bundle(temp.path());
        bundle.codex = codex_only_bundle(temp.path()).codex;
        assert_eq!(installed_harnesses(&bundle), [Harness::Claude]);
        std::fs::create_dir_all(temp.path().join(".codex/sessions")).unwrap();
        assert_eq!(
            installed_harnesses(&bundle),
            [Harness::Claude, Harness::Codex]
        );
        assert!(installed_harnesses(&HarnessBundle::default()).is_empty());
    }

    fn share_args() -> ShareArgs {
        ShareArgs {
            url: None,
            anon: false,
            repo: None,
            name: None,
            public: false,
            harness: None,
            session: None,
            project: None,
            no_cache: false,
            // `run` applies this to the environment before any client exists,
            // so it is never read on this path; None keeps these tests on the
            // default timeout rather than asserting against a knob they do not
            // exercise.
            timeout: None,
            all: false,
            project_under: None,
            dry_run: false,
            yes: false,
        }
    }

    fn graph_with_base(uri: &str) -> toolpath::v1::Graph {
        let json = format!(
            r#"{{"graph":{{"id":"g"}},"paths":[{{"path":{{"id":"p","head":"s1","base":{{"uri":{uri:?}}}}},"steps":[]}}]}}"#
        );
        toolpath::v1::Graph::from_json(&json).unwrap()
    }

    #[test]
    fn doc_session_dir_reads_file_uri_base() {
        let doc = graph_with_base("file:///work/proj");
        assert_eq!(doc_session_dir(&doc), Some(PathBuf::from("/work/proj")));
    }

    #[test]
    fn doc_session_dir_ignores_non_file_base() {
        let doc = graph_with_base("github:org/repo");
        assert_eq!(doc_session_dir(&doc), None);
        let doc = graph_with_base("file://");
        assert_eq!(doc_session_dir(&doc), None);
    }

    #[test]
    fn doc_session_dir_none_without_base() {
        let json = r#"{"graph":{"id":"g"},"paths":[{"path":{"id":"p","head":"s1"},"steps":[]}]}"#;
        let doc = toolpath::v1::Graph::from_json(json).unwrap();
        assert_eq!(doc_session_dir(&doc), None);
    }

    const DEFAULT_BASE: &str = "https://pathbase.dev";

    fn authed() -> crate::cmd_pathbase::AuthMode {
        crate::cmd_pathbase::AuthMode::Authed {
            token: "tok".into(),
            username: "me".into(),
        }
    }

    #[test]
    fn destination_flag_wins_without_touching_config() {
        let mut args = share_args();
        args.repo = Some(crate::remote::parse_repo_spec("me/flag").unwrap());
        let dest = resolve_destination(
            &args,
            &authed(),
            DEFAULT_BASE.to_string(),
            Some(PathBuf::from("/anywhere")),
        )
        .unwrap();
        let repo = dest.repo.unwrap();
        assert_eq!((repo.owner.as_str(), repo.name.as_str()), ("me", "flag"));
        assert_eq!(dest.base_url, DEFAULT_BASE);
    }

    #[test]
    fn destination_anon_flag_skips_config() {
        let mut args = share_args();
        args.anon = true;
        let dest = resolve_destination(
            &args,
            &crate::cmd_pathbase::AuthMode::Anon,
            DEFAULT_BASE.to_string(),
            Some(PathBuf::from("/anywhere")),
        )
        .unwrap();
        assert!(dest.repo.is_none());
        assert_eq!(dest.base_url, DEFAULT_BASE);
    }

    #[test]
    fn destination_default_without_session_dir() {
        let dest = resolve_destination(
            &share_args(),
            &crate::cmd_pathbase::AuthMode::Anon,
            DEFAULT_BASE.to_string(),
            None,
        )
        .unwrap();
        assert!(dest.repo.is_none());
    }

    /// One env-scoped run covering the remote forms: bare `owner/name`
    /// (auth required when logged out, resolves when authed, base URL
    /// untouched) and full URL (base URL replaced, `--url` flag wins,
    /// logged-out hint names the remote's server).
    #[test]
    fn destination_applies_configured_remote() {
        let _g = crate::config::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cfg = TempDir::new().unwrap();
        let bare = cfg.path().join("bare-proj");
        let url = cfg.path().join("url-proj");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&url).unwrap();
        std::fs::write(
            cfg.path().join("config.toml"),
            format!(
                "[[project]]\ndir = {bare:?}\nremote = \"team/sessions\"\n\n\
                 [[project]]\ndir = {url:?}\nremote = \"https://pathbase.internal/u/team/proj\"\n",
                bare = bare.display().to_string(),
                url = url.display().to_string(),
            ),
        )
        .unwrap();
        unsafe {
            std::env::set_var(crate::config::CONFIG_DIR_ENV, cfg.path());
        }
        let bare_unauthed = resolve_destination(
            &share_args(),
            &crate::cmd_pathbase::AuthMode::Anon,
            DEFAULT_BASE.to_string(),
            Some(bare.clone()),
        );
        let bare_authed = resolve_destination(
            &share_args(),
            &authed(),
            DEFAULT_BASE.to_string(),
            Some(bare),
        );
        let url_unauthed = resolve_destination(
            &share_args(),
            &crate::cmd_pathbase::AuthMode::Anon,
            DEFAULT_BASE.to_string(),
            Some(url.clone()),
        );
        let url_authed = resolve_destination(
            &share_args(),
            &authed(),
            DEFAULT_BASE.to_string(),
            Some(url.clone()),
        );
        let mut flag_args = share_args();
        flag_args.url = Some("https://flag.example".to_string());
        let url_flag_wins = resolve_destination(
            &flag_args,
            &authed(),
            "https://flag.example".to_string(),
            Some(url),
        );
        unsafe {
            std::env::remove_var(crate::config::CONFIG_DIR_ENV);
        }

        let err = bare_unauthed.unwrap_err().to_string();
        assert!(err.contains("team/sessions"), "got: {err}");
        assert!(err.contains("path auth login"), "got: {err}");

        let dest = bare_authed.unwrap();
        let repo = dest.repo.unwrap();
        assert_eq!(
            (repo.owner.as_str(), repo.name.as_str()),
            ("team", "sessions")
        );
        assert_eq!(dest.base_url, DEFAULT_BASE);

        let err = url_unauthed.unwrap_err().to_string();
        assert!(
            err.contains("path auth login --url https://pathbase.internal"),
            "logged-out hint should name the remote's server: {err}"
        );

        let dest = url_authed.unwrap();
        assert_eq!(dest.base_url, "https://pathbase.internal");
        assert_eq!(dest.repo.unwrap().name, "proj");

        let dest = url_flag_wins.unwrap();
        assert_eq!(
            dest.base_url, "https://flag.example",
            "--url must beat the remote's embedded server"
        );
    }

    #[test]
    fn harness_status_for_empty_bundle_is_unresolved() {
        let bundle = HarnessBundle::default();
        // Every harness slot is None, so each status hits the unresolved branch.
        for status in [
            harness_status_claude(&bundle, None),
            harness_status_gemini(&bundle, None),
            harness_status_codex(&bundle, None),
            harness_status_opencode(&bundle, None),
            harness_status_pi(&bundle, None),
        ] {
            assert_eq!(status, HarnessStatus::unresolved());
            assert!(!status.exists);
        }
    }

    // ── Upload flows against a mock server ──────────────────────────
    //
    // Each test pins `$HOME` and `$TOOLPATH_CONFIG_DIR` under a tempdir,
    // so the harness bundle, the derive, the cache and the manifest all
    // land there.

    use crate::cmd_pathbase::tests::{MockServer, graph_created_json};

    const SERVER_PATH_ID: &str = "22222222-2222-2222-2222-222222222222";

    /// `repos_post` ensuring `pathstash` exists: it already does.
    fn repo_409() -> (&'static str, String) {
        (
            "HTTP/1.1 409 Conflict",
            r#"{"code":"conflict","error":"already exists"}"#.to_string(),
        )
    }

    /// Run `f` with the environment pinned under a fresh tempdir, which
    /// `f` receives. Holds `TEST_ENV_LOCK` for the duration.
    fn with_home<R>(f: impl FnOnce(&Path) -> R) -> R {
        let _g = crate::config::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let prior_home = std::env::var_os("HOME");
        let prior_cfg = std::env::var_os(crate::config::CONFIG_DIR_ENV);
        unsafe {
            std::env::set_var("HOME", temp.path());
            std::env::set_var(crate::config::CONFIG_DIR_ENV, temp.path().join(".toolpath"));
        }
        let result = f(temp.path());
        unsafe {
            match prior_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match prior_cfg {
                Some(v) => std::env::set_var(crate::config::CONFIG_DIR_ENV, v),
                None => std::env::remove_var(crate::config::CONFIG_DIR_ENV),
            }
        }
        result
    }

    fn run_single(session: &str, base_url: &str) -> Result<()> {
        let args = ShareArgs {
            harness: Some(Harness::Claude),
            project: Some(PathBuf::from("/test/project")),
            ..share_args()
        };
        share_explicit(
            ArtifactType::Claude,
            session,
            &args,
            authed(),
            base_url.to_string(),
        )
    }

    fn remotes_of(session: &str) -> crate::sync::SessionRemotes {
        load_remotes_all()
            .get_mut("claude")
            .and_then(|sessions| sessions.remove(session))
            .unwrap_or_default()
    }

    fn load_remotes_all() -> std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, crate::sync::SessionRemotes>,
    > {
        crate::sync::load_remotes(&crate::config::config_dir().unwrap())
            .unwrap()
            .sessions
    }

    fn manifest_record(session: &str) -> Option<crate::sync::SyncRecord> {
        let manifest = crate::sync::load_manifest(&crate::config::config_dir().unwrap()).unwrap();
        manifest.get("claude")?.get(session).cloned()
    }

    #[test]
    fn share_records_where_the_path_landed() {
        with_home(|home| {
            let claude = home.join(".claude");
            write_claude_session(&claude, "-test-project", "s1", "one");
            // The server lists the path under the document's own id.
            let doc = derive_session(ArtifactType::Claude, Some("/test/project"), "s1")
                .unwrap()
                .doc;
            let path = doc.single_path().unwrap();
            let server = MockServer::start_sequence(vec![
                repo_409(),
                (
                    "HTTP/1.1 201 Created",
                    graph_created_json(&[(&path.path.id, SERVER_PATH_ID)]),
                ),
            ]);
            let base = server.base();
            run_single("s1", &base).unwrap();

            let rec = manifest_record("s1").unwrap();
            let remotes = remotes_of("s1");
            assert_eq!(remotes.len(), 1, "{remotes:?}");
            let (url, remote) = remotes.iter().next().unwrap();
            assert_eq!(
                *url,
                format!(
                    "{base}/api/v1/u/me/repos/pathstash/graphs/fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537/paths/{SERVER_PATH_ID}"
                )
            );
            // Every step is sent, the open turn (the assistant's reply)
            // included.
            let n = path.steps.len();
            assert_eq!(remote.steps, n);
            assert_eq!(remote.last_step, path.steps[n - 1].step.id);
            assert_eq!(remote.head, path.path.head);
            let bundle = HarnessBundle::from_environment();
            let stamp = crate::sync::sources::source_for(&bundle, ArtifactType::Claude)
                .unwrap()
                .stamp(Some("/test/project"), "s1")
                .unwrap();
            assert_eq!(remote.source_stamp, crate::sync::SourceStamp::known(stamp));
            assert!(rec.cache_id.is_some(), "the share also cached the document");
        });
    }

    /// A share named by a successor segment records on the chain head,
    /// the entry the cache record sits under, and leaves no entry under
    /// the segment id.
    #[test]
    fn share_by_a_successor_id_records_on_the_chain_head() {
        with_home(|home| {
            let claude = home.join(".claude");
            write_claude_session(&claude, "-test-project", "s1", "one");
            // The successor's first entry carries the predecessor's
            // sessionId (the bridge).
            std::fs::write(
                claude.join("projects/-test-project/s2.jsonl"),
                concat!(
                    r#"{"type":"user","uuid":"u-s2-0","timestamp":"2024-01-02T01:00:00Z","sessionId":"s1","cwd":"/test/project","message":{"role":"user","content":"bridge"}}"#,
                    "\n",
                    r#"{"type":"assistant","uuid":"a-s2-1","timestamp":"2024-01-02T01:00:01Z","sessionId":"s2","message":{"role":"assistant","content":"after rotation"}}"#,
                    "\n",
                ),
            )
            .unwrap();
            let doc = derive_session(ArtifactType::Claude, Some("/test/project"), "s2")
                .unwrap()
                .doc;
            let path_id = doc.single_path().unwrap().path.id.clone();
            let server = MockServer::start_sequence(vec![
                repo_409(),
                (
                    "HTTP/1.1 201 Created",
                    graph_created_json(&[(&path_id, SERVER_PATH_ID)]),
                ),
            ]);
            run_single("s2", &server.base()).unwrap();

            let manifest =
                crate::sync::load_manifest(&crate::config::config_dir().unwrap()).unwrap();
            let ids: Vec<&String> = manifest["claude"].keys().collect();
            assert_eq!(ids, ["s1"], "{:?}", manifest["claude"]);
            assert!(manifest["claude"]["s1"].cache_id.is_some());
            let remotes = load_remotes_all();
            let keys: Vec<&String> = remotes.keys().collect();
            assert_eq!(keys, ["claude"], "{remotes:?}");
            let sessions: Vec<&String> = remotes["claude"].keys().collect();
            assert_eq!(sessions, ["s1"], "{remotes:?}");
            assert_eq!(remotes["claude"]["s1"].len(), 1);
            assert!(
                remotes["claude"]["s1"]
                    .keys()
                    .next()
                    .unwrap()
                    .ends_with(SERVER_PATH_ID)
            );
        });
    }

    /// A share whose source is already current in the cache uploads the
    /// cached document and records that upload too.
    #[test]
    fn share_from_the_cache_records_the_upload() {
        with_home(|home| {
            let claude = home.join(".claude");
            write_claude_session(&claude, "-test-project", "s1", "one");
            let server = MockServer::start_sequence(vec![
                repo_409(),
                ("HTTP/1.1 201 Created", graph_created_json(&[])),
            ]);
            run_single("s1", &server.base()).unwrap();
            let rec = manifest_record("s1").unwrap();
            assert!(
                remotes_of("s1").is_empty(),
                "an older server lists no paths"
            );

            let cache_id = rec.cache_id.unwrap();
            let json =
                std::fs::read_to_string(crate::cache::cache_path(&cache_id).unwrap()).unwrap();
            let doc = toolpath::v1::Graph::from_json(&json).unwrap();
            let path_id = doc.single_path().unwrap().path.id.clone();
            let server = MockServer::start_sequence(vec![
                repo_409(),
                (
                    "HTTP/1.1 201 Created",
                    graph_created_json(&[(&path_id, SERVER_PATH_ID)]),
                ),
            ]);
            run_single("s1", &server.base()).unwrap();
            let remotes = remotes_of("s1");
            assert_eq!(remotes.len(), 1);
            assert!(remotes.keys().next().unwrap().ends_with(SERVER_PATH_ID));
        });
    }

    /// An anonymous share writes no remote record, and leaves the
    /// records already there as they were.
    #[test]
    fn anon_share_leaves_remotes_untouched() {
        with_home(|home| {
            let claude = home.join(".claude");
            write_claude_session(&claude, "-test-project", "s1", "one");
            let doc = derive_session(ArtifactType::Claude, Some("/test/project"), "s1")
                .unwrap()
                .doc;
            let path_id = doc.single_path().unwrap().path.id.clone();
            let server = MockServer::start_sequence(vec![
                repo_409(),
                (
                    "HTTP/1.1 201 Created",
                    graph_created_json(&[(&path_id, SERVER_PATH_ID)]),
                ),
            ]);
            run_single("s1", &server.base()).unwrap();
            let remotes_file = crate::config::config_dir()
                .unwrap()
                .join(crate::config::REMOTES_FILE_NAME);
            let before = std::fs::read(&remotes_file).unwrap();

            let server = MockServer::start(
                "HTTP/1.1 201 Created",
                Box::leak(graph_created_json(&[(&path_id, SERVER_PATH_ID)]).into_boxed_str()),
            );
            let args = ShareArgs {
                anon: true,
                harness: Some(Harness::Claude),
                project: Some(PathBuf::from("/test/project")),
                ..share_args()
            };
            share_explicit(
                ArtifactType::Claude,
                "s1",
                &args,
                crate::cmd_pathbase::AuthMode::Anon,
                server.base(),
            )
            .unwrap();
            assert_eq!(std::fs::read(&remotes_file).unwrap(), before);
        });
    }

    #[test]
    fn failed_share_records_nothing() {
        with_home(|home| {
            let claude = home.join(".claude");
            write_claude_session(&claude, "-test-project", "s1", "one");
            let server = MockServer::start_sequence(vec![
                repo_409(),
                (
                    "HTTP/1.1 500 Internal Server Error",
                    r#"{"error":"no"}"#.to_string(),
                ),
            ]);
            run_single("s1", &server.base()).unwrap_err();
            assert!(remotes_of("s1").is_empty());
        });
    }

    /// A Claude session of `turns` user/assistant exchanges, each reply
    /// its own message: every step but the last reply is settled.
    fn write_claude_turns(claude_dir: &Path, session: &str, turns: usize) {
        let dir = claude_dir.join("projects").join("-test-project");
        std::fs::create_dir_all(&dir).unwrap();
        let mut lines = String::new();
        let mut parent = serde_json::Value::Null;
        for i in 0..turns {
            let user = serde_json::json!({
                "type": "user", "uuid": format!("u{i}"), "parentUuid": parent,
                "sessionId": session, "timestamp": format!("2024-01-02T00:00:{:02}Z", 2 * i),
                "cwd": "/test/project",
                "message": {"role": "user", "content": format!("question {i}")},
            });
            let reply = serde_json::json!({
                "type": "assistant", "uuid": format!("a{i}"), "parentUuid": format!("u{i}"),
                "sessionId": session, "timestamp": format!("2024-01-02T00:00:{:02}Z", 2 * i + 1),
                "message": {"id": format!("msg{i}"), "role": "assistant",
                            "content": [{"type": "text", "text": format!("answer {i}")}]},
            });
            parent = serde_json::json!(format!("a{i}"));
            lines.push_str(&format!("{user}\n{reply}\n"));
        }
        std::fs::write(dir.join(format!("{session}.jsonl")), lines).unwrap();
    }

    /// Sharing a recorded session again appends its new steps, and the
    /// reply that was open, to the same graph instead of uploading a
    /// second one.
    #[test]
    fn a_repeat_share_appends_to_the_recorded_path() {
        use crate::fake_pathbase::FakePathbase;
        with_home(|home| {
            let fake = FakePathbase::start();
            let claude = home.join(".claude");
            write_claude_turns(&claude, "s1", 2);
            run_single("s1", &fake.base()).unwrap();
            let (key, first) = remotes_of("s1").into_iter().next().unwrap();
            assert_eq!(first.steps, 4);
            assert_eq!(
                fake.path_at(&key).unwrap().step_ids(),
                ["u0", "a0", "u1", "a1"]
            );

            write_claude_turns(&claude, "s1", 4);
            fake.clear_log();
            run_single("s1", &fake.base()).unwrap();
            let remotes = remotes_of("s1");
            assert_eq!(remotes.len(), 1);
            assert_eq!(remotes[&key].steps, 8);
            assert_eq!(fake.graphs().len(), 1, "no second graph");
            let writes = fake.writes();
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0].step_ids(), ["a1", "u2", "a2", "u3", "a3"]);
        });
    }

    /// An anonymous share sends the whole session, settled or not, and
    /// records nothing.
    #[test]
    fn an_anonymous_share_sends_everything_and_records_nothing() {
        with_home(|home| {
            write_claude_turns(&home.join(".claude"), "s1", 2);
            let server = MockServer::start_sequence(vec![(
                "HTTP/1.1 201 Created",
                                    r#"{"id":"fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537","url":"/u/anon/pathstash/graphs/x","repo_id":"00000000-0000-0000-0000-000000000002","toolpath_id":"t","document":{},"path_count":1,"paths":[],"visibility":"unlisted","mutability":"mutable","created_at":"2024-01-01T00:00:00Z","updated_at":"2024-01-01T00:00:00Z"}"#
                .to_string(),
            )]);
            let args = ShareArgs {
                harness: Some(Harness::Claude),
                project: Some(PathBuf::from("/test/project")),
                anon: true,
                ..share_args()
            };
            share_explicit(
                ArtifactType::Claude,
                "s1",
                &args,
                crate::cmd_pathbase::AuthMode::Anon,
                server.base(),
            )
            .unwrap();
            let req = String::from_utf8(server.request()).unwrap();
            assert!(req.contains("/api/v1/u/anon/repos/pathstash/graphs"));
            assert!(req.contains(r#""a1""#), "the open reply goes too");
            assert!(load_remotes_all().is_empty());
        });
    }
}
