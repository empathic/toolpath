//! The harness layer over [`ArtifactType`]: [`Harness`] names the
//! agent runtimes sessions can be shared from and resumed into, and
//! `HarnessBundle` carries one provider manager per installed harness
//! for commands that aggregate across them.

use crate::artifact::ArtifactType;

/// An installed agent harness — a runtime sessions can be shared from
/// and resumed into. Deliberately parallel to [`ArtifactType`]: every
/// harness maps onto an artifact type, but not every artifact type is
/// a harness once non-session kinds (git, github) join `ArtifactType`
/// — you can't resume into a git repo. Harness-facing surfaces
/// (`share`/`resume` `--harness`) take this type so non-harness values
/// stay unrepresentable.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, clap::ValueEnum)]
#[value(rename_all = "lower")]
pub enum Harness {
    Claude,
    Gemini,
    Codex,
    Opencode,
    Cursor,
    // The Cursor CLI (`cursor-agent`). A resume target only: its chat store
    // is written, not yet read for `share`, so its sessions have no artifact
    // type of their own. (A `//` comment: a doc comment would turn clap's
    // one-line `[possible values: …]` into a list.)
    #[value(name = "cursor-agent")]
    CursorAgent,
    Pi,
    Copilot,
    Amp,
}

impl Harness {
    /// Every harness, in presentation order.
    pub(crate) const ALL: [Harness; 9] = [
        Harness::Claude,
        Harness::Gemini,
        Harness::Codex,
        Harness::Opencode,
        Harness::Cursor,
        Harness::CursorAgent,
        Harness::Pi,
        Harness::Copilot,
        Harness::Amp,
    ];

    /// Width of the name column in the harness picker: the longest
    /// `name()` ("cursor-agent").
    const NAME_COLUMN_WIDTH: usize = 12;

    /// The artifact type this harness's sessions ingest as. `cursor-agent`
    /// has none: [`Harness::CursorAgent`] is a resume target only.
    pub(crate) fn artifact_type(&self) -> Option<ArtifactType> {
        match self {
            Harness::Claude => Some(ArtifactType::Claude),
            Harness::Gemini => Some(ArtifactType::Gemini),
            Harness::Codex => Some(ArtifactType::Codex),
            Harness::Opencode => Some(ArtifactType::Opencode),
            Harness::Cursor => Some(ArtifactType::Cursor),
            Harness::Pi => Some(ArtifactType::Pi),
            Harness::Amp => Some(ArtifactType::Amp),
            Harness::Copilot => Some(ArtifactType::Copilot),
            Harness::CursorAgent => None,
        }
    }

    /// The name `--harness` takes, which is also the binary resumed into
    /// (Cursor's IDE aside: see `harness_available`).
    pub(crate) fn name(&self) -> &'static str {
        match self.artifact_type() {
            Some(t) => t.name(),
            None => "cursor-agent",
        }
    }

    pub(crate) fn padded_name(&self) -> String {
        format!("{:<width$}", self.name(), width = Self::NAME_COLUMN_WIDTH)
    }
}

impl ArtifactType {
    /// The harness this artifact type's sessions come from — `None`
    /// for artifact types that aren't agent harnesses (none yet).
    pub(crate) fn harness(&self) -> Option<Harness> {
        match self {
            ArtifactType::Claude => Some(Harness::Claude),
            ArtifactType::Gemini => Some(Harness::Gemini),
            ArtifactType::Codex => Some(Harness::Codex),
            ArtifactType::Opencode => Some(Harness::Opencode),
            ArtifactType::Cursor => Some(Harness::Cursor),
            ArtifactType::Pi => Some(Harness::Pi),
            ArtifactType::Copilot => Some(Harness::Copilot),
            ArtifactType::Amp => Some(Harness::Amp),
            // Vibe sessions are read-only for now: no projector, so no
            // resume target.
            ArtifactType::Vibe => None,
            ArtifactType::Git => None,
        }
    }
}

/// Bundle of provider managers used during aggregation. Production code
/// builds this from real `$HOME` via `from_environment`; tests construct
/// it directly with provider-specific resolvers.
#[derive(Default)]
pub(crate) struct HarnessBundle {
    pub(crate) claude: Option<toolpath_claude::ClaudeConvo>,
    /// Additional Claude config roots (`$CLAUDE_CONFIG_DIR` entries
    /// after the first); consulted by cache sync only.
    pub(crate) claude_extra: Vec<toolpath_claude::ClaudeConvo>,
    pub(crate) gemini: Option<toolpath_gemini::GeminiConvo>,
    /// Not yet exposed as a [`Harness`] variant (no `--harness
    /// antigravity` / artifact-type wiring yet): Antigravity's flat,
    /// no-per-project store doesn't fit the harness commands'
    /// project-keyed model without more design. The provider lives here
    /// so aggregation code can start using it once that lands.
    #[allow(dead_code)]
    pub(crate) antigravity: Option<toolpath_antigravity::AntigravityConvo>,
    pub(crate) codex: Option<toolpath_codex::CodexConvo>,
    pub(crate) copilot: Option<toolpath_copilot::CopilotConvo>,
    // Consumed by `path share`'s gather step starting with piece 02
    // (the Amp share wiring); registered now so the bundle stays the
    // one exhaustive list of installed harnesses.
    #[allow(dead_code)]
    pub(crate) amp: Option<toolpath_amp::AmpConvo>,
    pub(crate) opencode: Option<toolpath_opencode::OpencodeConvo>,
    pub(crate) cursor: Option<toolpath_cursor::CursorConvo>,
    pub(crate) pi: Option<toolpath_pi::PiConvo>,
}

impl HarnessBundle {
    /// Build the production bundle. Each provider is included
    /// unconditionally (its `new()` doesn't fail on a missing home dir);
    /// consumers skip the ones whose listing returns empty/NotFound.
    pub(crate) fn from_environment() -> Self {
        Self {
            claude: Some(toolpath_claude::ClaudeConvo::new()),
            claude_extra: Vec::new(),
            gemini: Some(toolpath_gemini::GeminiConvo::new()),
            antigravity: Some(toolpath_antigravity::AntigravityConvo::new()),
            codex: Some(toolpath_codex::CodexConvo::new()),
            copilot: Some(toolpath_copilot::CopilotConvo::new()),
            amp: Some(toolpath_amp::AmpConvo::new()),
            opencode: Some(toolpath_opencode::OpencodeConvo::new()),
            cursor: Some(toolpath_cursor::CursorConvo::new()),
            pi: Some(toolpath_pi::PiConvo::new()),
        }
    }
}

pub(crate) fn is_not_found_claude(err: &toolpath_claude::ConvoError) -> bool {
    use toolpath_claude::ConvoError;
    matches!(err, ConvoError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, ConvoError::NoHomeDirectory)
        || matches!(err, ConvoError::ClaudeDirectoryNotFound(_))
}

pub(crate) fn is_not_found_gemini(err: &toolpath_gemini::ConvoError) -> bool {
    use toolpath_gemini::ConvoError;
    matches!(err, ConvoError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, ConvoError::NoHomeDirectory)
        || matches!(err, ConvoError::GeminiDirectoryNotFound(_))
}

/// Unused until a `Harness::Antigravity` variant lands (see the
/// `HarnessBundle::antigravity` field doc); kept alongside the other
/// `is_not_found_*` helpers so that follow-up only has to wire call
/// sites, not write this.
#[allow(dead_code)]
pub(crate) fn is_not_found_antigravity(err: &toolpath_antigravity::ConvoError) -> bool {
    use toolpath_antigravity::ConvoError;
    matches!(err, ConvoError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, ConvoError::NoHomeDirectory)
        || matches!(err, ConvoError::AntigravityDirectoryNotFound(_))
        || matches!(err, ConvoError::DatabaseNotFound(_))
}

pub(crate) fn is_not_found_pi(err: &toolpath_pi::PiError) -> bool {
    use toolpath_pi::PiError;
    matches!(err, PiError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, PiError::ProjectNotFound(_))
}

pub(crate) fn is_not_found_codex(err: &toolpath_codex::ConvoError) -> bool {
    use toolpath_codex::ConvoError;
    matches!(err, ConvoError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, ConvoError::NoHomeDirectory)
        || matches!(err, ConvoError::CodexDirectoryNotFound(_))
}

pub(crate) fn is_not_found_copilot(err: &toolpath_copilot::ConvoError) -> bool {
    use toolpath_copilot::ConvoError;
    matches!(err, ConvoError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, ConvoError::NoHomeDirectory)
        || matches!(err, ConvoError::CopilotDirectoryNotFound(_))
}

// Consumed by `path share`'s status line starting with piece 02.
#[allow(dead_code)]
pub(crate) fn is_not_found_amp(err: &toolpath_amp::ConvoError) -> bool {
    use toolpath_amp::ConvoError;
    matches!(err, ConvoError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, ConvoError::NoHomeDirectory)
        || matches!(err, ConvoError::AmpDirectoryNotFound(_))
        || matches!(err, ConvoError::AmpCliNotFound)
}

pub(crate) fn is_not_found_opencode(err: &toolpath_opencode::ConvoError) -> bool {
    use toolpath_opencode::ConvoError;
    matches!(err, ConvoError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, ConvoError::NoHomeDirectory)
        || matches!(err, ConvoError::OpencodeDirectoryNotFound(_))
        || matches!(err, ConvoError::DatabaseNotFound(_))
}

pub(crate) fn is_not_found_cursor(err: &toolpath_cursor::CursorError) -> bool {
    use toolpath_cursor::CursorError;
    matches!(err, CursorError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
        || matches!(err, CursorError::NoHomeDirectory)
        || matches!(err, CursorError::CursorDataDirectoryNotFound(_))
        || matches!(err, CursorError::DatabaseNotFound(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_harness_name_parses_back_and_fits_the_picker_column() {
        for h in Harness::ALL {
            assert_eq!(
                <Harness as clap::ValueEnum>::from_str(h.name(), false),
                Ok(h)
            );
            assert_eq!(h.padded_name().len(), Harness::NAME_COLUMN_WIDTH);
            assert_eq!(
                h.artifact_type().and_then(|t| t.harness()),
                h.artifact_type().map(|_| h)
            );
        }
        assert_eq!(Harness::CursorAgent.name(), "cursor-agent");
        assert_eq!(Harness::CursorAgent.artifact_type(), None);
    }
}
