#![doc = include_str!("../README.md")]

pub mod derive;
pub mod error;
pub mod paths;
pub mod provider;
pub mod reader;
pub mod types;

pub use derive::{DeriveConfig, derive_graph, derive_path};
pub use error::{Result, VibeError};
pub use paths::PathResolver;
pub use provider::{classify_tool, session_to_view};
pub use reader::{SessionMeta, StoreReader};
pub use types::VibeSession;

/// High-level, read-only interface to Mistral Vibe's session logs.
#[derive(Debug, Clone, Default)]
pub struct VibeConvo {
    resolver: PathResolver,
}

impl VibeConvo {
    /// A manager using the platform's default session directory.
    pub fn new() -> Self {
        Self::default()
    }

    /// A manager with a custom resolver (tests, `--home`).
    pub fn with_resolver(resolver: PathResolver) -> Self {
        Self { resolver }
    }

    /// The resolver.
    pub fn resolver(&self) -> &PathResolver {
        &self.resolver
    }

    /// Whether the session directory exists.
    pub fn exists(&self) -> bool {
        self.resolver.session_dir().is_ok_and(|p| p.is_dir())
    }

    fn open(&self) -> Result<StoreReader> {
        StoreReader::open(self.resolver.session_dir()?)
    }

    /// Every session's metadata, most recently updated first.
    pub fn list_sessions(&self) -> Result<Vec<SessionMeta>> {
        self.open()?.list()
    }

    /// One session's metadata, without reading its messages.
    pub fn session_meta(&self, id: &str) -> Result<SessionMeta> {
        self.open()?.meta(id)
    }

    /// Read and decode one session.
    pub fn read_session(&self, id: &str) -> Result<VibeSession> {
        self.open()?.read(id)
    }
}
