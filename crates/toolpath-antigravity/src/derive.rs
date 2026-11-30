//! Derive Toolpath documents from Antigravity CLI conversations.
//!
//! Thin wrapper around [`toolpath_convo::derive_path`]: converts a native
//! [`Conversation`] via [`crate::provider::to_view`] and hands off.

use crate::provider::to_view;
use crate::types::Conversation;
use toolpath::v1::Path;

/// Configuration for deriving a Toolpath [`Path`] from an Antigravity conversation.
#[derive(Debug, Clone, Default)]
pub struct DeriveConfig {
    /// Override `path.base.uri`. Defaults to the workspace URI from
    /// `trajectory_metadata_blob`.
    pub project_path: Option<String>,
}

/// Derive a [`Path`] from an Antigravity [`Conversation`].
pub fn derive_path(convo: &Conversation, config: &DeriveConfig) -> Path {
    let view = to_view(convo);
    let prefix: String = view.id.chars().take(8).collect();
    let base_uri = config.project_path.as_ref().map(|p| {
        if p.starts_with('/') {
            format!("file://{p}")
        } else {
            p.clone()
        }
    });
    let title = convo
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| Some(format!("Antigravity session: {prefix}")));
    let cfg = toolpath_convo::DeriveConfig {
        base_uri,
        title,
        ..Default::default()
    };
    toolpath_convo::derive_path(&view, &cfg)
}

/// Derive [`Path`]s for a batch of Antigravity conversations.
pub fn derive_project(convos: &[Conversation], config: &DeriveConfig) -> Vec<Path> {
    convos.iter().map(|c| derive_path(c, config)).collect()
}
