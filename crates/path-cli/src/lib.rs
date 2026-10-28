pub mod artifact;
mod cache;
#[cfg(not(target_os = "emscripten"))]
mod claude_session;
#[cfg(not(target_os = "emscripten"))]
mod cmd_auth;
mod cmd_cache;
#[cfg(not(target_os = "emscripten"))]
mod cmd_config;
mod cmd_derive;
#[cfg(all(not(target_os = "emscripten"), feature = "develop"))]
mod cmd_develop;
mod cmd_export;
mod cmd_haiku;
mod cmd_import;
mod cmd_incept;
mod cmd_kind;
mod cmd_list;
mod cmd_merge;
mod cmd_p;
mod cmd_p_query;
#[cfg(not(target_os = "emscripten"))]
mod cmd_pathbase;
mod cmd_project;
mod cmd_query;
mod cmd_render;
#[cfg(not(target_os = "emscripten"))]
pub mod cmd_resume;
#[cfg(not(target_os = "emscripten"))]
mod cmd_share;
#[cfg(not(target_os = "emscripten"))]
mod cmd_show;
#[cfg(not(target_os = "emscripten"))]
mod cmd_sync;
mod cmd_track;
mod cmd_validate;
mod config;
mod derive;
#[cfg(all(test, not(target_os = "emscripten")))]
mod fake_pathbase;
#[cfg(not(target_os = "emscripten"))]
mod fuzzy;
#[cfg(all(not(target_os = "emscripten"), feature = "develop"))]
pub mod goldens;
// After `goldens` on purpose: a line inserted above it would move the qualifier anchor on it.
#[cfg(all(not(target_os = "emscripten"), feature = "develop"))]
pub mod agents;
#[cfg(not(target_os = "emscripten"))]
pub mod harness;
mod io;
pub mod kinds;
#[cfg(not(target_os = "emscripten"))]
mod projection;
mod providers;
mod query;
mod remote;
mod schema;
#[cfg(not(target_os = "emscripten"))]
mod share_all;
#[cfg(not(target_os = "emscripten"))]
mod share_append;
#[cfg(not(target_os = "emscripten"))]
mod share_config;
#[cfg(all(not(target_os = "emscripten"), feature = "embedded-picker"))]
mod skim_picker;
#[cfg(all(unix, not(target_os = "emscripten"), feature = "resume-remote"))]
mod ssh;
mod sync;
#[cfg(not(target_os = "emscripten"))]
mod sync_config;
#[cfg(not(target_os = "emscripten"))]
mod sync_service;
mod term;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "path", version)]
#[command(about = "Derive, query, and visualize Toolpath provenance documents")]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// Pretty-print JSON output
    #[arg(long, global = true)]
    pretty: bool,

    /// Backend for the interactive fuzzy picker used by `share`,
    /// `resume`, and `p import <provider>`. `auto` (default) uses the
    /// embedded skim picker and falls back to external `fzf` only when
    /// skim isn't compiled in; a hint is printed if `fzf` is also on
    /// PATH. `fzf`/`skim` force one backend and error if it isn't
    /// available.
    #[cfg(not(target_os = "emscripten"))]
    #[arg(long, global = true, value_enum, default_value_t = fuzzy::Picker::Auto)]
    picker: fuzzy::Picker,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Show a single session as a markdown summary (used by fzf preview)
    #[cfg(not(target_os = "emscripten"))]
    Show {
        #[command(subcommand)]
        source: cmd_show::ShowSource,
        /// Emit ANSI-styled terminal output instead of raw markdown
        /// (bold speakers, dim metadata, colored diffs). Used by the
        /// fzf preview panes.
        #[arg(long)]
        ansi: bool,
    },
    /// Share an agent session to Pathbase via an interactive picker
    #[cfg(not(target_os = "emscripten"))]
    Share {
        #[command(flatten)]
        args: cmd_share::ShareArgs,
    },
    /// Upload new and changed sessions to Pathbase on a timer: one pass
    /// now, or install, remove or inspect the scheduled job
    #[cfg(not(target_os = "emscripten"))]
    Sync {
        #[command(flatten)]
        args: cmd_sync::SyncArgs,
    },
    /// Resume an agent session into the chosen harness, projecting the
    /// document and exec'ing the harness's resume command.
    #[cfg(not(target_os = "emscripten"))]
    Resume {
        #[command(flatten)]
        args: cmd_resume::ResumeArgs,
    },
    /// Query the local cache: load every step into one JSON array and
    /// transform it with a jaq (jq) filter
    Query {
        #[command(flatten)]
        args: cmd_query::QueryArgs,
    },
    /// List bundled document kinds, or print a kind's schema (the field
    /// reference for `path query`)
    Kind {
        #[command(flatten)]
        args: cmd_kind::KindArgs,
    },
    /// Manage Pathbase credentials for trace uploads
    #[cfg(not(target_os = "emscripten"))]
    Auth {
        #[command(subcommand)]
        op: cmd_auth::AuthOp,
    },
    /// Edit the user configuration (~/.toolpath/config.toml)
    #[cfg(not(target_os = "emscripten"))]
    Config {
        #[command(subcommand)]
        op: cmd_config::ConfigOp,
    },
    /// Plumbing: lower-level operations on documents and sources
    /// (import, export, cache, list, render, merge, validate, derive,
    /// project, incept, track, query)
    P {
        #[command(subcommand)]
        command: cmd_p::PCommand,
    },
    /// Develop: goldens, record/replay and other tools for working on toolpath itself (built only with the `develop` feature)
    #[cfg(all(not(target_os = "emscripten"), feature = "develop"))]
    #[command(name = "d", visible_alias = "develop")]
    Develop {
        #[command(subcommand)]
        command: cmd_develop::DevelopCommand,
    },
    /// Print a random Toolpath haiku
    Haiku,
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();

    let config = config::Config::load()?;

    #[cfg(not(target_os = "emscripten"))]
    fuzzy::set_picker_override(cli.picker);

    match cli.command {
        Commands::Haiku => {
            cmd_haiku::run();
            Ok(())
        }
        #[cfg(not(target_os = "emscripten"))]
        Commands::Show { source, ansi } => cmd_show::run(source, ansi, &config),
        #[cfg(not(target_os = "emscripten"))]
        Commands::Share { args } => cmd_share::run(args),
        #[cfg(not(target_os = "emscripten"))]
        Commands::Sync { args } => cmd_sync::run(args, &config),
        #[cfg(not(target_os = "emscripten"))]
        Commands::Resume { args } => {
            #[cfg(all(unix, feature = "resume-remote"))]
            if let Some(dest) = args.remote.dest.clone() {
                return cmd_resume::run_remote(dest, args, &config);
            }
            cmd_resume::run(args)
        }
        Commands::Query { args } => cmd_query::run(args, cli.pretty, &config),
        Commands::Kind { args } => cmd_kind::run(args),
        #[cfg(not(target_os = "emscripten"))]
        Commands::Auth { op } => cmd_auth::run(op),
        #[cfg(not(target_os = "emscripten"))]
        Commands::Config { op } => cmd_config::run(op),
        #[cfg(all(not(target_os = "emscripten"), feature = "develop"))]
        Commands::Develop { command } => cmd_develop::run(command),
        Commands::P { command } => cmd_p::run(command, cli.pretty, &config),
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn develop_subcommand_only_with_the_develop_feature() {
        let cli = super::Cli::command();
        // `path d` (with `develop` as its visible alias), only with the feature.
        assert_eq!(
            cli.find_subcommand("d").is_some(),
            cfg!(feature = "develop")
        );
        assert_eq!(
            cli.find_subcommand("develop").is_some(),
            cfg!(feature = "develop")
        );
        // The development tools never sit at the top level, in any build.
        assert!(cli.find_subcommand("goldens").is_none());
        assert!(cli.find_subcommand("webmock").is_none());
        #[cfg(all(not(target_os = "emscripten"), feature = "develop"))]
        {
            let d = cli.find_subcommand("d").unwrap();
            for name in ["baseline", "goldens", "webmock", "model", "agents"] {
                assert!(d.find_subcommand(name).is_some(), "path d {name}");
            }
        }
    }
}
