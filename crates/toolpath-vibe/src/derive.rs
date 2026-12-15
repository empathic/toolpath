//! Thin wrapper: [`VibeSession`] → `ConversationView` →
//! [`toolpath_convo::derive_path`].

use toolpath::v1::{Graph, GraphIdentity, GraphMeta, Path, PathOrRef};
pub use toolpath_convo::DeriveConfig;

use crate::provider::session_to_view;
use crate::types::VibeSession;

/// Derive a Toolpath [`Path`] from one Vibe session.
pub fn derive_path(session: &VibeSession, config: &DeriveConfig) -> Path {
    toolpath_convo::derive_path(&session_to_view(session), config)
}

/// Derive a [`Graph`] with one path per session.
pub fn derive_graph(sessions: &[VibeSession], title: Option<&str>, config: &DeriveConfig) -> Graph {
    let id_suffix = sessions
        .first()
        .map(|s| s.id.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "empty".to_string());
    Graph {
        graph: GraphIdentity {
            id: format!("graph-vibe-{id_suffix}"),
        },
        paths: sessions
            .iter()
            .map(|s| PathOrRef::Path(Box::new(derive_path(s, config))))
            .collect(),
        meta: title.map(|t| GraphMeta {
            title: Some(t.to_string()),
            ..Default::default()
        }),
    }
}
