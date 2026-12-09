//! Filesystem layout for Codex CLI state.
//!
//! Sessions live at `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`.
//! Unlike Claude and Gemini, Codex sessions aren't keyed by project
//! path — they're global, bucketed by date. A session is identified
//! by its UUIDv7 (`session_meta.id`) or equivalently by its filename
//! stem (`rollout-<timestamp>-<uuid>`).

use crate::error::{ConvoError, Result};
use std::fs;
use std::path::{Path, PathBuf};

const SESSIONS_SUBDIR: &str = "sessions";
const HISTORY_FILE: &str = "history.jsonl";
const LOG_FILE: &str = "log/codex-tui.log";

/// Builder-style resolver over the `~/.codex/` filesystem.
#[derive(Debug, Clone)]
pub struct PathResolver {
    home_dir: Option<PathBuf>,
    codex_dir: Option<PathBuf>,
}

impl Default for PathResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl PathResolver {
    pub fn new() -> Self {
        Self {
            home_dir: dirs::home_dir(),
            codex_dir: None,
        }
    }

    pub fn with_home<P: Into<PathBuf>>(mut self, home: P) -> Self {
        self.home_dir = Some(home.into());
        self
    }

    /// Override the codex directory directly (defaults to `~/.codex`).
    pub fn with_codex_dir<P: Into<PathBuf>>(mut self, codex_dir: P) -> Self {
        self.codex_dir = Some(codex_dir.into());
        self
    }

    pub fn home_dir(&self) -> Result<&Path> {
        self.home_dir.as_deref().ok_or(ConvoError::NoHomeDirectory)
    }

    pub fn codex_dir(&self) -> Result<PathBuf> {
        if let Some(d) = &self.codex_dir {
            return Ok(d.clone());
        }
        Ok(self.home_dir()?.join(".codex"))
    }

    pub fn sessions_root(&self) -> Result<PathBuf> {
        Ok(self.codex_dir()?.join(SESSIONS_SUBDIR))
    }

    pub fn history_file(&self) -> Result<PathBuf> {
        Ok(self.codex_dir()?.join(HISTORY_FILE))
    }

    pub fn log_file(&self) -> Result<PathBuf> {
        Ok(self.codex_dir()?.join(LOG_FILE))
    }

    pub fn exists(&self) -> bool {
        self.codex_dir().map(|p| p.exists()).unwrap_or(false)
    }

    /// Enumerate every `rollout-*.jsonl` file under `sessions/`, newest
    /// first by file mtime.
    pub fn list_rollout_files(&self) -> Result<Vec<PathBuf>> {
        let root = self.sessions_root()?;
        if !root.exists() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        walk_for_rollouts(&root, &mut files)?;
        // Sort newest first by mtime.
        files.sort_by_key(|p| {
            fs::metadata(p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| std::cmp::Reverse(d.as_secs()))
                .unwrap_or(std::cmp::Reverse(0))
        });
        Ok(files)
    }

    /// Resolve a session identifier to a rollout file path.
    ///
    /// Accepts:
    /// - A full filename stem: `rollout-2026-04-20T12-43-30-019dabc6-8fef-7681-a054-b5bb75fcb97d`
    ///   (resolved without walking the tree — the stem's date names its
    ///   `YYYY/MM/DD` bucket)
    /// - A bare session UUID (suffix match): `019dabc6-8fef-7681-a054-b5bb75fcb97d`
    ///   (a UUIDv7 is looked for first in the buckets of the day it was made
    ///   and the day either side, then by walking the tree)
    /// - A short UUID prefix: `019dabc6` (resolves if unique)
    pub fn find_rollout_file(&self, session_id: &str) -> Result<PathBuf> {
        if let Some(direct) = self.rollout_file_for_stem(session_id)? {
            return Ok(direct);
        }
        if let Some(day) = uuid_v7_day(session_id)
            && let [found] = self
                .rollout_files_in_days(&[day], ends_with_id(session_id))?
                .as_slice()
        {
            return Ok(found.clone());
        }
        let all = self.list_rollout_files()?;
        // Exact filename stem match first.
        for p in &all {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && stem == session_id
            {
                return Ok(p.clone());
            }
        }
        // UUID suffix match (full or partial prefix).
        let matches: Vec<&PathBuf> = all
            .iter()
            .filter(|p| {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.contains(session_id))
                    .unwrap_or(false)
            })
            .collect();
        match matches.len() {
            0 => Err(ConvoError::SessionNotFound(session_id.to_string())),
            1 => Ok(matches[0].clone()),
            _ => Err(ConvoError::SessionNotFound(format!(
                "{} (ambiguous — {} matches)",
                session_id,
                matches.len()
            ))),
        }
    }

    /// Look for the rollout of `session_id` only where a rollout written
    /// from now on lands: the date bucket of today and, for a full session
    /// UUID, of the id's own time (a UUIDv7 carries the time it was made),
    /// each with the day either side, since Codex names buckets by local
    /// date. A full filename stem is looked up at its own path; a partial
    /// id matches the stems in today's buckets that contain it, and is
    /// found only when exactly one does. Lists at most six directories and
    /// walks nothing; `None` when it is not there. A watcher waiting for a
    /// session's file asks this after its first poll's walk.
    pub fn find_recent_rollout_file(&self, session_id: &str) -> Result<Option<PathBuf>> {
        if let Some(direct) = self.rollout_file_for_stem(session_id)? {
            return Ok(Some(direct));
        }
        let today = chrono::Utc::now().date_naive();
        if !is_uuid_shape(session_id) {
            let found = self.rollout_files_in_days(&[today], |stem| stem.contains(session_id))?;
            return Ok(match found.as_slice() {
                [found] => Some(found.clone()),
                _ => None,
            });
        }
        let mut days = vec![today];
        days.extend(uuid_v7_day(session_id));
        match self
            .rollout_files_in_days(&days, ends_with_id(session_id))?
            .as_slice()
        {
            [] => Ok(None),
            [found] => Ok(Some(found.clone())),
            // More than one file with the id (`p export codex --project` can
            // write one beside Codex's own): the walk says it is ambiguous.
            _ => self.find_rollout_file(session_id).map(Some),
        }
    }

    /// The rollouts whose stems `matches`, in the date buckets of `days`
    /// and the day either side of each.
    fn rollout_files_in_days(
        &self,
        days: &[chrono::NaiveDate],
        matches: impl Fn(&str) -> bool,
    ) -> Result<Vec<PathBuf>> {
        let root = self.sessions_root()?;
        let mut seen = std::collections::BTreeSet::new();
        let mut found = Vec::new();
        for day in days {
            for d in [day.pred_opt(), Some(*day), day.succ_opt()]
                .into_iter()
                .flatten()
            {
                if !seen.insert(d) {
                    continue;
                }
                let dir = root.join(d.format("%Y/%m/%d").to_string());
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".jsonl"))
                        && stem.starts_with("rollout-")
                        && matches(stem)
                    {
                        found.push(entry.path());
                    }
                }
            }
        }
        Ok(found)
    }

    /// Direct lookup for a full filename stem: `rollout-<YYYY-MM-DD>T…`
    /// lives at `sessions/YYYY/MM/DD/<stem>.jsonl`. `None` when the id
    /// isn't stem-shaped or the file isn't at its dated path (the caller
    /// falls back to the tree walk).
    fn rollout_file_for_stem(&self, session_id: &str) -> Result<Option<PathBuf>> {
        let Some(date) = session_id
            .strip_prefix("rollout-")
            .and_then(|r| r.get(..10))
        else {
            return Ok(None);
        };
        let parts: Vec<&str> = date.split('-').collect();
        let [y, m, d] = parts.as_slice() else {
            return Ok(None);
        };
        if y.len() != 4 || m.len() != 2 || d.len() != 2 {
            return Ok(None);
        }
        let candidate = self
            .sessions_root()?
            .join(y)
            .join(m)
            .join(d)
            .join(format!("{session_id}.jsonl"));
        Ok(candidate.is_file().then_some(candidate))
    }
}

/// The session id embedded in a rollout filename stem
/// (`rollout-<timestamp>-<uuid>`): the trailing UUID when present,
/// otherwise the whole stem. This is the same fallback identity the
/// reader assigns a session whose file has no `session_meta` line, so
/// ids derived from filenames agree with `Session.id` — and either
/// form resolves through [`PathResolver::find_rollout_file`].
pub fn session_id_from_stem(stem: &str) -> &str {
    match find_uuid_start(stem) {
        Some(at) => &stem[at..],
        None => stem,
    }
}

/// Position of the first 36-char run matching a UUID shape
/// (8-4-4-4-12 hex groups) in the stem.
fn find_uuid_start(stem: &str) -> Option<usize> {
    let mut idx = 0usize;
    let bytes = stem.as_bytes();
    while idx + 36 <= bytes.len() {
        if is_uuid_shape(&stem[idx..idx + 36]) {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

fn is_uuid_shape(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, c) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if *c != b'-' {
                    return false;
                }
            }
            _ => {
                if !c.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

/// The UTC day a UUIDv7 was made on: its first 48 bits are Unix
/// milliseconds. `None` for any other id.
/// Whether a rollout stem ends with the full session UUID `id`.
fn ends_with_id(id: &str) -> impl Fn(&str) -> bool + '_ {
    move |stem| {
        stem.strip_suffix(id)
            .is_some_and(|rest| rest.ends_with('-'))
    }
}

fn uuid_v7_day(id: &str) -> Option<chrono::NaiveDate> {
    if !is_uuid_shape(id) || id.as_bytes()[14] != b'7' {
        return None;
    }
    let ms = i64::from_str_radix(&format!("{}{}", &id[..8], &id[9..13]), 16).ok()?;
    Some(chrono::DateTime::from_timestamp_millis(ms)?.date_naive())
}

/// Recursively collect `rollout-*.jsonl` files under `root`.
fn walk_for_rollouts(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        if ft.is_dir() {
            walk_for_rollouts(&path, out)?;
        } else if ft.is_file()
            && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("rollout-"))
                .unwrap_or(false)
        {
            out.push(path);
        }
    }
    Ok(())
}

mod dirs {
    use std::env;
    use std::path::PathBuf;

    pub fn home_dir() -> Option<PathBuf> {
        env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup() -> (TempDir, PathResolver) {
        let temp = TempDir::new().unwrap();
        let codex = temp.path().join(".codex");
        fs::create_dir_all(&codex).unwrap();
        let resolver = PathResolver::new()
            .with_home(temp.path())
            .with_codex_dir(&codex);
        (temp, resolver)
    }

    #[test]
    fn codex_dir_defaults_to_home() {
        let temp = TempDir::new().unwrap();
        let r = PathResolver::new().with_home(temp.path());
        assert_eq!(r.codex_dir().unwrap(), temp.path().join(".codex"));
    }

    #[test]
    fn sessions_root_under_codex_dir() {
        let (_t, r) = setup();
        assert!(r.sessions_root().unwrap().ends_with(".codex/sessions"));
    }

    #[test]
    fn list_rollouts_walks_date_tree() {
        let (_t, r) = setup();
        let day = r.sessions_root().unwrap().join("2026/04/20");
        fs::create_dir_all(&day).unwrap();
        fs::write(day.join("rollout-2026-04-20T10-00-00-aaa.jsonl"), "{}").unwrap();
        fs::write(day.join("rollout-2026-04-20T11-00-00-bbb.jsonl"), "{}").unwrap();
        // Non-rollout file is ignored.
        fs::write(day.join("other.jsonl"), "{}").unwrap();
        // Non-jsonl rollout file is ignored.
        fs::write(day.join("rollout-2026-04-20T12-00-00-ccc.txt"), "{}").unwrap();

        let files = r.list_rollout_files().unwrap();
        assert_eq!(files.len(), 2);
        let names: Vec<_> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().any(|n| n.contains("aaa")));
        assert!(names.iter().any(|n| n.contains("bbb")));
    }

    #[test]
    fn list_rollouts_empty_when_no_sessions() {
        let (_t, r) = setup();
        assert!(r.list_rollout_files().unwrap().is_empty());
    }

    #[test]
    fn find_rollout_by_full_stem() {
        let (_t, r) = setup();
        let day = r.sessions_root().unwrap().join("2026/04/20");
        fs::create_dir_all(&day).unwrap();
        let stem = "rollout-2026-04-20T10-00-00-abc-xyz";
        fs::write(day.join(format!("{}.jsonl", stem)), "{}").unwrap();
        let p = r.find_rollout_file(stem).unwrap();
        assert_eq!(p.file_stem().unwrap(), stem);
    }

    #[test]
    fn find_rollout_by_uuid_suffix() {
        let (_t, r) = setup();
        let day = r.sessions_root().unwrap().join("2026/04/20");
        fs::create_dir_all(&day).unwrap();
        fs::write(
            day.join("rollout-2026-04-20T10-00-00-019dabc6-8fef-7681-a054-b5bb75fcb97d.jsonl"),
            "{}",
        )
        .unwrap();
        let p = r
            .find_rollout_file("019dabc6-8fef-7681-a054-b5bb75fcb97d")
            .unwrap();
        assert!(
            p.to_string_lossy()
                .contains("019dabc6-8fef-7681-a054-b5bb75fcb97d")
        );
    }

    #[test]
    fn find_rollout_by_short_prefix() {
        let (_t, r) = setup();
        let day = r.sessions_root().unwrap().join("2026/04/20");
        fs::create_dir_all(&day).unwrap();
        fs::write(
            day.join("rollout-2026-04-20T10-00-00-019dabc6-unique.jsonl"),
            "{}",
        )
        .unwrap();
        let p = r.find_rollout_file("019dabc6-unique").unwrap();
        assert!(p.exists());
    }

    #[test]
    fn is_uuid_shape_accepts_v7() {
        assert!(is_uuid_shape("019dabc6-8fef-7681-a054-b5bb75fcb97d"));
        assert!(!is_uuid_shape("019dabc6-8fef-7681-a054-b5bb75fcb97")); // too short
        assert!(!is_uuid_shape("zzz"));
    }

    #[test]
    fn session_id_from_stem_extracts_uuid_or_passes_through() {
        assert_eq!(
            session_id_from_stem(
                "rollout-2026-04-20T12-43-30-019dabc6-8fef-7681-a054-b5bb75fcb97d"
            ),
            "019dabc6-8fef-7681-a054-b5bb75fcb97d"
        );
        assert_eq!(
            session_id_from_stem("rollout-2026-04-20T10-00-00-abc-xyz"),
            "rollout-2026-04-20T10-00-00-abc-xyz"
        );
        assert_eq!(session_id_from_stem("not-a-rollout"), "not-a-rollout");
    }

    /// A stem whose date doesn't match the directory it sits in misses
    /// the direct dated-path lookup and must still resolve via the walk.
    #[test]
    fn find_rollout_stem_in_mismatched_date_dir_falls_back_to_walk() {
        let (_t, r) = setup();
        let day = r.sessions_root().unwrap().join("2026/04/21");
        fs::create_dir_all(&day).unwrap();
        let stem = "rollout-2026-04-20T10-00-00-abc-xyz";
        fs::write(day.join(format!("{}.jsonl", stem)), "{}").unwrap();
        let p = r.find_rollout_file(stem).unwrap();
        assert_eq!(p.file_stem().unwrap(), stem);
    }

    #[test]
    fn a_v7_uuid_is_found_in_its_own_day_without_a_walk() {
        let (_t, r) = setup();
        // 0x019dabc68fef ms is 2026-04-20T16:43:30Z; the bucket is the
        // local day, which may be the next.
        let id = "019dabc6-8fef-7681-a054-b5bb75fcb97d";
        assert_eq!(uuid_v7_day(id).unwrap().to_string(), "2026-04-20");
        assert_eq!(uuid_v7_day("019dabc6"), None);
        assert_eq!(
            uuid_v7_day("019dabc6-8fef-4681-a054-b5bb75fcb97d"),
            None,
            "a v4 carries no time"
        );
        let day = r.sessions_root().unwrap().join("2026/04/21");
        fs::create_dir_all(&day).unwrap();
        let file = day.join(format!("rollout-2026-04-21T00-43-30-{id}.jsonl"));
        fs::write(&file, "").unwrap();
        assert_eq!(r.find_recent_rollout_file(id).unwrap(), Some(file.clone()));
        assert_eq!(r.find_rollout_file(id).unwrap(), file);
        // A partial id is looked for in today's buckets only.
        assert_eq!(r.find_recent_rollout_file("019dabc6").unwrap(), None);
    }

    #[test]
    fn two_files_with_one_id_in_adjacent_days_are_ambiguous() {
        let (_t, r) = setup();
        let id = "019dabc6-8fef-7681-a054-b5bb75fcb97d";
        for (dir, stem) in [
            ("2026/04/20", "rollout-2026-04-20T16-43-30"),
            ("2026/04/21", "rollout-2026-04-21T00-43-30"),
        ] {
            let day = r.sessions_root().unwrap().join(dir);
            fs::create_dir_all(&day).unwrap();
            fs::write(day.join(format!("{stem}-{id}.jsonl")), "").unwrap();
        }
        let ambiguous =
            |e: ConvoError| matches!(e, ConvoError::SessionNotFound(m) if m.contains("ambiguous"));
        assert!(ambiguous(r.find_rollout_file(id).unwrap_err()));
        assert!(ambiguous(r.find_recent_rollout_file(id).unwrap_err()));
    }

    #[test]
    fn a_recent_lookup_does_not_find_a_file_in_another_bucket() {
        let (_t, r) = setup();
        let id = "019dabc6-8fef-7681-a054-b5bb75fcb97d";
        let day = r.sessions_root().unwrap().join("2025/01/01");
        fs::create_dir_all(&day).unwrap();
        let file = day.join(format!("rollout-2025-01-01T00-00-00-{id}.jsonl"));
        fs::write(&file, "").unwrap();
        assert_eq!(r.find_recent_rollout_file(id).unwrap(), None);
        assert_eq!(r.find_rollout_file(id).unwrap(), file, "the walk finds it");
    }

    #[test]
    fn find_rollout_missing_errors() {
        let (_t, r) = setup();
        let err = r.find_rollout_file("does-not-exist").unwrap_err();
        assert!(matches!(err, ConvoError::SessionNotFound(_)));
    }

    #[test]
    fn find_rollout_ambiguous_prefix_errors() {
        let (_t, r) = setup();
        let day = r.sessions_root().unwrap().join("2026/04/20");
        fs::create_dir_all(&day).unwrap();
        fs::write(
            day.join("rollout-2026-04-20T10-00-00-019dabc6-a.jsonl"),
            "{}",
        )
        .unwrap();
        fs::write(
            day.join("rollout-2026-04-20T11-00-00-019dabc6-b.jsonl"),
            "{}",
        )
        .unwrap();
        let err = r.find_rollout_file("019dabc6").unwrap_err();
        assert!(matches!(err, ConvoError::SessionNotFound(_)));
    }

    #[test]
    fn history_and_log_file_paths() {
        let (t, r) = setup();
        assert_eq!(
            r.history_file().unwrap(),
            t.path().join(".codex/history.jsonl")
        );
        assert_eq!(
            r.log_file().unwrap(),
            t.path().join(".codex/log/codex-tui.log")
        );
    }

    #[test]
    fn exists_reflects_codex_dir() {
        let (_t, r) = setup();
        assert!(r.exists());
        let missing = PathResolver::new().with_codex_dir("/never/exists");
        assert!(!missing.exists());
    }
}
