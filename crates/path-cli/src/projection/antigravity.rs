//! Projection of a toolpath document into a Google Antigravity CLI (`agy`)
//! conversation database under `~/.gemini/antigravity-cli/conversations/`.

use anyhow::{Context, Result};

/// Build an Antigravity [`Conversation`](toolpath_antigravity::Conversation) from
/// `path`, rooted at `project_dir` with fresh UUIDs for the conversation and any
/// folded child sub-agents so no existing database is ever clobbered.
pub(crate) fn build_antigravity_conversation(
    path: &toolpath::v1::Path,
    project_dir: &std::path::Path,
) -> Result<toolpath_antigravity::Conversation> {
    use toolpath_convo::ConversationProjector;

    let project_dir = std::fs::canonicalize(project_dir)
        .with_context(|| format!("resolve project path {}", project_dir.display()))?;
    let cwd_str = project_dir.to_string_lossy().to_string();

    let mut view = toolpath_convo::extract_conversation(path);
    view.id = uuid::Uuid::new_v4().to_string();
    let base = view.base.get_or_insert_with(Default::default);
    base.working_dir = Some(cwd_str.clone());

    toolpath_antigravity::AntigravityProjector::new()
        .with_working_dir(cwd_str)
        .with_fresh_subagent_ids(true)
        .project(&view)
        .map_err(|e| anyhow::anyhow!("Projection failed: {}", e))
}

/// Project `path` into `~/.gemini/antigravity-cli/conversations/<uuid>.db` (plus
/// any sub-agent child databases) rooted at `project_dir`, returning the fresh
/// conversation UUID. Never writes into an existing conversation database.
pub(crate) fn project_antigravity(
    path: &toolpath::v1::Path,
    project_dir: &std::path::Path,
) -> Result<String> {
    let convo = build_antigravity_conversation(path, project_dir)?;
    write_into_antigravity_store(&convo)?;
    Ok(convo.id)
}

fn write_into_antigravity_store(convo: &toolpath_antigravity::Conversation) -> Result<()> {
    let resolver = toolpath_antigravity::PathResolver::new();
    let conv_dir = resolver.conversations_dir().map_err(|e| {
        anyhow::anyhow!("Cannot resolve ~/.gemini/antigravity-cli/conversations: {e}")
    })?;
    let written = toolpath_antigravity::write_conversation_tree(convo, &conv_dir)
        .map_err(|e| anyhow::anyhow!("Failed to write Antigravity database: {e}"))?;

    let main_path = conv_dir.join(format!("{}.db", convo.id));
    eprintln!(
        "Exported Antigravity session {} ({} steps{}) → {}",
        convo.id,
        convo.steps.len(),
        if written.len() > 1 {
            format!(", {} sub-agent DBs", written.len() - 1)
        } else {
            String::new()
        },
        main_path.display()
    );
    eprintln!(
        "Loadable via:  path p import antigravity --session {}",
        convo.id
    );
    eprintln!("Resume with:   agy --conversation {}", convo.id);
    Ok(())
}
