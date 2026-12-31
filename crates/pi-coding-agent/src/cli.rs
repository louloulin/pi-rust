//! CLI flag parser — mirrors the `pi` CLI surface from
//! `packages/coding-agent/src/cli.ts`.

use clap::{Parser, Subcommand};

use crate::print_mode::OutputFormat;

/// Top-level CLI parser.
///
/// `Clone` because `/reload` rebuilds the extension load from the same
/// inputs the launch used: the parse result is the record of them, and the
/// frame loop has no other way back to what `main` decided.
#[derive(Debug, Clone, Parser)]
#[command(name = "pi", about = "Rust port of the Pi coding agent")]
pub struct Cli {
    /// Subcommand to run. Defaults to interactive mode when omitted.
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Provider name (default: google). Mirrors `pi --provider`.
    #[arg(long = "provider", value_name = "NAME")]
    pub provider: Option<String>,

    /// API key for the provider. Mirrors `pi --api-key`.
    #[arg(long = "api-key", value_name = "KEY")]
    pub api_key: Option<String>,

    /// Path to a single extension file (or directory) to load for this
    /// run only (matches `pi -e <path>` in the TS CLI). Repeatable.
    #[arg(short = 'e', long = "extension", value_name = "PATH")]
    pub extension: Vec<std::path::PathBuf>,

    /// Extra directory to scan for JS / TypeScript extensions. The
    /// default search paths (`~/.pi/agent/extensions/` and
    /// `.pi/extensions/`) are always searched unless `--no-extensions`
    /// is set. Repeatable.
    #[arg(long = "extensions-dir", value_name = "DIR")]
    pub extensions_dir: Vec<std::path::PathBuf>,

    /// Disable extension loading entirely: the default search paths,
    /// `-e` and `--extensions-dir` are all ignored, so the agent ships
    /// only the built-in tool bundle.
    #[arg(long = "no-extensions", conflicts_with_all = ["extension", "extensions_dir"])]
    pub no_extensions: bool,

    /// Disable built-in MCP support: no servers connect and no MCP tools.
    /// Mirrors `pi --no-mcp`.
    #[arg(long = "no-mcp")]
    pub no_mcp: bool,

    /// Show the help text (with extension-registered flags) and exit.
    /// Handled by `main` after extensions load, as upstream `printHelp`
    /// does: [`crate::cli_argv::prepare`] rewrites a top-level `-h` /
    /// `--help` to this hidden spelling, so clap's own help only answers
    /// for subcommands.
    #[arg(id = "pi-help", long = "pi-help", hide = true)]
    pub help: bool,

    /// Thinking level (off, minimal, low, medium, high, xhigh, max).
    /// Mirrors `pi --thinking`.
    #[arg(long = "thinking", value_name = "LEVEL")]
    pub thinking: Option<String>,

    /// Permission profile. `default` blocks every tool with filesystem /
    /// shell side effects; `yolo` allows everything. Mirrors `pi --permission`
    /// / `pi --yolo` (TS `permissionMode` in settings.json).
    #[arg(long = "permission", value_name = "MODE")]
    pub permission: Option<String>,

    /// Shortcut for `--permission yolo`.
    #[arg(long = "yolo")]
    pub yolo: bool,

    /// Print mode (`-p` / `--print`): send the prompt(s), print the
    /// result, exit. Through [`Cli::try_parse_from_args`] the following
    /// message lands in [`Cli::messages`] (upstream semantics); a raw clap
    /// parse keeps it here as the inline prompt.
    #[arg(long, value_name = "PROMPT", num_args = 0..=1, default_missing_value = "")]
    pub print: Option<String>,

    /// RPC mode — stream JSON events on stdout and read JSON-RPC requests
    /// on stdin (matches `pi --rpc` in the TS CLI).
    #[arg(long)]
    pub rpc: bool,

    /// Delete the cross-session prompt history (`~/.pi/agent/history.jsonl`)
    /// and exit.
    ///
    /// The explicit cleanup entry point for the composer history: `/clear`
    /// leaves the file alone (upstream parity) and the TUI never deletes it as
    /// a side effect of a keystroke, so clearing it is a deliberate command.
    /// Prints the path it cleared.
    #[arg(long)]
    pub clear_history: bool,

    /// Default model — accepts `<provider>/<model-id>` (e.g.
    /// `faux/faux-model`). Mirrors `pi --model` in the TS CLI.
    #[arg(long, value_name = "PROVIDER/MODEL")]
    pub model: Option<String>,

    /// Override the system prompt. Mirrors `pi --system-prompt`.
    #[arg(long = "system-prompt", value_name = "TEXT")]
    pub system_prompt: Option<String>,

    /// Comma-separated list of model patterns for Ctrl+P cycling.
    /// Mirrors `pi --models`.
    #[arg(long = "models", value_name = "PATTERNS")]
    pub models: Option<String>,

    /// Append text to the system prompt. Mirrors `pi --append-system-prompt`.
    #[arg(long, value_name = "TEXT")]
    pub append_system_prompt: Vec<String>,

    /// Comma-separated list of tool names to enable. Mirrors `pi --tools`.
    #[arg(long = "tools", short = 't', value_name = "TOOLS")]
    pub tools: Option<String>,

    /// Comma-separated list of tool names to disable. Mirrors `pi --exclude-tools`.
    #[arg(long = "exclude-tools", short = 'x', value_name = "TOOLS")]
    pub exclude_tools: Option<String>,

    /// Disable built-in tools but keep extension/custom tools enabled.
    /// Mirrors `pi --no-builtin-tools`.
    #[arg(long = "no-builtin-tools")]
    pub no_builtin_tools: bool,

    /// Theme name to use. Mirrors `pi --theme`.
    #[arg(long = "theme", value_name = "NAME")]
    pub theme: Option<String>,

    /// Disable all tools (built-in and extension). Mirrors `pi --no-tools`.
    #[arg(long = "no-tools")]
    pub no_tools: bool,

    /// Enable verbose output. Mirrors `pi --verbose`.
    ///
    /// No short form: upstream binds `-v` to `--version`, and a port that
    /// bound the same keystroke to `--verbose` would answer a different
    /// question than the CLI it is a port of.
    #[arg(long = "verbose")]
    pub verbose: bool,

    /// Run in offline mode (no network requests). Mirrors `pi --offline`.
    #[arg(long = "offline")]
    pub offline: bool,

    /// List the models in the catalogue, then exit. Mirrors
    /// `pi --list-models [search]`: the optional value is a fuzzy search
    /// over `provider/model`, so `pi --list-models sonnet` narrows the
    /// table instead of starting a session.
    #[arg(
        long = "list-models",
        value_name = "SEARCH",
        num_args = 0..=1,
        default_missing_value = ""
    )]
    pub list_models: Option<String>,

    /// Print the pi version, then exit. Mirrors `pi --version` / `pi -v`.
    #[arg(long = "version", short = 'v')]
    pub version: bool,

    /// Output mode: `text` (default), `json` (NDJSON event stream) or `rpc`.
    /// Mirrors `pi --mode`, which selects the same three surfaces this port
    /// spells `--output-format` / `--rpc`.
    #[arg(long = "mode", value_name = "MODE")]
    pub mode: Option<String>,

    /// Load a skill file or directory for this run only. The default
    /// locations (`~/.pi/agent/skills` and `.pi/skills`) are always
    /// searched unless `--no-skills` is set. Repeatable. Mirrors
    /// `pi --skill`.
    #[arg(long = "skill", value_name = "PATH")]
    pub skill: Vec<std::path::PathBuf>,

    /// Disable skill discovery and loading (`--no-skills`, `-ns` in the
    /// TS CLI).
    #[arg(long = "no-skills")]
    pub no_skills: bool,

    /// Disable `AGENTS.md` / `CLAUDE.md` discovery and loading
    /// (`--no-context-files`, `-nc` in the TS CLI).
    #[arg(long = "no-context-files")]
    pub no_context_files: bool,

    /// Suppress the built-in startup header (the key-hint screen printed
    /// above the transcript on entry). Only shown by interactive mode, and
    /// `app.tools.expand` opens its full hint list at runtime. The TS CLI
    /// spells this as the `quietStartup` setting instead.
    #[arg(long = "no-header")]
    pub no_header: bool,

    /// TUI mode: `regular` or `fullscreen` (default). Mirrors `pi --tui-mode`.
    #[arg(long = "tui-mode", value_name = "MODE")]
    pub tui_mode: Option<String>,

    /// Disable theme discovery and loading (`--no-themes` in the TS CLI).
    #[arg(long = "no-themes")]
    pub no_themes: bool,

    /// Set the initial interactive theme for this run. Mirrors `pi --use-theme`.
    #[arg(long = "use-theme", value_name = "NAME")]
    pub use_theme: Option<String>,

    /// Export a session file to HTML and exit.
    ///
    /// Usage: `pi --export <session.jsonl> [output.html]`. Without an
    /// output path the HTML is written in the current working directory as
    /// `pi-session-<input-basename>.html`. Mirrors `pi --export` in the TS
    /// CLI. `--export` runs before any provider credentials are resolved.
    #[arg(long = "export", value_names = ["SESSION", "OUTPUT"], num_args = 1..=2)]
    pub export: Option<Vec<std::path::PathBuf>>,

    /// Load a prompt template file or directory for this run only. The
    /// default locations (`~/.pi/agent/prompts` and `.pi/prompts`) are
    /// always searched unless `--no-prompt-templates` is set.
    /// Repeatable. Mirrors `pi --prompt-template`.
    #[arg(long = "prompt-template", value_name = "PATH")]
    pub prompt_template: Vec<std::path::PathBuf>,

    /// Disable prompt template discovery and loading
    /// (`--no-prompt-templates`, `-np` in the TS CLI).
    #[arg(long = "no-prompt-templates")]
    pub no_prompt_templates: bool,

    /// Trust the current project's `.pi` resources for this run
    /// (`--approve`, `-a` in the TS CLI). Overrides any saved decision.
    #[arg(long = "approve", short = 'a', conflicts_with = "no_approve")]
    pub approve: bool,

    /// Ignore the current project's `.pi` resources for this run, even if
    /// a saved decision trusts them (`--no-approve`, `-na` in the TS CLI).
    #[arg(long = "no-approve")]
    pub no_approve: bool,

    /// Path to a session directory. Defaults to
    /// `~/.pi/agent/sessions/--<encoded-cwd>--`, the layout upstream uses
    /// so both builds find each other's sessions.
    #[arg(long, value_name = "PATH")]
    pub session_dir: Option<std::path::PathBuf>,

    /// Session storage backend for the headless surfaces (`--print`,
    /// `--rpc`, `pi session`).
    ///
    /// `jsonl` (the default) writes upstream's append-only
    /// `<ISO>_<uuid>.jsonl`; `sqlite` writes the `pi-session` database the
    /// interactive TUI uses. Not a pi-rust addition — upstream has no
    /// `--storage`; it exists because this port has two backends and the
    /// default one changed.
    #[arg(long, value_name = "BACKEND", default_value = "jsonl")]
    pub storage: String,

    /// Open the session picker (`--resume` / `-r`, upstream's boolean).
    /// `--resume=<id|path>` (or `--resume <id>` when the value looks like a
    /// session id or file) resumes that session directly — a Rust extension.
    #[arg(long, value_name = "SESSION", num_args = 0..=1, default_missing_value = "")]
    pub resume: Option<String>,

    /// Continue the most recent session (`--continue` / `-c`). The Rust
    /// extension `--continue=<id>` attaches that exact session.
    #[arg(long, value_name = "SESSION", conflicts_with_all = ["resume"])]
    pub r#continue_: Option<Option<String>>,

    /// Attach a specific session by id or path. An id that matches no
    /// stored session starts a new session with that id.
    #[arg(long, value_name = "SESSION")]
    pub session: Option<String>,

    /// Use exact project session ID, creating it if missing.
    /// Mirrors `pi --session-id`.
    #[arg(long = "session-id", value_name = "ID")]
    pub session_id: Option<String>,

    /// Set the session display name. Persisted to the session store, so it
    /// survives a later `--resume` / `/resume`. Mirrors `pi --name` / `-n`.
    #[arg(long = "name", short = 'n', value_name = "NAME")]
    pub name: Option<String>,

    /// Fork a specific session into a new session. Mirrors `pi --fork`.
    #[arg(long = "fork", value_name = "SESSION")]
    pub fork: Option<String>,

    /// Don't save session (ephemeral mode). Mirrors `pi --no-session`.
    #[arg(long = "no-session")]
    pub no_session: bool,

    /// Output format for print mode. `text` streams the final reply on
    /// stdout (default); `json` emits a single JSON object at the end
    /// of the turn; `json-events` streams NDJSON event objects as they
    /// arrive (matches the RPC-mode wire shape).
    #[arg(long, value_name = "FORMAT", default_value = "text")]
    pub output_format: OutputFormat,

    /// Hard cap on the number of agent turns the print mode will run.
    /// Exceeding the cap forces the turn to end and exits with code 1.
    /// `0` disables the cap.
    #[arg(long, value_name = "N", default_value_t = 0u32)]
    pub max_turns: u32,

    /// Positional messages (upstream `messages`), filled by
    /// [`crate::cli_argv::prepare`]. The first becomes the initial prompt;
    /// the rest are sent one after another.
    #[arg(skip)]
    pub messages: Vec<String>,

    /// Standalone `@path` arguments (upstream `fileArgs`), filled by
    /// [`crate::cli_argv::prepare`].
    #[arg(skip)]
    pub file_args: Vec<String>,

    /// Unknown `--flag[=value]` options (upstream `unknownFlags`), filled by
    /// [`crate::cli_argv::prepare`]: `Some(value)` for `--flag value` /
    /// `--flag=value`, `None` for a bare `--flag`. They are extension flags
    /// when a loaded extension registered the name, an error otherwise.
    #[arg(skip)]
    pub extension_flags: Vec<(String, Option<String>)>,
}

impl Cli {
    /// The `--storage` backend, or `None` when the value is not one the
    /// port knows (the caller reports the valid set and exits 1).
    pub fn storage_kind(&self) -> Option<crate::session_store::StorageKind> {
        crate::session_store::StorageKind::parse(&self.storage)
    }

    /// `Some(true)` for `--approve`, `Some(false)` for `--no-approve`,
    /// `None` when neither flag was passed.
    pub fn trust_override(&self) -> Option<bool> {
        if self.approve {
            Some(true)
        } else if self.no_approve {
            Some(false)
        } else {
            None
        }
    }

    /// Parse `std::env::args_os()` the way upstream `parseArgs` reads argv:
    /// see [`crate::cli_argv`] for the alias / positional handling.
    pub fn parse_with_aliases() -> Self {
        match Self::try_parse_with_aliases() {
            Ok(cli) => cli,
            Err(err) => err.exit(),
        }
    }

    /// Same as [`Self::parse_with_aliases`] but returns clap's error
    /// instead of exiting, so the caller can control the exit code.
    pub fn try_parse_with_aliases() -> Result<Self, clap::Error> {
        Self::try_parse_from_args(std::env::args_os())
    }

    /// Parse an explicit argument list (program name first) with the same
    /// TS-compatible preprocessing as [`Self::parse_with_aliases`]. Used by
    /// tests (and embedders) that build their own argv.
    pub fn try_parse_from_args<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let prepared =
            crate::cli_argv::prepare(args.into_iter().map(Into::into)).map_err(|message| {
                clap::Error::raw(clap::error::ErrorKind::UnknownArgument, message)
            })?;
        let mut cli = Self::try_parse_from(prepared.argv)?;
        cli.messages = prepared.messages;
        cli.file_args = prepared.file_args;
        cli.extension_flags = prepared.unknown_flags;
        // `--print=<text>` keeps its inline prompt in `print`.
        if let Some(inline) = cli.print.as_deref().filter(|p| !p.is_empty()) {
            cli.messages.insert(0, inline.to_string());
        }
        if let Some(Command::Print { prompt }) = cli.command.as_ref() {
            if !prompt.is_empty() {
                cli.messages.insert(0, prompt.join(" "));
            }
        }
        Ok(cli)
    }

    /// Whether print mode was requested by flag or subcommand (`-p`,
    /// `--print`, `pi print`, `--mode json`).
    pub fn print_requested(&self) -> bool {
        self.print.is_some()
            || matches!(self.command, Some(Command::Print { .. }))
            || self.mode.as_deref() == Some("json")
    }

    /// `--continue` / `-c` was given (with or without the Rust `=<id>`).
    pub fn continue_requested(&self) -> bool {
        self.continue_.is_some()
    }

    /// `--resume` / `-r` without a value: open the session picker.
    pub fn resume_picker(&self) -> bool {
        self.resume.as_deref() == Some("")
    }

    /// `--resume=<id|path>`: the session to resume directly.
    pub fn resume_target(&self) -> Option<&str> {
        self.resume.as_deref().filter(|value| !value.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn ts_short_prompt_template_flags_are_normalised() {
        let cli = Cli::try_parse_from_args(["pi", "-np", "-na"]).expect("parses");
        assert!(cli.no_prompt_templates);
        assert!(cli.no_approve);
    }

    #[test]
    fn positional_messages_and_short_aliases_parse() {
        let cli = Cli::try_parse_from_args(["pi", "-p", "hi", "@a.md", "-nt", "-c", "more"])
            .expect("parses");
        assert!(cli.print_requested());
        assert!(cli.no_tools);
        assert!(cli.continue_requested());
        assert_eq!(cli.name, None);
        assert_eq!(cli.messages, vec!["hi".to_string(), "more".to_string()]);
        assert_eq!(cli.file_args, vec!["a.md".to_string()]);

        let cli = Cli::try_parse_from_args(["pi", "-r"]).expect("parses");
        assert!(cli.resume_picker());
    }

    #[test]
    fn parses_the_export_flag() {
        let cli = Cli::try_parse_from(["pi", "--export", "session.jsonl"]).expect("parses");
        assert_eq!(cli.export, Some(vec![PathBuf::from("session.jsonl")]));

        let cli =
            Cli::try_parse_from(["pi", "--export", "session.jsonl", "out.html"]).expect("parses");
        assert_eq!(
            cli.export,
            Some(vec![
                PathBuf::from("session.jsonl"),
                PathBuf::from("out.html")
            ])
        );

        // The optional second value must not swallow the next flag.
        let cli = Cli::try_parse_from_args(["pi", "--export", "session.jsonl", "--print", "hi"])
            .expect("parses");
        assert_eq!(cli.messages, vec!["hi".to_string()]);
        assert_eq!(cli.export, Some(vec![PathBuf::from("session.jsonl")]));
    }

    #[test]
    fn trust_flags_resolve_to_an_override() {
        let plain = Cli::try_parse_from(["pi", "--print", "hi"]).expect("parses");
        assert_eq!(plain.trust_override(), None);

        let approve = Cli::try_parse_from(["pi", "--approve", "--print", "hi"]).expect("parses");
        assert_eq!(approve.trust_override(), Some(true));
        let short = Cli::try_parse_from(["pi", "-a", "--print", "hi"]).expect("parses");
        assert_eq!(short.trust_override(), Some(true));

        let deny = Cli::try_parse_from(["pi", "--no-approve", "--print", "hi"]).expect("parses");
        assert_eq!(deny.trust_override(), Some(false));

        // The two flags contradict each other.
        assert!(Cli::try_parse_from(["pi", "--approve", "--no-approve", "--print", "hi"]).is_err());
    }
}

/// Subcommands — mirrors `pi <subcommand>` in the TS CLI.
#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Print the resolved version of pi + active providers.
    Version {
        /// Output format (`text` or `json`).
        #[arg(long, value_name = "FORMAT", default_value = "text")]
        output: OutputFormat,
    },
    /// Refresh the model catalog without changing installed packages.
    UpdateModels,
    /// Start an interactive session (the default when no subcommand
    /// is given).
    Interactive,
    /// Print mode — send a prompt, output result, exit (alias for
    /// `--print`).
    Print {
        /// Initial prompt.
        prompt: Vec<String>,
    },
    /// RPC mode — stream JSON events on stdout, accept JSON-RPC
    /// requests on stdin (alias for `--rpc`).
    Rpc,
    /// List built-in models — used by the `/model` slash command and
    /// the `--list-models` flag.
    ListModels {
        /// Optional fuzzy search over `provider/model`; the same filter
        /// `pi --list-models <search>` applies.
        search: Option<String>,
        /// Output format (`text` or `json`).
        #[arg(long, value_name = "FORMAT", default_value = "text")]
        output: OutputFormat,
    },
    /// `pi mcp <command>` — MCP server checks and OAuth sign-in. The
    /// arguments are handed to [`crate::mcp::cli::run`] unparsed.
    Mcp {
        /// Arguments after `mcp`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Session management subcommands (`list`, `show`, `export`,
    /// `migrate`). See [`SessionCommand`].
    Session {
        /// Session sub-action.
        #[command(subcommand)]
        action: SessionCommand,
    },
}

/// `pi session <action>` subcommands.
#[derive(Debug, Subcommand, Clone)]
pub enum SessionCommand {
    /// List every session in the session directory.
    List {
        /// Optional path to one session file; defaults to every session
        /// under the session directory, JSONL and SQLite alike.
        #[arg(long, value_name = "PATH")]
        database: Option<std::path::PathBuf>,
    },
    /// Print one session's message count and aggregated usage.
    ///
    /// The cached `sessions` projection is returned, but it is recomputed
    /// from `entries` + `usage_ledger` first; a disagreement is reported
    /// on stderr and as `"consistent": false` in the output.
    Stats {
        /// Session id to report on (matches the `id` field of the header).
        session_id: String,
        /// Path to the `.jsonl` transcript or `.sqlite` database holding
        /// the session.
        #[arg(long, value_name = "PATH")]
        database: std::path::PathBuf,
    },
    /// Show the entries of a single session as JSON Lines on stdout.
    Show {
        /// Session id to show (matches the `id` field of the header).
        session_id: String,
        /// Path to the `.jsonl` transcript or `.sqlite` database holding
        /// the session.
        #[arg(long, value_name = "PATH")]
        database: std::path::PathBuf,
    },
    /// Export a session as JSON Lines.
    ///
    /// The output starts with the session header line, followed by one
    /// line per stored entry, and ends with a trailing newline — i.e. it
    /// is a valid input for `pi session migrate` again, and a `.jsonl`
    /// source is streamed byte-for-byte.
    ///
    /// Without `--output` the JSONL is printed to stdout. With
    /// `--output PATH` it is written to that file (its parent directory
    /// is created when missing) and a JSON summary is printed instead.
    Export {
        /// Session id to export.
        session_id: String,
        /// Path to the `.jsonl` transcript or `.sqlite` database holding
        /// the session.
        #[arg(long, value_name = "PATH")]
        database: std::path::PathBuf,
        /// Write the JSONL to this file instead of stdout.
        #[arg(long, value_name = "PATH")]
        output: Option<std::path::PathBuf>,
    },
    /// Migrate a Stage 4 JSONL session file into the SQLite backend.
    /// The original JSONL is preserved on disk; the migration is
    /// non-blocking on failure.
    Migrate {
        /// Path to the JSONL session file.
        jsonl_path: std::path::PathBuf,
        /// Optional destination path; defaults to `<jsonl-stem>.sqlite`
        /// alongside the source.
        #[arg(long, value_name = "PATH")]
        to: Option<std::path::PathBuf>,
    },
}
