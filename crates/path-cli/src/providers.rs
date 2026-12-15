//! Provider construction from [`Config`].
//!
//! A `*_convo` factory returns the harness's conversation manager
//! with every environment value it consumes taken from [`Config`].
//! Command modules construct managers through these factories.
//!
//! opencode, copilot, and cursor (Windows) get their directory
//! injected, not just the home: their resolvers read `$XDG_DATA_HOME`
//! / `$COPILOT_HOME` / `$APPDATA` internally, and those reads win
//! against `with_home`. The injected directory wins against both.

use crate::config::Config;
#[cfg(not(target_os = "emscripten"))]
use crate::harness::HarnessBundle;
use std::path::Path;

fn claude_convo_for(config: &Config, dir: Option<&Path>) -> toolpath_claude::ClaudeConvo {
    let mut resolver = toolpath_claude::PathResolver::new();
    if let Some(home) = config.home_dir() {
        resolver = resolver.with_home(home);
    }
    if let Some(dir) = dir {
        resolver = resolver.with_claude_dir(dir);
    }
    toolpath_claude::ClaudeConvo::with_resolver(resolver)
}

/// The primary Claude manager: the first `$CLAUDE_CONFIG_DIR` entry,
/// or `~/.claude` when unset. Single-session commands use only this.
pub(crate) fn claude_convo(config: &Config) -> toolpath_claude::ClaudeConvo {
    let dirs = config.claude_config_dirs();
    claude_convo_for(config, dirs.first().map(|p| p.as_path()))
}

/// Managers for the second and later `$CLAUDE_CONFIG_DIR` entries,
/// read by cache sync alongside [`claude_convo`].
pub(crate) fn claude_extra_convos(config: &Config) -> Vec<toolpath_claude::ClaudeConvo> {
    config
        .claude_config_dirs()
        .iter()
        .skip(1)
        .map(|d| claude_convo_for(config, Some(d)))
        .collect()
}

/// The in-process ssh client, with the agent socket and the `.ssh`
/// directory taken from [`Config`].
#[cfg(all(unix, not(target_os = "emscripten"), feature = "resume-remote"))]
pub(crate) fn ssh_client(config: &Config) -> anyhow::Result<crate::ssh::SshClient> {
    use anyhow::Context as _;
    let home = config
        .home_dir()
        .context("cannot determine the home directory")?;
    crate::ssh::SshClient::new(
        config.ssh_auth_sock.clone(),
        home.join(crate::ssh::SSH_DIR_NAME),
    )
}

pub(crate) fn gemini_convo(config: &Config) -> toolpath_gemini::GeminiConvo {
    let mut resolver = toolpath_gemini::PathResolver::new();
    if let Some(home) = config.home_dir() {
        resolver = resolver.with_home(home);
    }
    toolpath_gemini::GeminiConvo::with_resolver(resolver)
}

pub(crate) fn codex_convo(config: &Config) -> toolpath_codex::CodexConvo {
    let mut resolver = toolpath_codex::PathResolver::new();
    if let Some(home) = config.home_dir() {
        resolver = resolver.with_home(home);
    }
    toolpath_codex::CodexConvo::with_resolver(resolver)
}

pub(crate) fn copilot_convo(config: &Config) -> toolpath_copilot::CopilotConvo {
    let mut resolver = toolpath_copilot::PathResolver::new();
    if let Some(home) = config.home_dir() {
        resolver = resolver.with_home(home);
    }
    if let Some(dir) = &config.copilot_home {
        resolver = resolver.with_copilot_dir(dir);
    }
    toolpath_copilot::CopilotConvo::with_resolver(resolver)
}

#[cfg(not(target_os = "emscripten"))]
pub(crate) fn opencode_convo(config: &Config) -> toolpath_opencode::OpencodeConvo {
    let mut resolver = toolpath_opencode::PathResolver::new();
    if let Some(home) = config.home_dir() {
        resolver = resolver.with_home(home);
    }
    if let Some(xdg) = &config.xdg_data_home {
        resolver = resolver.with_data_dir(xdg.join("opencode"));
    }
    toolpath_opencode::OpencodeConvo::with_resolver(resolver)
}

#[cfg(not(target_os = "emscripten"))]
pub(crate) fn cursor_convo(config: &Config) -> toolpath_cursor::CursorConvo {
    let mut resolver = toolpath_cursor::PathResolver::new();
    if let Some(home) = config.home_dir() {
        resolver = resolver.with_home(home);
    }
    // The resolver consults $APPDATA only on Windows; injecting it on
    // other platforms would change resolution there.
    #[cfg(windows)]
    if let Some(appdata) = &config.appdata {
        resolver = resolver.with_user_data_dir(appdata.join("Cursor"));
    }
    toolpath_cursor::CursorConvo::with_resolver(resolver)
}

/// `base` replaces the sessions directory: `--base` wins over the
/// config home.
pub(crate) fn pi_convo(config: &Config, base: Option<&Path>) -> toolpath_pi::PiConvo {
    let mut resolver = toolpath_pi::PathResolver::new();
    if let Some(home) = config.home_dir() {
        resolver = resolver.with_home(home);
    }
    if let Some(dir) = base {
        resolver = resolver.with_sessions_dir(dir);
    }
    toolpath_pi::PiConvo::with_resolver(resolver)
}

#[cfg(not(target_os = "emscripten"))]
pub(crate) fn vibe_convo(config: &Config) -> toolpath_vibe::VibeConvo {
    let mut resolver = toolpath_vibe::PathResolver::new();
    let home = config.home_dir();
    if let Some(home) = &home {
        resolver = resolver.with_home(home);
    }
    if let Some(dir) = config
        .vibe_home
        .as_ref()
        .filter(|d| !d.as_os_str().is_empty())
    {
        // Vibe expands a leading `~` in `$VIBE_HOME`.
        let dir = match (dir.strip_prefix("~"), &home) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => dir.clone(),
        };
        resolver = resolver.with_vibe_home(dir);
    }
    toolpath_vibe::VibeConvo::with_resolver(resolver)
}

/// The production [`HarnessBundle`], every provider built from
/// `config`. Each provider is included unconditionally (construction
/// does not fail on a missing home dir); consumers skip the ones whose
/// listing returns empty/NotFound.
#[cfg(not(target_os = "emscripten"))]
pub(crate) fn harness_bundle(config: &Config) -> HarnessBundle {
    HarnessBundle {
        claude: Some(claude_convo(config)),
        claude_extra: claude_extra_convos(config),
        gemini: Some(gemini_convo(config)),
        codex: Some(codex_convo(config)),
        copilot: Some(copilot_convo(config)),
        opencode: Some(opencode_convo(config)),
        cursor: Some(cursor_convo(config)),
        pi: Some(pi_convo(config, None)),
    }
}

#[cfg(all(test, not(target_os = "emscripten")))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // Assertions stay on paths fully determined by injected values;
    // resolver defaults that read the ambient environment (home
    // fallbacks, `$XDG_DATA_HOME` when no directory is injected) are
    // not asserted here.

    fn config_with_home() -> Config {
        Config {
            home: Some(PathBuf::from("/home/jailed")),
            ..Config::default()
        }
    }

    #[test]
    fn claude_convo_roots_at_config_home() {
        let manager = claude_convo(&config_with_home());
        assert_eq!(
            manager.resolver().projects_dir().unwrap(),
            PathBuf::from("/home/jailed/.claude/projects")
        );
    }

    #[test]
    fn claude_convo_honors_claude_config_dir() {
        let config = Config {
            claude_config_dir: Some(PathBuf::from("/home/jailed/.config/claude")),
            ..config_with_home()
        };
        let manager = claude_convo(&config);
        assert_eq!(
            manager.resolver().projects_dir().unwrap(),
            PathBuf::from("/home/jailed/.config/claude/projects")
        );
    }

    #[test]
    fn gemini_convo_roots_at_config_home() {
        let manager = gemini_convo(&config_with_home());
        assert_eq!(
            manager.resolver().gemini_dir().unwrap(),
            PathBuf::from("/home/jailed/.gemini")
        );
    }

    #[test]
    fn codex_convo_roots_at_config_home() {
        let manager = codex_convo(&config_with_home());
        assert_eq!(
            manager.resolver().sessions_root().unwrap(),
            PathBuf::from("/home/jailed/.codex/sessions")
        );
    }

    #[test]
    fn copilot_convo_injects_copilot_dir() {
        let config = Config {
            home: Some(PathBuf::from("/home/jailed")),
            copilot_home: Some(PathBuf::from("/copilot/root")),
            ..Config::default()
        };
        let manager = copilot_convo(&config);
        assert_eq!(
            manager.resolver().copilot_dir().unwrap(),
            PathBuf::from("/copilot/root")
        );
    }

    #[test]
    fn opencode_convo_injects_data_dir() {
        let config = Config {
            home: Some(PathBuf::from("/home/jailed")),
            xdg_data_home: Some(PathBuf::from("/xdg/data")),
            ..Config::default()
        };
        let manager = opencode_convo(&config);
        // Nothing exists under /xdg/data, so the resolver names the file a
        // published opencode build would create.
        assert_eq!(
            manager.resolver().db_path().unwrap(),
            PathBuf::from("/xdg/data/opencode/opencode.db")
        );
    }

    #[test]
    fn cursor_convo_roots_at_config_home() {
        let manager = cursor_convo(&config_with_home());
        assert_eq!(
            manager.resolver().anysphere_dir().unwrap(),
            PathBuf::from("/home/jailed/.cursor")
        );
    }

    #[test]
    fn convos_fall_back_to_config_userprofile() {
        let config = Config {
            userprofile: Some(PathBuf::from("/users/jailed")),
            ..Config::default()
        };
        let manager = claude_convo(&config);
        assert_eq!(
            manager.resolver().projects_dir().unwrap(),
            PathBuf::from("/users/jailed/.claude/projects")
        );
    }

    #[cfg(windows)]
    #[test]
    fn cursor_convo_injects_user_data_dir_from_appdata() {
        let config = Config {
            home: Some(PathBuf::from("/home/jailed")),
            appdata: Some(PathBuf::from("/appdata/roaming")),
            ..Config::default()
        };
        let manager = cursor_convo(&config);
        assert_eq!(
            manager.resolver().db_path().unwrap(),
            PathBuf::from("/appdata/roaming/Cursor/User/globalStorage/state.vscdb")
        );
    }

    #[test]
    fn vibe_convo_roots_at_config_home() {
        let manager = vibe_convo(&config_with_home());
        assert!(
            manager
                .resolver()
                .session_dir()
                .unwrap()
                .starts_with("/home/jailed")
        );
    }

    #[test]
    fn vibe_convo_injects_vibe_home() {
        let config = Config {
            home: Some(PathBuf::from("/home/jailed")),
            vibe_home: Some(PathBuf::from("/vibe/root")),
            ..Config::default()
        };
        assert_eq!(
            vibe_convo(&config).resolver().session_dir().unwrap(),
            PathBuf::from("/vibe/root/logs/session")
        );
        let tilde = Config {
            home: Some(PathBuf::from("/home/jailed")),
            vibe_home: Some(PathBuf::from("~/alt")),
            ..Config::default()
        };
        assert_eq!(
            vibe_convo(&tilde).resolver().session_dir().unwrap(),
            PathBuf::from("/home/jailed/alt/logs/session")
        );
    }

    #[test]
    fn pi_convo_roots_at_config_home() {
        let manager = pi_convo(&config_with_home(), None);
        assert_eq!(
            manager.resolver().sessions_dir(),
            PathBuf::from("/home/jailed/.pi/agent/sessions")
        );
    }

    #[test]
    fn pi_convo_base_replaces_the_sessions_dir() {
        let manager = pi_convo(&config_with_home(), Some(Path::new("/pi/base")));
        assert_eq!(manager.resolver().sessions_dir(), PathBuf::from("/pi/base"));
    }

    #[test]
    fn harness_bundle_roots_providers_at_config_home() {
        let bundle = harness_bundle(&config_with_home());
        assert_eq!(
            bundle.claude.unwrap().resolver().projects_dir().unwrap(),
            PathBuf::from("/home/jailed/.claude/projects")
        );
        assert_eq!(
            bundle.pi.unwrap().resolver().sessions_dir(),
            PathBuf::from("/home/jailed/.pi/agent/sessions")
        );
    }
}
