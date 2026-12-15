//! Thin wrapper: [`ZedThread`] → `ConversationView` →
//! [`toolpath_convo::derive_path`].

use toolpath::v1::{Graph, GraphIdentity, GraphMeta, Path, PathOrRef};
pub use toolpath_convo::DeriveConfig;

use crate::provider::thread_to_view;
use crate::types::ZedThread;

/// Derive a Toolpath [`Path`] from one Zed thread.
pub fn derive_path(thread: &ZedThread, config: &DeriveConfig) -> Path {
    toolpath_convo::derive_path(&thread_to_view(thread), config)
}

/// Derive a [`Graph`] with one path per thread.
pub fn derive_graph(threads: &[ZedThread], title: Option<&str>, config: &DeriveConfig) -> Graph {
    let id_suffix = threads
        .first()
        .map(|t| t.id.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "empty".to_string());
    Graph {
        graph: GraphIdentity {
            id: format!("graph-zed-{id_suffix}"),
        },
        paths: threads
            .iter()
            .map(|t| PathOrRef::Path(Box::new(derive_path(t, config))))
            .collect(),
        meta: title.map(|t| GraphMeta {
            title: Some(t.to_string()),
            ..Default::default()
        }),
    }
}
