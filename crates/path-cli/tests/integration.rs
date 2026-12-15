use assert_cmd::Command;
use predicates::prelude::*;
use std::path::PathBuf;

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
}

/// The CLI under test, with the developer's Claude config root kept out of it.
///
/// Tests that need a sandbox set `HOME` on the command, which is enough for
/// every reader that derives its paths from `$HOME`. The Claude reader does
/// not: it prefers `$CLAUDE_CONFIG_DIR`, which the child inherits from the
/// test process. On a machine that exports it — every Claude Code user, since
/// that variable is how a custom config root gets selected at all — the CLI
/// then walks straight out of the sandbox and reports the fixture session
/// missing. Removing it here restores the `$HOME`-relative default, so the
/// `HOME` the test sets is the one that counts. A test that wants the
/// override should set it back on its own command.
fn cmd() -> Command {
    let mut c = Command::cargo_bin("path").unwrap();
    c.env_remove("CLAUDE_CONFIG_DIR");
    c
}

// ── Git fixture ──────────────────────────────────────────────────────

/// Creates a temporary git repo with a known commit history for testing.
///
/// Layout (all on branch `main`):
///   commit 1: "initial commit"  — creates main.rs with "fn main() {}"
///   commit 2: "fix the bug"     — changes main.rs to "fn main() { fixed() }"
///
/// Returns (temp_dir, branch_name). Temp dir must be kept alive for the
/// repo to remain on disk.
fn git_fixture() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();

    let mut config = repo.config().unwrap();
    config.set_str("user.name", "Alice Dev").unwrap();
    config.set_str("user.email", "alice@example.com").unwrap();

    // Commit 1
    let mut index = repo.index().unwrap();
    std::fs::write(dir.path().join("main.rs"), "fn main() {}").unwrap();
    index.add_path(std::path::Path::new("main.rs")).unwrap();
    index.write().unwrap();
    let tree1 = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = repo.signature().unwrap();
    let oid1 = repo
        .commit(Some("HEAD"), &sig, &sig, "initial commit", &tree1, &[])
        .unwrap();
    let commit1 = repo.find_commit(oid1).unwrap();

    // Commit 2
    std::fs::write(dir.path().join("main.rs"), "fn main() { fixed() }").unwrap();
    index.add_path(std::path::Path::new("main.rs")).unwrap();
    index.write().unwrap();
    let tree2 = repo.find_tree(index.write_tree().unwrap()).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "fix the bug", &tree2, &[&commit1])
        .unwrap();

    // Determine the branch name (main or master depending on git config)
    let head = repo.head().unwrap();
    let branch = head.shorthand().unwrap().to_string();

    (dir, branch)
}

// ── Validate ─────────────────────────────────────────────────────────

#[test]
fn validate_valid_step() {
    cmd()
        .args(["p", "validate"])
        .arg("--input")
        .arg(examples_dir().join("step-01-minimal.json"))
        .assert()
        .success()
        .stdout(predicate::str::contains("Valid"));
}

#[test]
fn validate_invalid_json() {
    let dir = std::env::temp_dir();
    let tmp_file = dir.join("toolpath-integration-invalid.json");
    std::fs::write(&tmp_file, "{ not valid json }").unwrap();

    cmd()
        .args(["p", "validate"])
        .arg("--input")
        .arg(&tmp_file)
        .assert()
        .failure();

    let _ = std::fs::remove_file(&tmp_file);
}

// ── Derive git ───────────────────────────────────────────────────────

#[test]
fn derive_git_produces_path() {
    let (dir, branch) = git_fixture();

    cmd()
        .args(["p", "derive"])
        .arg("git")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .assert()
        .success()
        .stdout(predicate::str::contains("\"graph\":"))
        .stdout(predicate::str::contains("\"paths\":"))
        .stdout(predicate::str::contains("\"head\":"))
        .stdout(predicate::str::contains("\"steps\""));
}

#[test]
fn derive_git_has_correct_actor() {
    let (dir, branch) = git_fixture();

    let output = cmd()
        .args(["p", "derive"])
        .arg("git")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .arg("--pretty")
        .output()
        .unwrap();
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let path = &json["paths"][0];

    // Actor is derived from git author email username (alice@example.com → alice)
    let step = &path["steps"][0];
    assert_eq!(step["step"]["actor"], "human:alice");

    // Actor metadata in path.meta.actors
    let actors = &path["meta"]["actors"];
    let alice = &actors["human:alice"];
    assert_eq!(alice["name"], "Alice Dev");
    assert_eq!(alice["identities"][0]["id"], "alice@example.com");
}

#[test]
fn derive_git_has_change_with_diff() {
    let (dir, branch) = git_fixture();

    let output = cmd()
        .args(["p", "derive"])
        .arg("git")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .arg("--pretty")
        .output()
        .unwrap();
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let step = &json["paths"][0]["steps"][0];

    // The step should have a change for main.rs with a raw diff
    let change = &step["change"]["main.rs"];
    let raw = change["raw"].as_str().unwrap();
    assert!(
        raw.contains("-fn main() {}"),
        "diff should show old content"
    );
    assert!(
        raw.contains("+fn main() { fixed() }"),
        "diff should show new content"
    );
}

#[test]
fn derive_git_has_intent_from_commit_message() {
    let (dir, branch) = git_fixture();

    let output = cmd()
        .args(["p", "derive"])
        .arg("git")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .arg("--pretty")
        .output()
        .unwrap();
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let step = &json["paths"][0]["steps"][0];

    // meta.intent is the commit message
    assert_eq!(step["meta"]["intent"], "fix the bug");
}

#[test]
fn derive_git_has_base_uri() {
    let (dir, branch) = git_fixture();

    let output = cmd()
        .args(["p", "derive"])
        .arg("git")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .arg("--pretty")
        .output()
        .unwrap();
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let base = &json["paths"][0]["path"]["base"];

    // base.uri should be a file:// URL pointing to the repo
    let uri = base["uri"].as_str().unwrap();
    assert!(
        uri.starts_with("file://"),
        "Expected file:// URI, got {}",
        uri
    );

    // base.ref should be a commit hash (40 hex chars)
    let git_ref = base["ref"].as_str().unwrap();
    assert_eq!(git_ref.len(), 40);
    assert!(git_ref.chars().all(|c| c.is_ascii_hexdigit()));
}

// ── Derive → validate roundtrip ─────────────────────────────────────

#[test]
fn derive_git_validate_roundtrip() {
    let (dir, branch) = git_fixture();
    let tmp_file = std::env::temp_dir().join("toolpath-integration-roundtrip.json");

    let derive_output = cmd()
        .args(["p", "derive"])
        .arg("git")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .output()
        .unwrap();
    assert!(derive_output.status.success());
    std::fs::write(&tmp_file, &derive_output.stdout).unwrap();

    cmd()
        .args(["p", "validate"])
        .arg("--input")
        .arg(&tmp_file)
        .assert()
        .success()
        .stdout(predicate::str::contains("Valid"));

    let _ = std::fs::remove_file(&tmp_file);
}

// ── Render ───────────────────────────────────────────────────────────

#[test]
fn render_dot_from_stdin() {
    let input = std::fs::read_to_string(examples_dir().join("path-01-pr.path.json")).unwrap();

    cmd()
        .args(["p", "render"])
        .arg("dot")
        .write_stdin(input)
        .assert()
        .success()
        .stdout(predicate::str::contains("digraph"));
}

// ── Query ────────────────────────────────────────────────────────────

#[test]
fn query_dead_ends() {
    cmd()
        .arg("query")
        .arg("--input")
        .arg(examples_dir().join("path-01-pr.path.json"))
        .arg("map(select(.dead_end) | .step.id)")
        .assert()
        .success()
        // The agent's abandoned regex attempt is the one dead end.
        .stdout(predicate::str::diff("[\"step-002\"]\n"));
}

#[test]
fn query_ancestors() {
    cmd()
        .args(["p", "query", "ancestors"])
        .arg("--input")
        .arg(examples_dir().join("path-01-pr.path.json"))
        .arg("--step-id")
        .arg("step-004")
        .assert()
        .success()
        .stdout(predicate::str::contains("step-001"))
        .stdout(predicate::str::contains("step-004"));
}

// ── Merge ────────────────────────────────────────────────────────────

#[test]
fn merge_produces_graph() {
    cmd()
        .args(["p", "merge"])
        .arg(examples_dir().join("path-01-pr.path.json"))
        .arg(examples_dir().join("path-02-local-session.path.json"))
        .assert()
        .success()
        .stdout(predicate::str::contains("\"graph\":"))
        .stdout(predicate::str::contains("\"paths\":"));
}

// ── .path.jsonl input ────────────────────────────────────────────────

#[test]
fn validate_accepts_path_jsonl() {
    cmd()
        .args(["p", "validate"])
        .arg("--input")
        .arg(examples_dir().join("path-02-local-session.path.jsonl"))
        .assert()
        .success()
        .stdout(predicate::str::contains("Valid: Graph"));
}

#[test]
fn validate_rejects_truncated_jsonl() {
    let mut f = tempfile::Builder::new()
        .suffix(".path.jsonl")
        .tempfile()
        .unwrap();
    // No PathOpen, just garbage.
    use std::io::Write;
    writeln!(f, r#"{{"Step":"garbage"}}"#).unwrap();
    f.flush().unwrap();

    cmd()
        .args(["p", "validate"])
        .arg("--input")
        .arg(f.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid"));
}

#[test]
fn render_md_accepts_path_jsonl() {
    cmd()
        .args(["p", "render"])
        .arg("md")
        .arg("--input")
        .arg(examples_dir().join("path-03-signed-pr.path.jsonl"))
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

#[test]
fn query_dead_ends_accepts_path_jsonl() {
    cmd()
        .arg("query")
        .arg("--input")
        .arg(examples_dir().join("path-04-exploration.path.jsonl"))
        .arg("map(select(.dead_end))")
        .assert()
        .success();
}

#[test]
fn merge_accepts_path_jsonl() {
    cmd()
        .args(["p", "merge"])
        .arg(examples_dir().join("path-01-pr.path.jsonl"))
        .arg(examples_dir().join("path-02-local-session.path.jsonl"))
        .assert()
        .success()
        .stdout(predicate::str::contains("\"graph\":"))
        .stdout(predicate::str::contains("\"paths\":"));
}

#[test]
fn continuation_example_jsonl_matches_json_parent() {
    use toolpath::v1::{Graph, Path};

    let jsonl =
        std::fs::read_to_string(examples_dir().join("path-05-continuation.path.jsonl")).unwrap();
    let from_jsonl = Path::from_jsonl_str(&jsonl).unwrap();

    let json =
        std::fs::read_to_string(examples_dir().join("path-05-continuation.path.json")).unwrap();
    let from_json = Graph::from_json(&json).unwrap().into_single_path().unwrap();

    assert!(from_json.path.parent.is_some());
    assert_eq!(from_jsonl.path.parent, from_json.path.parent);
}

// ── Auth ─────────────────────────────────────────────────────────────

#[test]
fn auth_help_lists_subcommands() {
    cmd()
        .arg("auth")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("login"))
        .stdout(predicate::str::contains("logout"))
        .stdout(predicate::str::contains("status"))
        .stdout(predicate::str::contains("whoami"));
}

#[test]
fn auth_login_against_unreachable_url_errors() {
    // Port 1 is privileged and not bound to anything — connection refused.
    cmd()
        .arg("auth")
        .arg("login")
        .arg("--url")
        .arg("http://127.0.0.1:1")
        .arg("--code")
        .arg("BCDFGHJK")
        .assert()
        .failure()
        .stderr(predicate::str::contains("127.0.0.1"));
}

// ── Import / export / cache ─────────────────────────────────────────

#[test]
fn import_help_lists_sources_including_pathbase() {
    cmd()
        .args(["p", "import"])
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("git"))
        .stdout(predicate::str::contains("github"))
        .stdout(predicate::str::contains("claude"))
        .stdout(predicate::str::contains("pathbase"));
}

/// Lay a minimal Copilot session out under `<home>/.copilot/session-state/<id>/`
/// and return (temp_home, session_id). The resolver honors `COPILOT_HOME`.
fn copilot_home_fixture() -> (tempfile::TempDir, String) {
    let home = tempfile::tempdir().unwrap();
    let id = "demo-sess-01";
    let dir = home.path().join("session-state").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let body = [
        r#"{"type":"session.start","timestamp":"2026-06-30T10:00:00.000Z","data":{"copilotVersion":"1.0.66","producer":"copilot-agent","context":{"cwd":"/tmp/demo","gitRoot":"/tmp/demo","repository":"acme/demo","branch":"main"}}}"#,
        r#"{"type":"user.message","timestamp":"2026-06-30T10:00:01.000Z","data":{"content":"hello copilot"}}"#,
        r#"{"type":"assistant.turn_start","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:03.000Z","data":{"content":"hi there","model":"claude-haiku-4.5"}}"#,
        r#"{"type":"assistant.turn_end","data":{}}"#,
    ]
    .join("\n");
    std::fs::write(dir.join("events.jsonl"), body).unwrap();
    (home, id.to_string())
}

#[test]
fn import_help_lists_copilot() {
    cmd()
        .args(["p", "import", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("copilot"));
}

#[test]
fn import_copilot_writes_cache() {
    let (home, id) = copilot_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .args(["p", "import", "copilot", "--session", &id])
        .env("COPILOT_HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .assert()
        .success()
        // The cache file path is printed to stdout; the summary to stderr.
        .stdout(predicate::str::contains("copilot-path-copilot-"))
        .stderr(predicate::str::contains("Imported"));
    // And the cache file actually landed.
    assert!(
        cfg.path()
            .join("documents/copilot-path-copilot-demo-ses.json")
            .exists()
    );
}

#[test]
fn list_copilot_tsv_shows_session() {
    let (home, _id) = copilot_home_fixture();
    cmd()
        .args(["p", "list", "copilot", "--format", "tsv"])
        .env("COPILOT_HOME", home.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("demo-sess-01"))
        .stdout(predicate::str::contains("hello copilot"));
}

#[test]
fn show_copilot_renders_markdown() {
    let (home, id) = copilot_home_fixture();
    cmd()
        .args(["show", "copilot", "--session", &id])
        .env("COPILOT_HOME", home.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Copilot session"))
        .stdout(predicate::str::contains("hello copilot"));
}

#[test]
fn export_help_lists_copilot() {
    cmd()
        .args(["p", "export", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("copilot"));
}

#[test]
fn export_copilot_to_output_file() {
    // import → doc → `p export copilot --output` emits an events.jsonl.
    let (home, id) = copilot_home_fixture();
    let tmp = tempfile::tempdir().unwrap();
    let doc = tmp.path().join("doc.json");
    let stdout = cmd()
        .args(["p", "import", "copilot", "--session", &id, "--no-cache"])
        .env("COPILOT_HOME", home.path())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    std::fs::write(&doc, stdout).unwrap();

    let events = tmp.path().join("events.jsonl");
    cmd()
        .args(["p", "export", "copilot", "--input"])
        .arg(&doc)
        .arg("--output")
        .arg(&events)
        .assert()
        .success()
        .stderr(predicate::str::contains("events to"));

    let jsonl = std::fs::read_to_string(&events).unwrap();
    assert!(
        jsonl.lines().next().unwrap().contains("\"session.start\""),
        "first projected line should be session.start"
    );
    assert!(jsonl.contains("hello copilot"), "user prompt round-trips");
}

/// The minted ID is random, so stdout alone does not tell the caller
/// what it exported. The ID goes to stderr, which keeps the JSONL on
/// stdout pipeable.
#[test]
fn export_claude_to_stdout_names_the_minted_session_on_stderr() {
    let doc = examples_dir().join("path-02-local-session.path.json");
    let out = cmd()
        .args(["p", "export", "claude", "--new-session-id"])
        .arg("--input")
        .arg(&doc)
        .assert()
        .success();
    let out = out.get_output();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let id = stderr
        .trim()
        .strip_prefix("Wrote session ")
        .and_then(|rest| rest.strip_suffix(" to stdout"))
        .unwrap_or_else(|| panic!("stderr does not name the session: {stderr:?}"))
        .to_string();
    assert!(uuid::Uuid::parse_str(&id).is_ok(), "{id:?} is not a UUID");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"sessionId\":\"{id}\"")),
        "the JSONL on stdout carries the ID stderr named"
    );
}

#[test]
fn export_help_lists_claude_and_pathbase() {
    cmd()
        .args(["p", "export"])
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("claude"))
        .stdout(predicate::str::contains("pathbase"));
}

#[cfg(feature = "resume-remote")]
mod resume_remote {
    use super::*;

    #[test]
    fn export_claude_help_lists_the_remote_session_flags() {
        cmd()
            .args(["p", "export", "claude", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("Remote session:"))
            .stdout(predicate::str::contains("--content-addressed-session-id"))
            .stdout(predicate::str::contains("--cwd <DIR>"));
    }

    #[test]
    fn resume_no_attach_conflicts_with_dry_run() {
        cmd()
            .args([
                "resume",
                "doc.json",
                "--remote",
                "u@h",
                "--no-attach",
                "--dry-run",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot be used with"));
    }

    #[test]
    fn import_claude_help_lists_the_remote_host_flags() {
        cmd()
            .args(["p", "import", "claude", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("Remote host:"))
            .stdout(predicate::str::contains("--remote <DEST>"))
            .stdout(predicate::str::contains("-C, --cwd <DIR>"));
    }

    #[test]
    fn import_claude_cwd_requires_remote() {
        cmd()
            .args(["p", "import", "claude", "-C", "/remote/project"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--remote <DEST>"));
    }

    #[test]
    fn import_claude_remote_conflicts_with_all() {
        cmd()
            .args(["p", "import", "claude", "--remote", "u@h", "--all"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot be used with"));
    }

    #[test]
    fn import_claude_remote_needs_a_session() {
        cmd()
            .args(["p", "import", "claude", "--remote", "u@h"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "required arguments were not provided",
            ))
            .stderr(predicate::str::contains("--session"));
    }

    const SESSION: &str = "b7e1c0de-0000-4000-8000-000000000001";

    #[test]
    fn resume_session_requires_remote() {
        cmd()
            .args(["resume", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--session <ID>"))
            .stdout(predicate::str::contains("--project <DIR>"));
        cmd()
            .args(["resume", "--session", SESSION])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--remote <DEST>"));
        cmd()
            .args([
                "resume",
                "--session",
                SESSION,
                "--project",
                ".",
                "--remote",
                "u@h",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--remote <DEST>").not());
    }

    #[test]
    fn resume_takes_a_document_or_a_session_not_both() {
        cmd()
            .args(["resume", "--remote", "u@h"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("required"));
        cmd()
            .args([
                "resume",
                "doc.json",
                "--session",
                SESSION,
                "--remote",
                "u@h",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot be used with"));
        cmd()
            .args(["resume", "--session", "not-a-uuid", "--remote", "u@h"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("must be a UUID"));
    }

    #[test]
    fn resume_launch_args_require_remote() {
        cmd()
            .args([
                "resume",
                "doc.json",
                "--",
                "--permission-mode",
                "acceptEdits",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--remote <DEST>"));
    }

    #[test]
    fn resume_no_attach_requires_remote() {
        cmd()
            .args(["resume", "doc.json", "--no-attach"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--remote <DEST>"));
    }

    /// The test harness pipes stdin and stdout, so without the flag the
    /// TTY check is the first error.
    #[test]
    fn resume_no_attach_skips_the_terminal_check() {
        cmd()
            .args(["resume", "missing.json", "--remote", "u@h"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("needs an interactive terminal"));
        cmd()
            .args(["resume", "missing.json", "--remote", "u@h", "--no-attach"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("needs an interactive terminal").not());
    }

    #[test]
    fn export_claude_cwd_conflicts_with_project() {
        cmd()
            .args(["p", "export", "claude", "--input", "doc.json"])
            .args(["--project", ".", "--cwd", "/remote/project"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot be used with"));
    }

    #[test]
    fn export_claude_rejects_an_unnormalized_cwd() {
        cmd()
            .args([
                "p", "export", "claude", "--input", "doc.json", "--cwd", "rel/dir",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "invalid value 'rel/dir' for '--cwd <DIR>'",
            ))
            .stderr(predicate::str::contains("absolute POSIX path"));
    }
}

#[cfg(not(feature = "resume-remote"))]
#[test]
fn import_claude_help_omits_the_remote_host_flags() {
    cmd()
        .args(["p", "import", "claude", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Remote host").not())
        .stdout(predicate::str::contains("--remote").not());
}

#[cfg(not(feature = "resume-remote"))]
#[test]
fn resume_help_omits_session() {
    cmd()
        .args(["resume", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--session").not())
        .stdout(predicate::str::contains("--project").not());
}

#[cfg(not(feature = "resume-remote"))]
#[test]
fn export_claude_help_omits_the_remote_session_flags() {
    cmd()
        .args(["p", "export", "claude", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Remote session").not())
        .stdout(predicate::str::contains("--content-addressed-session-id").not())
        .stdout(predicate::str::contains("--cwd").not());
}

#[test]
fn import_git_no_cache_emits_stdout_json() {
    let (dir, branch) = git_fixture();

    cmd()
        .args(["p", "import"])
        .arg("git")
        .arg("--no-cache")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .assert()
        .success()
        .stdout(predicate::str::contains("\"graph\":"))
        .stdout(predicate::str::contains("\"paths\":"))
        .stdout(predicate::str::contains("\"steps\""));
}

#[test]
fn import_git_writes_cache_and_prints_path() {
    let (dir, branch) = git_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import"])
        .arg("git")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .assert()
        .success()
        .stdout(predicate::str::contains(".json"))
        .stderr(predicate::str::contains("Imported"));
}

#[test]
fn import_git_errors_on_existing_cache_without_force() {
    let (dir, branch) = git_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "git", "--branch"])
        .arg(&branch)
        .arg("--repo")
        .arg(dir.path())
        .assert()
        .success();

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "git", "--branch"])
        .arg(&branch)
        .arg("--repo")
        .arg(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "git", "--force", "--branch"])
        .arg(&branch)
        .arg("--repo")
        .arg(dir.path())
        .assert()
        .success();
}

#[test]
fn cache_ls_on_empty_directory_prints_hint() {
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "ls"])
        .assert()
        .success()
        .stderr(predicate::str::contains("No cached"));
}

#[test]
fn cache_ls_after_import_lists_entry() {
    let (dir, branch) = git_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "git", "--branch"])
        .arg(&branch)
        .arg("--repo")
        .arg(dir.path())
        .assert()
        .success();

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("git-"));
}

/// A `$HOME` with one Claude session. Returns (home-tempdir, session file).
fn claude_home_fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    // toolpath-claude maps '/', '_', and '.' to '-' when sanitizing project
    // paths into directory slugs — mirror that here so the fixture lands
    // where the resolver looks for it.
    let project_slug = project
        .to_string_lossy()
        .replace([std::path::MAIN_SEPARATOR, '_', '.'], "-");
    let project_dir = temp.path().join(".claude/projects").join(&project_slug);
    std::fs::create_dir_all(&project_dir).unwrap();
    let session_file = project_dir.join("session-abc.jsonl");
    std::fs::write(
        &session_file,
        format!(
            r#"{{"type":"user","uuid":"u-1","timestamp":"2024-01-01T00:00:00Z","cwd":"{cwd}","message":{{"role":"user","content":"hi"}}}}
{{"type":"assistant","uuid":"a-1","timestamp":"2024-01-01T00:00:01Z","message":{{"role":"assistant","content":"hello"}}}}
"#,
            cwd = project.display()
        ),
    )
    .unwrap();
    (temp, session_file)
}

#[test]
fn cache_sync_ingests_reskips_and_updates() {
    let (home, session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let sync = || {
        let mut c = cmd();
        c.env("HOME", home.path())
            .env("TOOLPATH_CONFIG_DIR", cfg.path())
            .args(["p", "cache", "sync", "claude"]);
        c
    };

    // First run derives the session into the cache and records it.
    sync()
        .assert()
        .success()
        .stderr(predicate::str::contains("1 new, 0 updated, 0 unchanged"));
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.path().join("manifest.json")).unwrap())
            .unwrap();
    let record = &manifest["claude"]["session-abc"];
    let cache_id = record["cache_id"].as_str().unwrap();
    assert!(
        cfg.path()
            .join(format!("documents/{cache_id}.json"))
            .exists()
    );

    // Nothing changed: the second run derives nothing.
    sync()
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 0 updated, 1 unchanged"));

    // The session grows a turn; the third run re-derives it.
    let mut body = std::fs::read_to_string(&session_file).unwrap();
    body.push_str(
        r#"{"type":"user","uuid":"u-2","timestamp":"2024-01-01T00:05:00Z","cwd":"/x","message":{"role":"user","content":"more"}}"#,
    );
    body.push('\n');
    std::fs::write(&session_file, body).unwrap();
    sync()
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 1 updated, 0 unchanged"));
}

#[test]
fn cache_sync_default_run_with_no_sessions_reports_nothing() {
    let home = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("HOME", home.path())
        // opencode resolves through $XDG_DATA_HOME before $HOME — drop it
        // so the sandboxed run can't see the developer's real database.
        .env_remove("XDG_DATA_HOME")
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "sync"])
        .assert()
        .success()
        .stderr(predicate::str::contains("nothing to sync"));
    assert!(!cfg.path().join("manifest.json").exists());
}

#[test]
fn import_records_manifest_so_sync_skips() {
    let (home, _session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");

    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "p",
            "import",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .assert()
        .success();

    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.path().join("manifest.json")).unwrap())
            .unwrap();
    let record = &manifest["claude"]["session-abc"];
    assert!(record["modified"].is_string(), "import must stamp mtime");
    assert!(record["size"].is_u64(), "import must stamp size");

    // Sync sees the import's record and derives nothing.
    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "sync", "claude"])
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 0 updated, 1 unchanged"));
}

#[test]
fn bulk_import_records_every_session() {
    let (home, session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");
    // A second session alongside the fixture's, so --all has a batch.
    std::fs::write(
        session_file.parent().unwrap().join("deadbeef-second.jsonl"),
        format!(
            r#"{{"type":"user","uuid":"u-9","timestamp":"2024-02-01T00:00:00Z","cwd":"{cwd}","message":{{"role":"user","content":"second"}}}}
"#,
            cwd = project.display()
        ),
    )
    .unwrap();

    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "claude", "--all", "--project"])
        .arg(&project)
        .assert()
        .success();

    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.path().join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(
        manifest["claude"].as_object().unwrap().len(),
        2,
        "--all must record every session it writes"
    );

    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "sync", "claude"])
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 0 updated, 2 unchanged"));
}

#[test]
fn git_import_lands_in_manifest_and_sync_leaves_it_alone() {
    let (dir, branch) = git_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "git", "--branch"])
        .arg(&branch)
        .arg("--repo")
        .arg(dir.path())
        .assert()
        .success();

    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.path().join("manifest.json")).unwrap())
            .unwrap();
    let git_records = manifest["git"].as_object().unwrap();
    assert_eq!(git_records.len(), 1);
    let record = git_records.values().next().unwrap();
    assert!(
        record["path"].is_string(),
        "git records carry the repo path"
    );

    // Git artifacts are recorded, not discovered: sync reports zeros
    // and must not fail or re-derive.
    let home = tempfile::tempdir().unwrap();
    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "sync", "git"])
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 0 updated, 0 unchanged"));
}

#[test]
fn share_records_manifest_so_sync_skips() {
    let (port, server, _temp, project, home) = share_anon_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("HOME", &home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--anon", "--url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .assert()
        .success();
    server.join().unwrap();

    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.path().join("manifest.json")).unwrap())
            .unwrap();
    assert!(manifest["claude"]["session-abc"]["modified"].is_string());

    cmd()
        .env("HOME", &home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "sync", "claude"])
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 0 updated, 1 unchanged"));
}

#[test]
fn cache_sync_project_under_limits_ingestion() {
    let (home, _session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");

    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "p",
            "cache",
            "sync",
            "claude",
            "--project-under",
            "/nowhere",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 0 updated, 0 unchanged"));

    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "sync", "claude", "--project-under"])
        .arg(&project)
        .assert()
        .success()
        .stderr(predicate::str::contains("1 new, 0 updated, 0 unchanged"));
}

#[test]
fn share_uploads_cached_doc_when_source_unchanged() {
    let (home, session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");
    let share = |port: u16| {
        let mut c = cmd();
        c.env("HOME", home.path())
            .env("TOOLPATH_CONFIG_DIR", cfg.path())
            .args([
                "share",
                "--harness",
                "claude",
                "--session",
                "session-abc",
                "--project",
            ])
            .arg(&project)
            .args(["--anon", "--url"])
            .arg(format!("http://127.0.0.1:{port}"));
        c
    };

    // First share derives + records.
    let (port, server) = one_shot_anon_server();
    share(port)
        .assert()
        .success()
        .stderr(predicate::str::contains("uploading without re-deriving").not());
    server.join().unwrap();

    // Unchanged source: the second share must not re-derive.
    let (port, server) = one_shot_anon_server();
    share(port)
        .assert()
        .success()
        .stderr(predicate::str::contains("uploading without re-deriving"));
    server.join().unwrap();

    // The session grows: the fast path steps aside and share re-derives.
    let mut body = std::fs::read_to_string(&session_file).unwrap();
    body.push_str(
        r#"{"type":"user","uuid":"u-2","timestamp":"2024-01-01T00:05:00Z","cwd":"/x","message":{"role":"user","content":"more"}}"#,
    );
    body.push('\n');
    std::fs::write(&session_file, body).unwrap();
    let (port, server) = one_shot_anon_server();
    share(port)
        .assert()
        .success()
        .stderr(predicate::str::contains("uploading without re-deriving").not())
        .stderr(predicate::str::contains("Cached claude session"));
    server.join().unwrap();
}

#[test]
fn import_ingests_thinking_maximally() {
    let (home, session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");
    // Append an assistant turn with a thinking block.
    let mut body = std::fs::read_to_string(&session_file).unwrap();
    body.push_str(
        r#"{"type":"assistant","uuid":"a-2","timestamp":"2024-01-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"secret reasoning"},{"type":"text","text":"done"}]}}"#,
    );
    body.push('\n');
    std::fs::write(&session_file, body).unwrap();

    let out = cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "p",
            "import",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .output()
        .unwrap();
    assert!(out.status.success());
    let doc_path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let doc = std::fs::read_to_string(&doc_path).unwrap();
    assert!(
        doc.contains("secret reasoning"),
        "the cache holds the maximal derivation, thinking included"
    );
}

#[test]
fn import_after_query_sync_is_a_noop_not_an_error() {
    let (home, _session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");

    // A bare query auto-syncs the session into the cache…
    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["query", "--source", "claude", "length"])
        .assert()
        .success();

    // …and the documented explicit import must not die on the exists-check.
    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "p",
            "import",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .assert()
        .success()
        .stderr(predicate::str::contains("already up to date"));
}

#[cfg(unix)]
#[test]
fn bulk_import_skips_unreadable_sessions() {
    use std::os::unix::fs::PermissionsExt;
    let (home, session_file) = claude_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");
    // A second session that cannot be read.
    let bad = session_file.parent().unwrap().join("deadbeef-bad.jsonl");
    std::fs::write(&bad, "x").unwrap();
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();

    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "claude", "--all", "--project"])
        .arg(&project)
        .assert()
        .success()
        .stderr(predicate::str::contains("Warning: skipping session"))
        .stderr(predicate::str::contains("Imported"));
}

#[test]
fn cache_sync_rejects_unknown_type() {
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "sync", "frobnicate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid value"));
}

#[test]
fn export_pathbase_repo_flag_requires_login() {
    // `export pathbase` without --repo falls through to the anonymous
    // endpoint; --repo is the explicitly-authenticated path, so it must
    // refuse without credentials.
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "p",
            "export",
            "pathbase",
            "--repo",
            "alex/pathstash",
            "--url",
            "http://127.0.0.1:1",
            "--input",
        ])
        .arg(examples_dir().join("path-01-pr.path.json"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("Not logged in"));
}

#[test]
fn import_pathbase_rejects_legacy_trace_id() {
    // The old `/traces/<id>` shape is gone; passing a bare token that
    // isn't an `<owner>/<repo>/<uuid>` triple should fail at parse time
    // with a clear message rather than blowing up downstream.
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "pathbase", "trc_nonexistent"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("<owner>/<repo>/<uuid>"));
}

#[test]
fn import_git_no_cache_honors_global_pretty() {
    let (dir, branch) = git_fixture();

    let output = cmd()
        .arg("--pretty")
        .args(["p", "import"])
        .arg("git")
        .arg("--no-cache")
        .arg("--repo")
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    // Pretty JSON always has multi-line indentation; compact JSON never does.
    assert!(
        stdout.contains("\n  "),
        "expected pretty-printed JSON, got: {stdout}"
    );
}

#[test]
fn import_git_two_repos_on_same_branch_have_distinct_cache_ids() {
    let (dir_a, branch) = git_fixture();
    let (dir_b, _) = git_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "git", "--branch"])
        .arg(&branch)
        .arg("--repo")
        .arg(dir_a.path())
        .assert()
        .success();

    // Second import from a different repo on the same branch must NOT
    // trigger the "cache entry already exists" collision.
    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "import", "git", "--branch"])
        .arg(&branch)
        .arg("--repo")
        .arg(dir_b.path())
        .assert()
        .success();

    let ls = cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "cache", "ls"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(ls.stdout).unwrap();
    let git_entries = stdout.lines().filter(|l| l.starts_with("git-")).count();
    assert_eq!(
        git_entries, 2,
        "expected two distinct git- cache entries, got:\n{stdout}"
    );
}

// ── `path p derive` regression guard ────────────────────────────────

#[test]
fn p_derive_is_first_class_and_warns_no_one() {
    // `path p derive` is the canonical home of the stdout-JSON derive
    // surface — it must produce the document on stdout AND keep stderr
    // clean. Regression guard: if we ever start printing a deprecation
    // notice through this path, this test breaks loudly.
    let (dir, branch) = git_fixture();
    cmd()
        .args(["p", "derive", "git", "--repo"])
        .arg(dir.path())
        .arg("--branch")
        .arg(&branch)
        .assert()
        .success()
        .stdout(predicate::str::contains("\"graph\":"))
        .stderr(predicate::str::is_empty());
}

#[test]
fn share_help_lists_unified_picker_flags() {
    cmd()
        .args(["share", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--harness"))
        .stdout(predicate::str::contains("--session"))
        .stdout(predicate::str::contains("--project"))
        .stdout(predicate::str::contains("--anon"));
}

#[test]
fn share_explicit_args_uploads_via_anon() {
    use std::io::Write;
    use std::net::TcpListener;

    // Stand up a one-shot mock that returns a valid AnonUploadResponse.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // Drain the request just enough to keep the OS happy.
        use std::io::Read;
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = r#"{"id":"fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537","repo_id":"00000000-0000-0000-0000-000000000002","toolpath_id":"tp-1","document":{"graph":{"id":"g"},"paths":[]},"path_count":0,"url":"https://example.test/anon/abc-123","visibility":"unlisted","mutability":"mutable","created_at":"2024-01-01T00:00:00Z","updated_at":"2024-01-01T00:00:00Z"}"#;
        let resp = format!(
            "HTTP/1.1 201 Created\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
    });

    // Build a claude fixture so the explicit-args path has something to derive.
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let claude_dir = temp.path().join(".claude");
    // toolpath-claude maps '/', '_', and '.' to '-' when sanitizing project
    // paths into directory slugs — mirror that here so the fixture lands
    // where the resolver looks for it.
    let project_slug = project
        .to_string_lossy()
        .replace([std::path::MAIN_SEPARATOR, '_', '.'], "-");
    let project_dir = claude_dir.join("projects").join(&project_slug);
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::write(
        project_dir.join("session-abc.jsonl"),
        format!(
            r#"{{"type":"user","uuid":"u-1","timestamp":"2024-01-01T00:00:00Z","cwd":"{cwd}","message":{{"role":"user","content":"hi"}}}}
{{"type":"assistant","uuid":"a-1","timestamp":"2024-01-01T00:00:01Z","message":{{"role":"assistant","content":"hello"}}}}
"#,
            cwd = project.display()
        ),
    )
    .unwrap();

    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("HOME", temp.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--anon", "--no-cache", "--url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "https://example.test/anon/abc-123",
        ))
        .stderr(predicate::str::contains("Uploaded"));

    server.join().unwrap();
}

/// Helper for the cache tests. Spawns a one-shot mock anon-upload server
/// on a free port and returns (port, server-thread-handle, fixture-temp,
/// project-path, $HOME-path).
fn share_anon_fixture() -> (
    u16,
    std::thread::JoinHandle<()>,
    tempfile::TempDir,
    PathBuf,
    PathBuf,
) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = r#"{"id":"fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537","repo_id":"00000000-0000-0000-0000-000000000002","toolpath_id":"tp-1","document":{"graph":{"id":"g"},"paths":[]},"path_count":0,"url":"https://example.test/anon/abc","visibility":"unlisted","mutability":"mutable","created_at":"2024-01-01T00:00:00Z","updated_at":"2024-01-01T00:00:00Z"}"#;
        let resp = format!(
            "HTTP/1.1 201 Created\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
    });

    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let claude_dir = temp.path().join(".claude");
    // toolpath-claude maps '/', '_', and '.' to '-' when sanitizing project
    // paths into directory slugs — mirror that here so the fixture lands
    // where the resolver looks for it.
    let project_slug = project
        .to_string_lossy()
        .replace([std::path::MAIN_SEPARATOR, '_', '.'], "-");
    let project_dir = claude_dir.join("projects").join(&project_slug);
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::write(
        project_dir.join("session-abc.jsonl"),
        format!(
            r#"{{"type":"user","uuid":"u-1","timestamp":"2024-01-01T00:00:00Z","cwd":"{cwd}","message":{{"role":"user","content":"hi"}}}}
{{"type":"assistant","uuid":"a-1","timestamp":"2024-01-01T00:00:01Z","message":{{"role":"assistant","content":"hello"}}}}
"#,
            cwd = project.display()
        ),
    )
    .unwrap();

    let home = temp.path().to_path_buf();
    (port, server, temp, project, home)
}

/// Spawn a one-shot mock anon-upload server on a free port. Returns the
/// port and the join handle. Used by tests that need multiple sequential
/// uploads (the default fixture builds the claude session too, which we
/// don't want to redo between runs).
fn one_shot_anon_server() -> (u16, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = r#"{"id":"fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537","repo_id":"00000000-0000-0000-0000-000000000002","toolpath_id":"tp-1","document":{"graph":{"id":"g"},"paths":[]},"path_count":0,"url":"https://example.test/anon/abc","visibility":"unlisted","mutability":"mutable","created_at":"2024-01-01T00:00:00Z","updated_at":"2024-01-01T00:00:00Z"}"#;
        let resp = format!(
            "HTTP/1.1 201 Created\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
    });
    (port, server)
}

/// `path share` re-run after a conversation has grown should overwrite
/// the cache file with the fresh derive — otherwise the cache and the
/// uploaded body would disagree (upload uses the in-memory fresh body,
/// cache file would be stale). Lock that contract in.
#[test]
fn share_rewrites_cache_when_session_has_grown() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let claude_dir = temp.path().join(".claude");
    let project_slug = project
        .to_string_lossy()
        .replace([std::path::MAIN_SEPARATOR, '_', '.'], "-");
    let project_dir = claude_dir.join("projects").join(&project_slug);
    std::fs::create_dir_all(&project_dir).unwrap();
    let session_file = project_dir.join("session-grow.jsonl");
    let cwd_str = project.display().to_string();
    let initial = format!(
        r#"{{"type":"user","uuid":"u-1","timestamp":"2024-01-01T00:00:00Z","cwd":"{cwd_str}","message":{{"role":"user","content":"first"}}}}
{{"type":"assistant","uuid":"a-1","timestamp":"2024-01-01T00:00:01Z","message":{{"role":"assistant","content":"reply-1"}}}}
"#
    );
    std::fs::write(&session_file, &initial).unwrap();

    let cfg = tempfile::tempdir().unwrap();
    let home = temp.path();

    // First share: cache picks up the 2-turn conversation.
    let (port1, server1) = one_shot_anon_server();
    cmd()
        .env("HOME", home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-grow",
            "--project",
        ])
        .arg(&project)
        .args(["--anon", "--url"])
        .arg(format!("http://127.0.0.1:{port1}"))
        .assert()
        .success();
    server1.join().unwrap();

    let docs = cfg.path().join("documents");
    let cache_files: Vec<_> = std::fs::read_dir(&docs)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(
        cache_files.len(),
        1,
        "expected one cache entry after first share"
    );
    let cache_path = cache_files[0].path();
    let cache_v1 = std::fs::read_to_string(&cache_path).unwrap();
    assert!(
        cache_v1.contains("reply-1"),
        "v1 cache must contain reply-1"
    );
    assert!(
        !cache_v1.contains("reply-2"),
        "v1 cache must not contain reply-2 yet"
    );

    // Conversation continues: append two more turns to the session JSONL.
    let mut grown = initial.clone();
    grown.push_str(&format!(
        r#"{{"type":"user","uuid":"u-2","timestamp":"2024-01-02T00:00:00Z","cwd":"{cwd_str}","message":{{"role":"user","content":"second"}}}}
{{"type":"assistant","uuid":"a-2","timestamp":"2024-01-02T00:00:01Z","message":{{"role":"assistant","content":"reply-2"}}}}
"#
    ));
    std::fs::write(&session_file, &grown).unwrap();

    // Second share: must overwrite the cache file with the grown derive,
    // not silently keep the v1 contents while uploading v2.
    let (port2, server2) = one_shot_anon_server();
    cmd()
        .env("HOME", home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-grow",
            "--project",
        ])
        .arg(&project)
        .args(["--anon", "--url"])
        .arg(format!("http://127.0.0.1:{port2}"))
        .assert()
        .success();
    server2.join().unwrap();

    let cache_v2 = std::fs::read_to_string(&cache_path).unwrap();
    assert!(
        cache_v2.contains("reply-2"),
        "v2 cache should contain the new turn, got: {cache_v2}"
    );
    assert_ne!(
        cache_v1, cache_v2,
        "cache file must be rewritten when the session has grown"
    );
}

#[test]
fn share_writes_cache_by_default() {
    let (port, server, _temp, project, home) = share_anon_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("HOME", &home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--anon", "--url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .assert()
        .success();

    let docs = cfg.path().join("documents");
    let entries: Vec<_> = std::fs::read_dir(&docs)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "expected exactly one cache entry, got {entries:?}"
    );
    let name = entries[0].file_name().to_string_lossy().into_owned();
    assert!(
        name.starts_with("claude-"),
        "expected claude-* cache id, got {name}"
    );

    server.join().unwrap();
}

#[test]
fn share_no_cache_skips_write() {
    let (port, server, _temp, project, home) = share_anon_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("HOME", &home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--anon", "--no-cache", "--url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .assert()
        .success();

    let docs = cfg.path().join("documents");
    if docs.exists() {
        let entries: Vec<_> = std::fs::read_dir(&docs)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            entries.is_empty(),
            "expected no cache entries with --no-cache, got {entries:?}"
        );
    }

    server.join().unwrap();
}

#[test]
fn share_logged_out_anon_default() {
    // No --anon flag and no credentials file => share() falls through to the
    // anonymous endpoint and emits a "not logged in — uploading anonymously"
    // notice on stderr. This covers the logged-out branch in
    // cmd_export::run_pathbase_inner that the explicit --anon tests skip.
    let (port, server, _temp, project, home) = share_anon_fixture();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("HOME", &home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--no-cache", "--url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .assert()
        .success()
        .stderr(predicate::str::contains("not logged in"))
        .stderr(predicate::str::contains("uploading anonymously"));

    server.join().unwrap();
}

#[test]
fn share_filters_by_project_with_no_matches_errors() {
    let cfg = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let nonexistent = home.path().join("never");

    cmd()
        .env("HOME", home.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["share", "--project"])
        .arg(&nonexistent)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "No agent sessions found in project",
        ));
}

#[test]
fn share_no_harness_non_tty_prints_recipe() {
    // Build a minimal claude fixture in a tempdir, point HOME at it, so
    // gather_sessions returns a non-empty Vec. Without this, an environment
    // with no agent harnesses configured (e.g. CI) would hit bail_no_sessions
    // before the fzf-unavailable recipe path. We want the recipe path here.
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let claude_dir = temp.path().join(".claude");
    let project_slug = project
        .to_string_lossy()
        .replace([std::path::MAIN_SEPARATOR, '_', '.'], "-");
    let project_dir = claude_dir.join("projects").join(&project_slug);
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::write(
        project_dir.join("session-recipe.jsonl"),
        format!(
            r#"{{"type":"user","uuid":"u-1","timestamp":"2024-01-01T00:00:00Z","cwd":"{cwd}","message":{{"role":"user","content":"hi"}}}}
{{"type":"assistant","uuid":"a-1","timestamp":"2024-01-01T00:00:01Z","message":{{"role":"assistant","content":"hello"}}}}
"#,
            cwd = project.display()
        ),
    )
    .unwrap();

    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("HOME", temp.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["share"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("path import"))
        .stderr(predicate::str::contains("path export pathbase"));
}

// ── share: configured repo mappings (`~/.toolpath/config.toml`, `.toolpath.toml`) ──

/// Build the claude session fixture used by the configured-repo share
/// tests: a project dir plus a matching `~/.claude/projects/<slug>`
/// session. Returns (fixture-temp, project-path).
fn claude_session_fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let claude_dir = temp.path().join(".claude");
    // toolpath-claude maps '/', '_', and '.' to '-' when sanitizing project
    // paths into directory slugs — mirror that here so the fixture lands
    // where the resolver looks for it.
    let project_slug = project
        .to_string_lossy()
        .replace([std::path::MAIN_SEPARATOR, '_', '.'], "-");
    let project_dir = claude_dir.join("projects").join(&project_slug);
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::write(
        project_dir.join("session-abc.jsonl"),
        format!(
            r#"{{"type":"user","uuid":"u-1","timestamp":"2024-01-01T00:00:00Z","cwd":"{cwd}","message":{{"role":"user","content":"hi"}}}}
{{"type":"assistant","uuid":"a-1","timestamp":"2024-01-01T00:00:01Z","message":{{"role":"assistant","content":"hello"}}}}
"#,
            cwd = project.display()
        ),
    )
    .unwrap();
    (temp, project)
}

/// A configured repo requires an authed upload: hitting a `[[project]]`
/// rule while not logged in must error with a login hint instead of
/// silently falling through to the anonymous endpoint.
#[test]
fn share_configured_repo_requires_login() {
    let (temp, project) = claude_session_fixture();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.toml"),
        format!(
            "[[project]]\ndir = {:?}\nremote = \"team/sessions\"\n",
            project.display().to_string()
        ),
    )
    .unwrap();

    cmd()
        .env("HOME", temp.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--no-cache", "--url", "http://127.0.0.1:1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("team/sessions"))
        .stderr(predicate::str::contains("path auth login"));
}

/// A repo-tracked `.toolpath.toml` is deliberately not consulted (it
/// needs a consent flow first — issue #179): with no personal config,
/// share falls through to the anonymous default exactly as if the file
/// weren't there.
#[test]
fn share_ignores_tracked_toolpath_toml() {
    let (port, server, temp, project, home) = share_anon_fixture();
    std::fs::write(
        project.join(".toolpath.toml"),
        "[share]\nremote = \"team/sessions\"\n",
    )
    .unwrap();
    let cfg = tempfile::tempdir().unwrap();

    cmd()
        .env("HOME", &home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--no-cache", "--url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .assert()
        .success()
        .stderr(predicate::str::contains("Sharing to").not())
        .stderr(predicate::str::contains("team/sessions").not());

    server.join().unwrap();
    drop(temp);
}

/// Explicit `--anon` opts out of the configured mapping: the upload goes
/// to the anonymous endpoint with no "Sharing to" line.
#[test]
fn share_anon_flag_ignores_configured_repo() {
    let (port, server, temp, project, home) = share_anon_fixture();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.toml"),
        format!(
            "[[project]]\ndir = {:?}\nremote = \"team/sessions\"\n",
            project.display().to_string()
        ),
    )
    .unwrap();

    cmd()
        .env("HOME", &home)
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--anon", "--no-cache", "--url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .assert()
        .success()
        .stderr(predicate::str::contains("Sharing to").not());

    server.join().unwrap();
    drop(temp);
}

/// Mock Pathbase for the authed configured-remote tests: serves
/// `requests` sequential connections, answering `GET /api/v1/u/me`
/// (credentials probe) or a graph POST by request line, and capturing
/// each request's start line for assertions.
fn authed_upload_server(requests: usize) -> (u16, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut starts = Vec::new();
        for _ in 0..requests {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut start = String::new();
            reader.read_line(&mut start).unwrap();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.trim_end().split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            if content_length > 0 {
                let mut body = vec![0u8; content_length];
                reader.read_exact(&mut body).ok();
            }
            // Progenitor strictly validates response shapes, so both
            // bodies carry every required field.
            let (status, body) = if start.starts_with("GET") {
                (
                    "200 OK",
                    r#"{"id":"fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537","username":"alex","email":null,"display_name":null,"bio":null,"created_at":"2024-01-01T00:00:00Z","updated_at":"2024-01-01T00:00:00Z"}"#,
                )
            } else {
                (
                    "201 Created",
                    r#"{"id":"fe94b6f9-b0af-4cdd-b9ca-3c9a2a697537","repo_id":"00000000-0000-0000-0000-000000000002","toolpath_id":"tp-1","document":{"graph":{"id":"g"},"paths":[]},"path_count":0,"url":"https://example.test/u/team/repos/sessions/graphs/fe94b6f9","visibility":"unlisted","mutability":"mutable","created_at":"2024-01-01T00:00:00Z","updated_at":"2024-01-01T00:00:00Z"}"#,
                )
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                body.len()
            );
            let mut stream = reader.into_inner();
            let _ = stream.write_all(resp.as_bytes());
            starts.push(start.trim_end().to_string());
        }
        starts
    });
    (port, handle)
}

/// Logged in with a `[[project]]` rule covering the session's project:
/// the upload must go to the configured repo's graphs endpoint, with the
/// provenance line on stderr and the share URL on stdout.
#[test]
fn share_configured_repo_uploads_when_authed() {
    let (port, server) = authed_upload_server(2);
    let (temp, project) = claude_session_fixture();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.toml"),
        format!(
            "[[project]]\ndir = {:?}\nremote = \"team/sessions\"\n",
            project.display().to_string()
        ),
    )
    .unwrap();
    std::fs::write(
        cfg.path().join("credentials.json"),
        format!(
            r#"{{"url":"http://127.0.0.1:{port}","token":"tok","user":{{"id":"u-1","username":"alex"}}}}"#
        ),
    )
    .unwrap();

    cmd()
        .env("HOME", temp.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--no-cache"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Sharing to team/sessions"))
        .stdout(predicate::str::contains(
            "https://example.test/u/team/repos/sessions/graphs/fe94b6f9",
        ));

    let starts = server.join().unwrap();
    assert!(
        starts[0].starts_with("GET /api/v1/u/me"),
        "first request should be the auth probe: {starts:?}"
    );
    assert!(
        starts[1].starts_with("POST /api/v1/u/team/repos/sessions/graphs"),
        "upload must target the configured repo: {starts:?}"
    );
}

/// A URL-form remote carries its own server: credentials point at server
/// A (which answers the auth probe), the configured remote embeds server
/// B — the upload POST must land on B, at the remote's repo.
#[test]
fn share_url_remote_targets_embedded_server() {
    let (port_a, server_a) = authed_upload_server(1);
    let (port_b, server_b) = authed_upload_server(1);
    let (temp, project) = claude_session_fixture();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.toml"),
        format!(
            "[[project]]\ndir = {:?}\nremote = \"http://127.0.0.1:{port_b}/u/team/proj\"\n",
            project.display().to_string()
        ),
    )
    .unwrap();
    std::fs::write(
        cfg.path().join("credentials.json"),
        format!(
            r#"{{"url":"http://127.0.0.1:{port_a}","token":"tok","user":{{"id":"u-1","username":"alex"}}}}"#
        ),
    )
    .unwrap();

    cmd()
        .env("HOME", temp.path())
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args([
            "share",
            "--harness",
            "claude",
            "--session",
            "session-abc",
            "--project",
        ])
        .arg(&project)
        .args(["--no-cache"])
        .assert()
        .success()
        .stderr(predicate::str::contains(format!(
            "Sharing to http://127.0.0.1:{port_b}/u/team/proj"
        )));

    let starts_a = server_a.join().unwrap();
    assert!(
        starts_a[0].starts_with("GET /api/v1/u/me"),
        "server A gets only the auth probe: {starts_a:?}"
    );
    let starts_b = server_b.join().unwrap();
    assert!(
        starts_b[0].starts_with("POST /api/v1/u/team/repos/proj/graphs"),
        "server B gets the upload at the remote's repo: {starts_b:?}"
    );
}

/// The plumbing spellings replaced the top-level ones in 0.10.0; hints in
/// errors must point at the commands that exist.
#[test]
fn an_unresolvable_cache_ref_points_at_the_plumbing_spelling_of_cache_ls() {
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .args(["p", "export", "pathbase"])
        .args([
            "--input",
            "claude-does-not-exist",
            "--url",
            "http://127.0.0.1:1",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("path p cache ls"))
        .stderr(predicate::str::contains("path cache ls").not());
}

// ── opencode's current schema ────────────────────────────────────────

/// An opencode store with the current schema: `ses_mig`, a session opencode
/// migrated (the older tables and its copy), and `ses_v2`, written by a
/// current release, the newest.
fn opencode_current_store() -> tempfile::TempDir {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../toolpath-opencode/tests/fixtures");
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join(".local/share/opencode");
    std::fs::create_dir_all(&data).unwrap();
    let conn = rusqlite::Connection::open(data.join("opencode.db")).unwrap();
    conn.execute_batch(&std::fs::read_to_string(fixtures.join("current_schema.sql")).unwrap())
        .unwrap();
    // No snapshot repository here: the snapshot ids name nothing.
    let migrated = std::fs::read_to_string(fixtures.join("migrated_store.sql"))
        .unwrap()
        .replace("{S0}", "0000000000000000000000000000000000000000")
        .replace("{S1}", "1111111111111111111111111111111111111111")
        .replace("{S2}", "2222222222222222222222222222222222222222");
    conn.execute_batch(&migrated).unwrap();
    conn.execute_batch(
        r#"INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES ('ses_v2', 'proj', 's', '/work/demo', 'Current', '2.0.0', 9000, 9100);
           INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES
             ('msg_v1', 'ses_v2', 'user', 0, 9000, 9000, '{"text":"hello from the current schema","time":{"created":9000}}'),
             ('msg_v2', 'ses_v2', 'assistant', 1, 9050, 9100, '{"agent":"build","model":{"id":"m","providerID":"p"},"content":[{"type":"text","text":"hi"}],"finish":"stop","time":{"created":9050,"completed":9100}}');"#,
    )
    .unwrap();
    home
}

fn opencode_cmd(home: &tempfile::TempDir, cfg: &tempfile::TempDir) -> Command {
    let mut c = cmd();
    c.env("HOME", home.path())
        .env_remove("XDG_DATA_HOME")
        .env("TOOLPATH_CONFIG_DIR", cfg.path());
    c
}

#[test]
fn opencode_current_schema_lists_shows_and_imports() {
    let home = opencode_current_store();
    let cfg = tempfile::tempdir().unwrap();

    // Both sessions, newest first.
    let out = opencode_cmd(&home, &cfg)
        .args(["p", "list", "opencode", "--format", "tsv"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let ids: Vec<String> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| l.split('\t').next().unwrap().to_string())
        .collect();
    assert_eq!(ids, ["ses_v2", "ses_mig"]);

    // `show` (the pickers' preview) reads either schema.
    opencode_cmd(&home, &cfg)
        .args(["show", "opencode", "--session", "ses_v2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from the current schema"));
    opencode_cmd(&home, &cfg)
        .args(["show", "opencode", "--session", "ses_mig"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "opencode session: Fix the greeting",
        ));

    // With no session named and no picker, the newest session.
    let out = opencode_cmd(&home, &cfg)
        .args(["p", "import", "opencode", "--no-cache"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(doc["paths"][0]["path"]["id"], "path-opencode-ses_v2");

    // The migrated session derives from the older tables: their seven
    // steps, not the copy's eight (the copy adds a notice).
    let out = opencode_cmd(&home, &cfg)
        .args([
            "p",
            "import",
            "opencode",
            "--session",
            "ses_mig",
            "--no-cache",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let path = &doc["paths"][0];
    assert_eq!(path["steps"].as_array().unwrap().len(), 7);
    assert_eq!(path["path"]["head"], "msg_07");
}

#[test]
fn opencode_current_schema_syncs_and_import_is_recorded() {
    let home = opencode_current_store();
    let cfg = tempfile::tempdir().unwrap();
    opencode_cmd(&home, &cfg)
        .args(["p", "import", "opencode", "--session", "ses_v2"])
        .assert()
        .success();
    opencode_cmd(&home, &cfg)
        .args(["p", "cache", "sync", "opencode"])
        .assert()
        .success()
        .stderr(predicate::str::contains("1 new, 0 updated, 1 unchanged"));
    opencode_cmd(&home, &cfg)
        .args(["p", "cache", "sync", "opencode"])
        .assert()
        .success()
        .stderr(predicate::str::contains("0 new, 0 updated, 2 unchanged"));
    for id in ["ses_v2", "ses_mig"] {
        let doc = cfg
            .path()
            .join("documents")
            .join(format!("opencode-path-opencode-{id}.json"));
        assert!(doc.exists(), "{}", doc.display());
    }
}

// ── Amp (preview) ───────────────────────────────────────────────────

/// Build a sandbox for the Amp CLI surface: a stub `amp` executable that
/// serves `threads list` / `threads export` from a fixture file, plus a
/// fake home whose `.local/share/amp` exists. Returns
/// (sandbox_root, PATH_value, thread_id). Amp threads are
/// server-authoritative — there is no session directory to lay out — so
/// isolation means stubbing the binary and overriding `HOME` (the
/// piece-00 recipe), never touching real Amp state.
#[cfg(unix)]
fn amp_home_fixture() -> (tempfile::TempDir, String, String) {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let id = "T-019fdemo-aaaa-7bbb-8ccc-ddddeeee0001";

    // Fake home: `.local/share/amp` marks Amp as installed/has-run.
    std::fs::create_dir_all(root.path().join("home/.local/share/amp")).unwrap();

    // Pre-exported thread document the stub serves.
    let threads = root.path().join("threads");
    std::fs::create_dir_all(&threads).unwrap();
    let body = format!(
        r#"{{"id":"{id}","v":4,"created":1780000000000,"updatedAt":"2026-07-01T00:00:05.000Z","env":{{"initial":{{"trees":[{{"uri":"file:///tmp/amp-demo"}}],"platform":{{"clientVersion":"0.0.1785170481-ga5b614"}}}}}},"messages":[{{"role":"user","content":[{{"type":"text","text":"hello amp"}}],"meta":{{"sentAt":1780000000000}}}},{{"role":"assistant","content":[{{"type":"text","text":"hi there"}}],"usage":{{"inputTokens":10,"outputTokens":5,"cacheReadInputTokens":0,"cacheCreationInputTokens":0,"totalInputTokens":10,"maxInputTokens":272000}}}}]}}"#
    );
    std::fs::write(threads.join(format!("{id}.json")), body).unwrap();

    // Stub `amp` binary on PATH.
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("amp");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n  \"threads list\") echo '{id}  hello amp  2h ago' ;;\n  \"threads export\") cat '{threads}/'\"$3\"'.json' ;;\n  *) echo \"unexpected: $*\" >&2; exit 1 ;;\nesac\n",
            threads = threads.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&stub).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stub, perms).unwrap();

    let path_env = format!("{}:/usr/bin:/bin", bin.display());
    (root, path_env, id.to_string())
}

#[test]
fn import_help_lists_amp() {
    cmd()
        .args(["p", "import", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("amp"));
}

#[test]
#[cfg(unix)]
fn import_amp_writes_cache_with_amp_prefix() {
    let (root, path_env, id) = amp_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    cmd()
        .args(["p", "import", "amp", "--session", &id])
        .env("PATH", &path_env)
        .env("HOME", root.path().join("home"))
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("amp-path-amp-"))
        .stderr(predicate::str::contains("Imported"));
    assert!(
        cfg.path()
            .join("documents/amp-path-amp-T-019fdemo-aaaa-7bbb-8ccc-ddddeeee0001.json")
            .exists()
    );
}

#[test]
#[cfg(unix)]
fn list_amp_tsv_shows_session() {
    let (root, path_env, id) = amp_home_fixture();
    cmd()
        .args(["p", "list", "amp", "--format", "tsv"])
        .env("PATH", &path_env)
        .env("HOME", root.path().join("home"))
        .assert()
        .success()
        .stdout(predicate::str::contains(&id))
        .stdout(predicate::str::contains("hello amp"))
        .stdout(predicate::str::contains("/tmp/amp-demo"));
}

#[test]
#[cfg(unix)]
fn list_amp_json_reports_source_amp() {
    let (root, path_env, id) = amp_home_fixture();
    cmd()
        .args(["p", "list", "amp", "--format", "json"])
        .env("PATH", &path_env)
        .env("HOME", root.path().join("home"))
        .assert()
        .success()
        .stdout(predicate::str::contains("\"source\": \"amp\""))
        .stdout(predicate::str::contains(&id));
}

#[test]
#[cfg(unix)]
fn show_amp_renders_markdown() {
    let (root, path_env, id) = amp_home_fixture();
    cmd()
        .args(["show", "amp", "--session", &id])
        .env("PATH", &path_env)
        .env("HOME", root.path().join("home"))
        .assert()
        .success()
        .stdout(predicate::str::contains("Amp session"))
        .stdout(predicate::str::contains("hello amp"));
}

#[test]
#[cfg(unix)]
fn show_amp_accepts_hidden_project_shim() {
    // `path share`'s fzf preview template always passes --project; the
    // amp arm must swallow it.
    let (root, path_env, id) = amp_home_fixture();
    cmd()
        .args([
            "show",
            "--ansi",
            "amp",
            "--project",
            "/anywhere",
            "--session",
            &id,
        ])
        .env("PATH", &path_env)
        .env("HOME", root.path().join("home"))
        .assert()
        .success()
        .stdout(predicate::str::contains("hello amp"));
}

// ── Vibe (synthetic fixture: no real Vibe session with messages has been recorded) ──

/// A temp `$HOME` holding one synthetic legacy session
/// (`session_<stamp>_<id8>/{meta.json,messages.jsonl}`) and one synthetic
/// unified session with a `meta.json` only. Returns the home and the
/// legacy session id.
fn vibe_home_fixture() -> (tempfile::TempDir, String) {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".vibe/logs/session");
    let id = "0a1b2c3d-4e5f-6789-abcd-ef0123456789".to_string();

    let legacy = root.join("session_20261215_100000_0a1b2c3d");
    std::fs::create_dir_all(&legacy).unwrap();
    let meta = serde_json::json!({
        "session_id": id,
        "title": "hello vibe",
        "start_time": "2026-12-15T10:00:00Z",
        "end_time": "2026-12-15T10:05:00Z",
        "environment": {"working_directory": "/work/demo"},
    });
    std::fs::write(legacy.join("meta.json"), meta.to_string()).unwrap();
    let lines = [
        serde_json::json!({"role": "system", "content": "prompt"}),
        serde_json::json!({"role": "user", "content": "hello vibe"}),
        serde_json::json!({"role": "assistant", "content": "hi there"}),
    ];
    let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    std::fs::write(legacy.join("messages.jsonl"), body.join("\n") + "\n").unwrap();

    let unified = root.join("unified/f59af9bf-8e54-75b1-8dfc-d0700e982328");
    std::fs::create_dir_all(&unified).unwrap();
    let meta = serde_json::json!({
        "session_id": "f59af9bf-8e54-75b1-8dfc-d0700e982328",
        "start_time": "2026-12-14T09:00:00Z",
        "environment": {"working_directory": "/home/user/project"},
    });
    std::fs::write(unified.join("meta.json"), meta.to_string()).unwrap();
    (home, id)
}

/// Run the CLI with `home` as `HOME` and `USERPROFILE`, `VIBE_HOME` unset.
fn vibe_cmd(home: &std::path::Path) -> Command {
    let mut c = cmd();
    c.env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("VIBE_HOME");
    c
}

#[test]
fn list_vibe_json_shows_both_layouts() {
    let (home, id) = vibe_home_fixture();
    vibe_cmd(home.path())
        .args(["p", "list", "vibe", "--format", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains(id.as_str()))
        .stdout(predicate::str::contains("\"source\": \"vibe\""))
        .stdout(predicate::str::contains(
            "f59af9bf-8e54-75b1-8dfc-d0700e982328",
        ))
        .stdout(predicate::str::contains("/work/demo"));
}

#[test]
fn show_vibe_renders_markdown() {
    let (home, id) = vibe_home_fixture();
    vibe_cmd(home.path())
        .args(["show", "vibe", "--session", &id])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello vibe"));
}

#[test]
fn import_vibe_writes_cache() {
    let (home, id) = vibe_home_fixture();
    let cfg = tempfile::tempdir().unwrap();
    vibe_cmd(home.path())
        .args(["p", "import", "vibe", "--session", &id])
        .env("TOOLPATH_CONFIG_DIR", cfg.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("vibe-path-vibe-"))
        .stderr(predicate::str::contains("Imported"));
}
