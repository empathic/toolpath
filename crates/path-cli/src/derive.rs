//! Single-session derivation shared by `p import`, `share`, and the
//! other surfaces that turn one external artifact into a cached
//! toolpath document: `DerivedDoc` plus the per-provider
//! `derive_*_session` helpers and the Pathbase fetch used by
//! `p import pathbase` and `resume`.

use anyhow::Result;
use std::path::PathBuf;
use toolpath::v1::Graph;

use crate::artifact::{ArtifactRef, ArtifactType, claude_chain_stamp, stat_stamp};
use crate::cache::make_id;
use crate::config::Config;
use crate::providers;

#[derive(Debug)]
pub(crate) struct DerivedDoc {
    pub(crate) cache_id: String,
    pub(crate) doc: Graph,
    /// Identity + source stamp for the sync manifest, captured *before*
    /// the source was read (so a write racing the derive re-syncs next
    /// run). `None` for sources the manifest doesn't track (github,
    /// pathbase) and for bulk `--all` derives that no longer know
    /// per-artifact sources.
    pub(crate) provenance: Option<ArtifactRef>,
}

/// Extract the inner identifier from a graph (without source prefix).
pub(crate) fn doc_inner_id(doc: &Graph) -> String {
    doc.graph.id.clone()
}

/// Derive a single Claude conversation given an explicit project + session.
/// Used by `cmd_share` after its picker has resolved the pair; mirrors the
/// `(Some(p), Some(s), _)` arm in [`derive_claude_with_manager`].
pub(crate) fn derive_claude_session(
    config: &Config,
    project: &str,
    session: &str,
) -> Result<DerivedDoc> {
    derive_claude_session_with(&providers::claude_convo(config), project, session)
}

/// [`derive_claude_session`] against a caller-supplied manager, so sync
/// derives from the same roots it enumerated (and tests can inject a
/// fixture resolver).
pub(crate) fn derive_claude_session_with(
    manager: &toolpath_claude::ClaudeConvo,
    project: &str,
    session: &str,
) -> Result<DerivedDoc> {
    // Fingerprint the whole session chain, and key the manifest record
    // by the chain head (the rotation-stable id sync enumerates), so a
    // caller passing a successor-segment id still records the artifact
    // sync will look for.
    let (modified, size) = claude_chain_stamp(manager, project, session);
    let artifact_id = manager
        .session_chain(project, session)
        .ok()
        .and_then(|chain| chain.into_iter().next())
        .unwrap_or_else(|| session.to_string());
    // The caller's project string often comes from claude's lossy dir
    // slugs ('/', '_', '.' all collapsed); leaving it out of the derive
    // lets path.base come from the session's own recorded cwd instead.
    // The cache is the archive: always derive maximally (thinking
    // included).
    let cfg = toolpath_claude::derive::DeriveConfig {
        project_path: None,
        include_thinking: true,
    };
    let convo = manager
        .read_conversation(project, session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let mut path = toolpath_claude::derive::derive_path(&convo, &cfg);
    // Sessions whose entries carry no cwd would otherwise derive with no
    // base at all — fall back to the caller's project for those.
    if path.path.base.is_none() && project.starts_with('/') {
        path.path.base = Some(toolpath::v1::Base {
            uri: format!("file://{project}"),
            ref_str: None,
            branch: None,
        });
    }
    let cache_id = make_id(ArtifactType::Claude.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Claude,
            id: artifact_id,
            path: Some(project.to_string()),
            modified,
            size,
        }),
    })
}

/// Derive a single Gemini conversation given an explicit project + session.
pub(crate) fn derive_gemini_session(
    config: &Config,
    project: &str,
    session: &str,
) -> Result<DerivedDoc> {
    derive_gemini_session_with(&providers::gemini_convo(config), project, session)
}

/// [`derive_gemini_session`] against a caller-supplied manager.
pub(crate) fn derive_gemini_session_with(
    manager: &toolpath_gemini::GeminiConvo,
    project: &str,
    session: &str,
) -> Result<DerivedDoc> {
    let entry = manager
        .resolver()
        .list_session_entries(project)
        .ok()
        .and_then(|entries| {
            entries
                .into_iter()
                .find(|e| e.id == session || e.session_uuid.as_deref() == Some(session))
        });
    let (artifact_id, (modified, size)) = match &entry {
        Some(e) => (
            e.session_uuid.clone().unwrap_or_else(|| e.id.clone()),
            stat_stamp(&e.path),
        ),
        None => (session.to_string(), (None, None)),
    };
    // Maximal ingest: thinking is always derived into the cache.
    let cfg = toolpath_gemini::derive::DeriveConfig {
        project_path: Some(project.to_string()),
        include_thinking: true,
    };
    let convo = manager
        .read_conversation(project, session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let path = toolpath_gemini::derive::derive_path(&convo, &cfg);
    let cache_id = make_id(ArtifactType::Gemini.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Gemini,
            id: artifact_id,
            path: Some(project.to_string()),
            modified,
            size,
        }),
    })
}

/// Derive a single Codex session given an explicit session id.
pub(crate) fn derive_codex_session(config: &Config, session: &str) -> Result<DerivedDoc> {
    derive_codex_session_with(&providers::codex_convo(config), session)
}

/// [`derive_codex_session`] against a caller-supplied manager.
pub(crate) fn derive_codex_session_with(
    manager: &toolpath_codex::CodexConvo,
    session: &str,
) -> Result<DerivedDoc> {
    let file = manager.resolver().find_rollout_file(session).ok();
    let (modified, size) = file.as_deref().map(stat_stamp).unwrap_or((None, None));
    let artifact_id = file
        .as_deref()
        .and_then(|f| f.file_stem())
        .and_then(|stem| stem.to_str())
        .map(|stem| toolpath_codex::session_id_from_stem(stem).to_string())
        .unwrap_or_else(|| session.to_string());
    let config = toolpath_codex::derive::DeriveConfig { project_path: None };
    let s = manager
        .read_session(session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let path = toolpath_codex::derive::derive_path(&s, &config);
    let cache_id = make_id(ArtifactType::Codex.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Codex,
            id: artifact_id,
            path: None,
            modified,
            size,
        }),
    })
}

/// Derive a single Copilot session given an explicit session id.
pub(crate) fn derive_copilot_session(config: &Config, session: &str) -> Result<DerivedDoc> {
    derive_copilot_session_with(&providers::copilot_convo(config), session)
}

/// [`derive_copilot_session`] against a caller-supplied manager.
pub(crate) fn derive_copilot_session_with(
    manager: &toolpath_copilot::CopilotConvo,
    session: &str,
) -> Result<DerivedDoc> {
    let (modified, size) = manager
        .resolver()
        .events_file(session)
        .map(|p| stat_stamp(&p))
        .unwrap_or((None, None));
    let config = toolpath_copilot::derive::DeriveConfig { project_path: None };
    let s = manager
        .read_session(session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let path = toolpath_copilot::derive::derive_path(&s, &config);
    let cache_id = make_id(ArtifactType::Copilot.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Copilot,
            id: session.to_string(),
            path: None,
            modified,
            size,
        }),
    })
}

/// Validate an operator-supplied Amp thread id before it reaches the `amp`
/// subprocess argv (a value starting with `-` would parse as a flag there).
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn ensure_amp_thread_id(session: &str) -> Result<()> {
    if !toolpath_amp::is_thread_id(session) {
        anyhow::bail!(
            "'{session}' does not look like an Amp thread id (T-<uuid>); \
             refusing to pass it to the amp CLI"
        );
    }
    Ok(())
}

/// Derive a single Amp thread given its full thread ID.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn derive_amp_session_with(
    manager: &toolpath_amp::AmpConvo,
    session: &str,
) -> Result<DerivedDoc> {
    ensure_amp_thread_id(session)?;
    let config = toolpath_amp::derive::DeriveConfig { project_path: None };
    let s = manager
        .read_session(session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let path = toolpath_amp::derive::derive_path(&s, &config);
    if path.steps.is_empty() {
        anyhow::bail!("thread {session} has no messages (nothing to import)");
    }
    let cache_id = make_id(ArtifactType::Amp.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        // Amp threads are server-authoritative: there is no local file to
        // stat, so no stat-level fingerprint can vouch for freshness and
        // the manifest doesn't track them (like git). `p import amp` and
        // `share` re-derive on every invocation.
        provenance: None,
    })
}

/// Derive a single opencode session given an explicit session id.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn derive_opencode_session(
    config: &Config,
    session: &str,
    no_snapshot_diffs: bool,
) -> Result<DerivedDoc> {
    derive_opencode_session_with(
        &providers::opencode_convo(config),
        session,
        no_snapshot_diffs,
    )
}

/// [`derive_opencode_session`] against a caller-supplied manager.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn derive_opencode_session_with(
    manager: &toolpath_opencode::OpencodeConvo,
    session: &str,
    no_snapshot_diffs: bool,
) -> Result<DerivedDoc> {
    // Either schema: current opencode writes `session_v2`, older wrote
    // `session`.
    let modified = manager
        .io()
        .read_metadata(session)
        .ok()
        .and_then(|m| m.last_activity);
    let config = toolpath_opencode::derive::DeriveConfig {
        no_snapshot_diffs,
        ..Default::default()
    };
    let path = toolpath_opencode::derive::derive_session(manager, session, &config)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let cache_id = make_id(ArtifactType::Opencode.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Opencode,
            id: session.to_string(),
            path: None,
            modified,
            size: None,
        }),
    })
}

/// Derive a single cursor composer given an explicit composer id.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn derive_cursor_session(config: &Config, session: &str) -> Result<DerivedDoc> {
    derive_cursor_session_with(&providers::cursor_convo(config), session)
}

/// [`derive_cursor_session`] against a caller-supplied manager.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn derive_cursor_session_with(
    manager: &toolpath_cursor::CursorConvo,
    session: &str,
) -> Result<DerivedDoc> {
    let modified = manager
        .io()
        .read_composer_headers()
        .ok()
        .and_then(|h| {
            h.all_composers
                .into_iter()
                .find(|c| c.composer_id == session)
        })
        .and_then(|c| c.last_updated_at_utc());
    let s = manager
        .read_session(session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let cfg = toolpath_cursor::DeriveConfig::default();
    let path = toolpath_cursor::derive_path(&s, &cfg);
    let cache_id = make_id(ArtifactType::Cursor.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Cursor,
            id: session.to_string(),
            path: None,
            modified,
            size: None,
        }),
    })
}

/// Derive a single Vibe session given an explicit session id.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn derive_vibe_session(config: &Config, session: &str) -> Result<DerivedDoc> {
    derive_vibe_session_with(&providers::vibe_convo(config), session)
}

/// [`derive_vibe_session`] against a caller-supplied manager.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn derive_vibe_session_with(
    manager: &toolpath_vibe::VibeConvo,
    session: &str,
) -> Result<DerivedDoc> {
    // Stamp taken before the log is read, so a write racing the
    // derive re-syncs next run.
    let meta = manager
        .session_meta(session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let modified = meta.updated_at();
    let loaded = manager
        .read_session(&meta.id)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let cfg = toolpath_vibe::DeriveConfig::default();
    let path = toolpath_vibe::derive_path(&loaded, &cfg);
    if path.steps.is_empty() {
        anyhow::bail!("Vibe session {session} has no steps");
    }
    let cache_id = make_id(ArtifactType::Vibe.name(), &path.path.id);
    Ok(DerivedDoc {
        cache_id,
        doc: Graph::from_path(path),
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Vibe,
            id: meta.id,
            path: None,
            modified,
            size: None,
        }),
    })
}

/// Derive a single Pi session given an explicit project + session.
pub(crate) fn derive_pi_session(
    config: &Config,
    project: &str,
    session: &str,
    base: Option<PathBuf>,
) -> Result<DerivedDoc> {
    derive_pi_session_with(
        &providers::pi_convo(config, base.as_deref()),
        project,
        session,
    )
}

/// [`derive_pi_session`] against a caller-supplied manager.
pub(crate) fn derive_pi_session_with(
    manager: &toolpath_pi::PiConvo,
    project: &str,
    session: &str,
) -> Result<DerivedDoc> {
    let file = toolpath_pi::reader::list_session_files(manager.resolver(), project)
        .ok()
        .and_then(|files| {
            files.into_iter().find(|f| {
                toolpath_pi::reader::peek_header(f).is_ok_and(|h| h.id == session)
                    || f.file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|stem| stem.split_once('_'))
                        .is_some_and(|(_, rest)| rest == session)
            })
        });
    let (modified, size) = file.as_deref().map(stat_stamp).unwrap_or((None, None));
    let artifact_id = session.to_string();
    let config = toolpath_pi::DeriveConfig::default();
    let session = manager
        .read_session(project, session)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let doc = Graph::from_path(toolpath_pi::derive::derive_path(&session, &config));
    let cache_id = make_id(ArtifactType::Pi.name(), &doc_inner_id(&doc));
    Ok(DerivedDoc {
        cache_id,
        doc,
        provenance: Some(ArtifactRef {
            artifact_type: ArtifactType::Pi,
            id: artifact_id,
            path: Some(project.to_string()),
            modified,
            size,
        }),
    })
}

/// Fetch a Pathbase ref (`https://host/u/owner/repos/repo/graphs/<uuid>`
/// URL or bare `owner/repo/<uuid>` triple) and parse it as a toolpath
/// document. Used by `path import pathbase` and `path resume <url>`.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn pathbase_fetch_to_doc(target: &str, url_flag: Option<&str>) -> Result<DerivedDoc> {
    use crate::cmd_pathbase::{
        credentials_path, graphs_download, load_session_for, resolve_session_url,
    };

    let (base, ref_) = parse_pathbase_ref(target, url_flag)?;
    let base_url = base.unwrap_or_else(|| resolve_session_url(None));
    // Only this server's login: another server's token is never sent.
    let stored = load_session_for(&credentials_path()?, &base_url)?;

    let token = stored.as_ref().map(|s| s.token.as_str());

    let PathRef {
        owner, repo, id, ..
    } = ref_;
    let body = graphs_download(&base_url, token, &owner, &repo, &id)?;
    let cache_id = crate::cache::pathbase_cache_id(&owner, &repo, &id);
    let doc = Graph::from_json(&body)
        .map_err(|e| anyhow::anyhow!("server returned a non-toolpath document: {e}"))?;
    Ok(DerivedDoc {
        cache_id,
        doc,
        provenance: None,
    })
}

/// What the user pointed at on the import side. Pathbase 1.1+
/// addresses graphs by UUID, so `id` is always a parseable UUID string;
/// `parse_pathbase_ref` rejects non-UUID trailing segments.
#[cfg(not(target_os = "emscripten"))]
#[derive(Debug, PartialEq)]
pub(crate) struct PathRef {
    pub(crate) owner: String,
    pub(crate) repo: String,
    pub(crate) id: String,
    /// The path within the graph, when the ref was a path's API URL.
    pub(crate) path: Option<String>,
}

/// Parse a positional ref for `path import pathbase`. Returns `(override_base, ref)`.
///
/// Accepted shapes (trailing identifier must be a UUID):
/// - Full URL: `https://host/u/<owner>/repos/<repo>/graphs/<uuid>` —
///   host overrides the server URL. Also accepts a path's API URL
///   (`https://host/api/v1/u/<owner>/repos/<repo>/graphs/<uuid>/paths/<uuid>`), the older
///   `https://host/<owner>/<repo>/{paths|graphs}/<uuid>` shape and the
///   short `https://host/<owner>/<repo>/<uuid>` form.
/// - `<owner>/<repo>/<uuid>` — bare triple, used with `--url` or the
///   stored session.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn parse_pathbase_ref(
    target: &str,
    url_flag: Option<&str>,
) -> Result<(Option<String>, PathRef)> {
    use crate::cmd_pathbase::resolve_url;

    let scheme = if target.starts_with("https://") {
        Some("https://")
    } else if target.starts_with("http://") {
        Some("http://")
    } else {
        None
    };

    if let Some(scheme) = scheme {
        let rest = &target[scheme.len()..];
        let (host, path) = match rest.split_once('/') {
            Some((h, p)) => (h, p),
            None => anyhow::bail!("URL has no path segments: {target}"),
        };
        if host.is_empty() {
            anyhow::bail!("URL is missing a host: {target}");
        }
        let path = path.split(['?', '#']).next().unwrap_or("");
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let triple = extract_triple(&segs).ok_or_else(|| {
            anyhow::anyhow!("expected URL ending in /<owner>/<repo>/graphs/<uuid> (got {target})")
        })?;
        Ok((Some(format!("{scheme}{host}")), triple))
    } else {
        let base = url_flag.map(|u| resolve_url(Some(u.to_string())));
        let segs: Vec<&str> = target.split('/').filter(|s| !s.is_empty()).collect();
        let triple = extract_triple(&segs)
            .ok_or_else(|| anyhow::anyhow!("expected `<owner>/<repo>/<uuid>`, got `{target}`"))?;
        Ok((base, triple))
    }
}

/// Pull (owner, repo, uuid) from a slash-split URL path. Accepts all of:
///
/// - `/api/v1/u/<owner>/repos/<repo>/graphs/<uuid>/paths/<uuid>` — a
///   path's API resource URL, the key a `sync::RemoteRecord` sits
///   under; the last uuid is the path's.
/// - `/u/<owner>/repos/<repo>/graphs/<uuid>` — current canonical form.
/// - `/<owner>/<repo>/{paths|graphs}/<uuid>` — short SvelteKit route.
/// - `/<owner>/<repo>/<uuid>` — bare triple.
///
/// The trailing segment must parse as a UUID (the only addressing
/// scheme Pathbase 1.1+ accepts for graphs). In the short and bare
/// forms neither owner nor repo may be a route keyword or a UUID, so a
/// longer URL that matches none of the forms is rejected rather than
/// read with route segments as names.
#[cfg(not(target_os = "emscripten"))]
fn extract_triple(segs: &[&str]) -> Option<PathRef> {
    let is_uuid = |s: &str| uuid::Uuid::parse_str(s).is_ok();
    let is_name =
        |s: &str| !s.is_empty() && !matches!(s, "u" | "repos" | "graphs" | "paths") && !is_uuid(s);
    let n = segs.len();
    if n < 3 || !is_uuid(segs[n - 1]) {
        return None;
    }
    let at = |i: usize, keyword: &str| n >= i && segs[n - i] == keyword;

    let (owner, repo, id, path) = if at(8, "u")
        && at(6, "repos")
        && at(4, "graphs")
        && at(2, "paths")
        && is_uuid(segs[n - 3])
    {
        (segs[n - 7], segs[n - 5], segs[n - 3], Some(segs[n - 1]))
    } else if at(6, "u") && at(4, "repos") && at(2, "graphs") {
        (segs[n - 5], segs[n - 3], segs[n - 1], None)
    } else if (at(2, "paths") || at(2, "graphs")) && n >= 4 {
        (segs[n - 4], segs[n - 3], segs[n - 1], None)
    } else {
        (segs[n - 3], segs[n - 2], segs[n - 1], None)
    };

    if !is_name(owner) || !is_name(repo) {
        return None;
    }
    Some(PathRef {
        owner: owner.to_string(),
        repo: repo.to_string(),
        id: id.to_string(),
        path: path.map(str::to_string),
    })
}

#[cfg(all(test, not(target_os = "emscripten")))]
mod tests {
    use super::*;

    const UUID: &str = "fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537";

    #[test]
    #[cfg(not(target_os = "emscripten"))]
    fn derive_amp_rejects_malformed_thread_ids() {
        // The id goes straight into the `amp` subprocess argv, where a
        // leading `-` would parse as a flag.
        let manager = toolpath_amp::AmpConvo::with_fetcher(std::sync::Arc::new(
            toolpath_amp::DirFetcher::new("/nonexistent"),
        ));
        let err = match derive_amp_session_with(&manager, "--help") {
            Err(e) => e,
            Ok(_) => panic!("malformed id must be rejected"),
        };
        assert!(err.to_string().contains("thread id"), "actual: {err}");
    }

    #[test]
    #[cfg(not(target_os = "emscripten"))]
    fn derive_amp_rejects_empty_threads() {
        // A fresh `amp threads new` thread exports with no messages —
        // importing it would cache a stepless document.
        let t = tempfile::tempdir().unwrap();
        let id = "T-019fa111-aaaa-7bbb-8ccc-ddddeeee0001";
        std::fs::write(
            t.path().join(format!("{id}.json")),
            format!(r#"{{"id":"{id}"}}"#),
        )
        .unwrap();
        let manager = toolpath_amp::AmpConvo::with_fetcher(std::sync::Arc::new(
            toolpath_amp::DirFetcher::new(t.path()),
        ));
        let err = match derive_amp_session_with(&manager, id) {
            Err(e) => e,
            Ok(_) => panic!("empty thread must be rejected"),
        };
        assert!(err.to_string().contains("no messages"), "actual: {err}");
    }

    #[test]
    fn parse_pathbase_ref_full_url_canonical_form() {
        let url = format!("https://pathbase.dev/u/alex/repos/pathstash/graphs/{UUID}");
        let (base, ref_) = parse_pathbase_ref(&url, None).unwrap();
        assert_eq!(base.as_deref(), Some("https://pathbase.dev"));
        assert_eq!(
            ref_,
            PathRef {
                owner: "alex".into(),
                repo: "pathstash".into(),
                id: UUID.into(),
                path: None,
            }
        );
    }

    #[test]
    fn parse_pathbase_ref_bare_triple_with_url_flag() {
        let target = format!("alex/pathstash/{UUID}");
        let (base, ref_) = parse_pathbase_ref(&target, Some("https://other.example/")).unwrap();
        assert_eq!(base.as_deref(), Some("https://other.example"));
        assert_eq!(
            ref_,
            PathRef {
                owner: "alex".into(),
                repo: "pathstash".into(),
                id: UUID.into(),
                path: None,
            }
        );
    }

    #[test]
    fn parse_pathbase_ref_bare_triple_no_flag() {
        let target = format!("alex/pathstash/{UUID}");
        let (base, ref_) = parse_pathbase_ref(&target, None).unwrap();
        assert_eq!(base, None);
        assert_eq!(
            ref_,
            PathRef {
                owner: "alex".into(),
                repo: "pathstash".into(),
                id: UUID.into(),
                path: None,
            }
        );
    }

    #[test]
    fn parse_pathbase_ref_url_with_trailing_slash() {
        let url = format!("https://pathbase.dev/alex/pathstash/{UUID}/");
        let (base, ref_) = parse_pathbase_ref(&url, None).unwrap();
        assert_eq!(base.as_deref(), Some("https://pathbase.dev"));
        assert_eq!(ref_.id, UUID);
    }

    #[test]
    fn parse_pathbase_ref_short_route_with_graphs_delimiter() {
        let url = format!("https://pathbase.dev/alex/pathstash/graphs/{UUID}");
        let (_, ref_) = parse_pathbase_ref(&url, None).unwrap();
        assert_eq!(
            ref_,
            PathRef {
                owner: "alex".into(),
                repo: "pathstash".into(),
                id: UUID.into(),
                path: None,
            }
        );
    }

    #[test]
    fn parse_pathbase_ref_legacy_paths_delimiter_still_parses() {
        // Pre-1.1 share URLs used `/<owner>/<repo>/paths/<id>`. Keep
        // parsing them for back-compat — `id` still has to be a UUID
        // because that's the only addressing scheme the new server
        // understands; legacy slug-style refs no longer resolve.
        let url = format!("https://pathbase.dev/anon/pathstash/paths/{UUID}");
        let (_, ref_) = parse_pathbase_ref(&url, None).unwrap();
        assert_eq!(
            ref_,
            PathRef {
                owner: "anon".into(),
                repo: "pathstash".into(),
                id: UUID.into(),
                path: None,
            }
        );
    }

    #[test]
    fn parse_pathbase_ref_rejects_non_uuid_trailing_segment() {
        // Pathbase 1.1+ addresses graphs by UUID; a slug-style ref
        // can no longer be resolved, so fail at the parse step.
        assert!(parse_pathbase_ref("alex/pathstash/my-path", None).is_err());
        assert!(parse_pathbase_ref("https://pathbase.dev/alex/pathstash/my-path", None).is_err());
    }

    #[test]
    fn parse_pathbase_ref_rejects_too_few_segments() {
        assert!(parse_pathbase_ref("https://pathbase.dev/just-one", None).is_err());
        assert!(parse_pathbase_ref("just/two", None).is_err());
    }

    const PATH_UUID: &str = "22222222-2222-2222-2222-222222222222";

    #[test]
    fn parse_pathbase_ref_reads_a_path_api_url() {
        let url = format!(
            "https://pathbase.dev/api/v1/u/alex/repos/pathstash/graphs/{UUID}/paths/{PATH_UUID}"
        );
        let (base, ref_) = parse_pathbase_ref(&url, None).unwrap();
        assert_eq!(base.as_deref(), Some("https://pathbase.dev"));
        assert_eq!(
            ref_,
            PathRef {
                owner: "alex".into(),
                repo: "pathstash".into(),
                id: UUID.into(),
                path: Some(PATH_UUID.into()),
            }
        );
    }

    /// The record key `remote_path_url` builds reads back as the parts
    /// it was built from.
    #[test]
    fn parse_pathbase_ref_round_trips_remote_path_url() {
        let graph: uuid::Uuid = UUID.parse().unwrap();
        let path: uuid::Uuid = PATH_UUID.parse().unwrap();
        let key = crate::cmd_pathbase::remote_path_url(
            "HTTPS://Pathbase.dev/",
            "alex",
            "pathstash",
            &graph,
            &path,
        );
        let (base, ref_) = parse_pathbase_ref(&key, None).unwrap();
        assert_eq!(base.as_deref(), Some("https://pathbase.dev"));
        assert_eq!(
            ref_,
            PathRef {
                owner: "alex".into(),
                repo: "pathstash".into(),
                id: UUID.into(),
                path: Some(PATH_UUID.into()),
            }
        );
    }

    /// A graph-then-path URL in no accepted form is rejected, not read
    /// with `graphs` as the owner and the graph id as the repo.
    #[test]
    fn parse_pathbase_ref_rejects_route_segments_as_names() {
        for url in [
            format!("https://pathbase.dev/u/alex/pathstash/graphs/{UUID}/paths/{PATH_UUID}"),
            format!("https://pathbase.dev/alex/graphs/{UUID}"),
            format!("https://pathbase.dev/alex/{UUID}/{PATH_UUID}"),
        ] {
            assert!(parse_pathbase_ref(&url, None).is_err(), "{url}");
        }
    }

    #[test]
    #[cfg(not(target_os = "emscripten"))]
    fn pathbase_fetch_to_doc_url_input() {
        let _env = crate::config::FakeCredentials::new();
        use crate::cmd_pathbase::tests::MockServer;
        let body = r#"{"graph":{"id":"g1"},"paths":[{"path":{"id":"p1","head":"s1"},"steps":[{"step":{"id":"s1","actor":"agent:claude-code","timestamp":"2026-01-01T00:00:00Z"},"change":{}}]}]}"#;
        let server = MockServer::start("HTTP/1.1 200 OK", body);
        let url = format!("{}/u/alex/repos/pathstash/graphs/{UUID}", server.base());

        let derived = pathbase_fetch_to_doc(&url, None).unwrap();

        assert_eq!(derived.cache_id, format!("pathbase-alex-pathstash-{UUID}"));
        assert!(derived.doc.into_single_path().is_some());
    }

    /// A session only opencode's current schema (`session_v2`) holds is
    /// listed, so it must derive: through the view, not the older tables.
    #[cfg(not(target_os = "emscripten"))]
    #[test]
    fn an_opencode_session_in_the_current_schema_derives() {
        let temp = tempfile::TempDir::new().unwrap();
        let data = temp.path().join("opencode");
        std::fs::create_dir_all(&data).unwrap();
        let conn = rusqlite::Connection::open(data.join("opencode.db")).unwrap();
        let ddl = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../toolpath-opencode/tests/fixtures/current_schema.sql"),
        )
        .unwrap();
        conn.execute_batch(&ddl).unwrap();
        conn.execute_batch(
            r#"INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('proj', '/w', 1, 1, '[]');
               INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
                 VALUES ('ses_v2', 'proj', 's', '/w', 'Current', '2.0.0', 1000, 2000);
               INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                 VALUES ('msg_1', 'ses_v2', 'user', 1, 1000, 1000, '{"text":"hi","files":[],"agents":[],"skills":[],"time":{"created":1000}}');
               INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                 VALUES ('msg_2', 'ses_v2', 'assistant', 2, 1100, 1100, '{"agent":"build","model":{"id":"m","providerID":"p"},"content":[],"time":{"created":1100}}');
               INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data)
                 VALUES ('msg_2', 'ses_v2', 0, 'text', 1100, 1100, '{"type":"text","text":"hello"}');"#,
        )
        .unwrap();
        let manager = toolpath_opencode::OpencodeConvo::with_resolver(
            toolpath_opencode::PathResolver::new()
                .with_home(temp.path())
                .with_data_dir(&data),
        );
        let listed: Vec<String> = manager
            .io()
            .list_session_metadata(None)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(listed, ["ses_v2"]);
        let derived = derive_opencode_session_with(&manager, "ses_v2", false).unwrap();
        let path = derived.doc.into_single_path().unwrap();
        assert_eq!(path.steps.len(), 2);
        assert_eq!(
            path.meta.as_ref().and_then(|m| m.title.as_deref()),
            Some("opencode session: Current")
        );
        assert!(derived.provenance.unwrap().modified.is_some());
    }
}
