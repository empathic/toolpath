//! Projection of a document into an Amp thread.

use anyhow::{Context, Result};

/// Build an Amp [`ThreadExport`](toolpath_amp::ThreadExport) from `path`,
/// rooted at `project_dir` with a fresh placeholder thread id.
///
/// This is the **full-fidelity structural projection**, and it is what
/// `p export amp --output` emits. It is not itself resumable: Amp threads
/// are server-authoritative and there is no import path for a document, so
/// [`project_amp`] creates a real thread and seeds it with a rendered
/// transcript instead, recording this document alongside it. The
/// placeholder id here is replaced by the server-assigned one whenever a
/// thread is actually created. See
/// `docs/agents/formats/amp/writing-compatible.md`.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn build_amp_session(
    path: &toolpath::v1::Path,
    project_dir: Option<&std::path::Path>,
) -> Result<toolpath_amp::ThreadExport> {
    use toolpath_convo::ConversationProjector;
    let mut view = toolpath_convo::extract_conversation(path);
    if let Some(project_dir) = project_dir {
        // Rooting at the resume directory: the created thread genuinely
        // lives there.
        let project_dir = std::fs::canonicalize(project_dir)
            .with_context(|| format!("resolve project path {}", project_dir.display()))?;
        let base = view.base.get_or_insert_with(Default::default);
        base.working_dir = Some(project_dir.to_string_lossy().to_string());
    }
    // No target dir (`--output`/stdout): keep the source view's recorded
    // working_dir — the offline document must not claim the session ran in
    // whatever directory the command happened to be typed in.

    toolpath_amp::AmpProjector::new()
        .project(&view)
        .map_err(|e| anyhow::anyhow!("Projection failed: {}", e))
}

/// Project `path` into a fresh, resumable Amp thread rooted at
/// `project_dir`, returning the server-assigned thread id. Only ever
/// creates new threads — never touches existing ones.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn project_amp(
    path: &toolpath::v1::Path,
    project_dir: &std::path::Path,
) -> Result<String> {
    project_amp_with(
        path,
        project_dir,
        &toolpath_amp::CliWriter::new().with_cwd(project_dir),
    )
}

/// [`project_amp`] with an injectable writer, so tests exercise the whole
/// path without creating real threads or spending credits.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn project_amp_with(
    path: &toolpath::v1::Path,
    project_dir: &std::path::Path,
    writer: &dyn toolpath_amp::ThreadWriter,
) -> Result<String> {
    let export = build_amp_session(path, Some(project_dir))?;
    let transcript = amp_rehydration_transcript(path);
    write_into_amp_project(&export, &transcript, writer)
}

/// Render the document as the Markdown transcript that seeds the new
/// thread. Full detail: the resumed model should see the diffs, not just
/// file names.
#[cfg(not(target_os = "emscripten"))]
fn amp_rehydration_transcript(path: &toolpath::v1::Path) -> String {
    let doc = toolpath::v1::Graph::from_path(path.clone());
    let md = toolpath_md::render(
        &doc,
        &toolpath_md::RenderOptions {
            detail: toolpath_md::Detail::Full,
            front_matter: false,
        },
    );
    toolpath_amp::rehydration_prompt(&md)
}

/// Land a projected thread into a real, resumable Amp thread.
///
/// Amp threads are server-authoritative and Amp's own thread-import call is
/// a Rivet actor fetch behind a websocket-token handshake, which is not
/// reachable with a plain HTTP request (the REST-looking path answers
/// `201 Created` and creates nothing — see
/// `docs/agents/formats/amp/writing-compatible.md`). So the writer uses the
/// first-party CLI instead, in two documented steps:
///
/// 1. `amp threads new` — creates an empty thread server-side (no model
///    turn, so no credits) and returns the id the server assigned. Only
///    ever creates fresh threads.
/// 2. `amp threads continue <id> -x <rehydration prompt>` — one execute
///    turn that lands the prior session's transcript in the thread.
///
/// **Fidelity caveat:** this transfers *context*, not native tool blocks.
/// Amp exposes no first-party way to inject assistant/tool structure into a
/// thread, so the resumed session carries the prior work as a Markdown
/// transcript the model reads. Enough to reason about that work; not
/// byte-level provenance. The full-fidelity projection is still written to
/// disk alongside, and is what `--output` emits.
#[cfg(not(target_os = "emscripten"))]
fn write_into_amp_project(
    export: &toolpath_amp::ThreadExport,
    transcript: &str,
    writer: &dyn toolpath_amp::ThreadWriter,
) -> Result<String> {
    // Everything fallible and local happens BEFORE the irreversible
    // server-side create, so a failure here can't strand an empty thread on
    // the user's account.
    let dir = crate::config::config_dir()?.join("amp-projected");
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Projected threads hold whole conversations and diffs — same
        // sensitivity as ~/.toolpath/documents, so the same 0700/0600.
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let json = serde_json::to_string_pretty(export)?;

    eprintln!(
        "Creating a new Amp thread and seeding it with {} messages of prior context.",
        export.messages.len()
    );
    eprintln!("  (this runs one billed agent turn on your Amp account)");
    let thread_id = writer
        .create_thread()
        .map_err(|e| anyhow::anyhow!("`amp threads new` failed: {}", e))?;
    // Print the id immediately: from here on the thread exists, and a later
    // failure must not leave it unfindable.
    eprintln!("Created Amp thread {thread_id}");

    // Record the full-fidelity projection under the REAL thread id, so the
    // artifact and the live thread are the same session. INSERT-only: the
    // id is freshly server-assigned, so an existing file would mean a
    // collision — refuse rather than overwrite.
    let artifact = dir.join(format!("{thread_id}.json"));
    let record = serde_json::to_string_pretty(&{
        let mut r: serde_json::Value = serde_json::from_str(&json)?;
        r["id"] = serde_json::Value::String(thread_id.clone());
        r
    })?;
    use std::io::Write;
    let mut f = std::fs::File::create_new(&artifact)
        .with_context(|| format!("create {} (id collision?)", artifact.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    f.write_all(record.as_bytes())
        .and_then(|_| f.write_all(b"\n"))
        .with_context(|| format!("write {}", artifact.display()))?;

    writer
        .send_message(&thread_id, transcript)
        .map_err(|e| anyhow::anyhow!("seeding thread {}: {}", thread_id, e))?;

    eprintln!("  context transferred (rendered transcript; not native tool blocks)");
    eprintln!("  projection recorded → {}", artifact.display());
    eprintln!("Resume with:  amp threads continue {thread_id}");
    Ok(thread_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::test_support::make_convo_path;

    /// Records what the writer was asked to do, without touching Amp.
    #[derive(Debug, Default)]
    struct FakeAmpWriter {
        created: std::sync::Mutex<usize>,
        sent: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl toolpath_amp::ThreadWriter for FakeAmpWriter {
        fn create_thread(&self) -> toolpath_amp::Result<String> {
            let mut n = self.created.lock().unwrap();
            *n += 1;
            Ok(format!("T-fake-{n}"))
        }
        fn send_message(&self, thread_id: &str, message: &str) -> toolpath_amp::Result<()> {
            self.sent
                .lock()
                .unwrap()
                .push((thread_id.to_string(), message.to_string()));
            Ok(())
        }
    }

    /// A writer that fails the way the real CLI does when the account is
    /// out of credits or rate limited.
    #[derive(Debug)]
    struct FailingAmpWriter {
        fail_on_create: bool,
        created: std::sync::Mutex<Vec<String>>,
    }

    impl toolpath_amp::ThreadWriter for FailingAmpWriter {
        fn create_thread(&self) -> toolpath_amp::Result<String> {
            if self.fail_on_create {
                return Err(toolpath_amp::ConvoError::AmpCliFailed {
                    command: "amp threads new".into(),
                    stderr: "out of credits".into(),
                });
            }
            let id = "T-fail-1".to_string();
            self.created.lock().unwrap().push(id.clone());
            Ok(id)
        }
        fn send_message(&self, _thread_id: &str, _message: &str) -> toolpath_amp::Result<()> {
            Err(toolpath_amp::ConvoError::AmpCliFailed {
                command: "amp threads continue".into(),
                stderr: "rate limited".into(),
            })
        }
    }

    fn with_config_dir<T>(dir: &std::path::Path, f: impl FnOnce() -> T) -> T {
        let _g = crate::config::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prior = std::env::var_os("TOOLPATH_CONFIG_DIR");
        unsafe {
            std::env::set_var("TOOLPATH_CONFIG_DIR", dir);
        }
        let out = f();
        unsafe {
            match prior {
                Some(v) => std::env::set_var("TOOLPATH_CONFIG_DIR", v),
                None => std::env::remove_var("TOOLPATH_CONFIG_DIR"),
            }
        }
        out
    }

    /// A failure to create must not write an artifact, and a failure to
    /// seed must surface — never be reported as a successful resume.
    #[test]
    fn project_amp_surfaces_writer_failures() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let path = make_convo_path("amp://T-src");

        // 1. create fails → no thread, no artifact, clear error.
        let config = temp.path().join("cfg1");
        let w = FailingAmpWriter {
            fail_on_create: true,
            created: Default::default(),
        };
        let err = with_config_dir(&config, || project_amp_with(&path, &cwd, &w)).unwrap_err();
        assert!(err.to_string().contains("out of credits"), "{err}");
        let projected = config.join("amp-projected");
        assert!(
            !projected.exists() || std::fs::read_dir(&projected).unwrap().next().is_none(),
            "no artifact may be recorded when no thread was created"
        );

        // 2. seeding fails → error names the thread so it can be found.
        let config2 = temp.path().join("cfg2");
        let w2 = FailingAmpWriter {
            fail_on_create: false,
            created: Default::default(),
        };
        let err = with_config_dir(&config2, || project_amp_with(&path, &cwd, &w2)).unwrap_err();
        let s = err.to_string();
        assert!(s.contains("rate limited"), "{s}");
        assert!(
            s.contains("T-fail-1"),
            "error must name the created thread: {s}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn projected_amp_artifacts_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("toolpath");
        let cwd = temp.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let writer = FakeAmpWriter::default();
        let id = with_config_dir(&config, || {
            project_amp_with(&make_convo_path("amp://T-src"), &cwd, &writer)
        })
        .unwrap();

        let dir = config.join("amp-projected");
        let artifact = dir.join(format!("{id}.json"));
        // Conversations and diffs — same sensitivity as ~/.toolpath/documents.
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&artifact).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn project_amp_returns_session_id_and_writes_artifact() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("toolpath");
        let cwd = temp.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();

        let path = make_convo_path("amp://T-original-thread");
        let writer = FakeAmpWriter::default();

        let _g = crate::config::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prior_config = std::env::var_os("TOOLPATH_CONFIG_DIR");
        unsafe {
            std::env::set_var("TOOLPATH_CONFIG_DIR", &config);
        }
        let result = project_amp_with(&path, &cwd, &writer);
        unsafe {
            match prior_config {
                Some(v) => std::env::set_var("TOOLPATH_CONFIG_DIR", v),
                None => std::env::remove_var("TOOLPATH_CONFIG_DIR"),
            }
        }

        let id = result.expect("project_amp should succeed");
        // The id comes from the server (here, the fake), never minted
        // locally — Amp only resumes ids it assigned.
        assert_eq!(id, "T-fake-1");
        assert_ne!(id, "T-original-thread", "never reuses the source thread");

        // One thread created, one seeding message sent to exactly that id.
        assert_eq!(*writer.created.lock().unwrap(), 1);
        let sent = writer.sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "exactly one seeding turn");
        assert_eq!(sent[0].0, id);
        assert!(
            sent[0].1.contains("BEGIN TRANSCRIPT"),
            "seeding message carries the rehydration transcript"
        );
        assert!(
            sent[0].1.contains("hello"),
            "transcript includes the prior conversation text"
        );

        // The full-fidelity projection is recorded under the real id.
        let artifact = config.join("amp-projected").join(format!("{id}.json"));
        assert!(artifact.exists(), "projected artifact missing");
        let export: toolpath_amp::ThreadExport =
            serde_json::from_str(&std::fs::read_to_string(&artifact).unwrap()).unwrap();
        assert_eq!(export.id, id, "artifact keyed on the live thread id");
        assert_eq!(export.messages.len(), 1);
        assert_eq!(
            export.working_dir().as_deref(),
            Some(
                std::fs::canonicalize(&cwd)
                    .unwrap()
                    .to_string_lossy()
                    .as_ref()
            ),
            "thread rooted at the resume directory"
        );
    }
}
