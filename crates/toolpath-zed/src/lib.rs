#![doc = include_str!("../README.md")]

pub mod derive;
pub mod error;
pub mod paths;
pub mod provider;
pub mod reader;
pub mod types;

pub use derive::{DeriveConfig, derive_graph, derive_path};
pub use error::{Result, ZedError};
pub use paths::PathResolver;
pub use provider::{classify_tool, thread_to_view};
pub use reader::{DbReader, ThreadMeta};
pub use types::ZedThread;

/// High-level, read-only interface to Zed's agent threads.
#[derive(Debug, Clone, Default)]
pub struct ZedConvo {
    resolver: PathResolver,
}

impl ZedConvo {
    /// A manager using the platform's default `threads.db`.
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

    /// Whether `threads.db` exists.
    pub fn exists(&self) -> bool {
        self.resolver.db_path().is_ok_and(|p| p.exists())
    }

    fn open(&self) -> Result<DbReader> {
        DbReader::open(self.resolver.db_path()?)
    }

    /// Every thread's metadata, most recently updated first.
    pub fn list_threads(&self) -> Result<Vec<ThreadMeta>> {
        self.open()?.list()
    }

    /// One thread's metadata, without decoding its blob.
    pub fn thread_meta(&self, id: &str) -> Result<ThreadMeta> {
        self.open()?.meta(id)
    }

    /// Read and decode one thread.
    pub fn read_thread(&self, id: &str) -> Result<ZedThread> {
        self.open()?.read(id)
    }
}
