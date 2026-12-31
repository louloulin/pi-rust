//! TS-compatible argv preprocessing.
//!
//! Upstream `cli/args.ts` is a hand-written loop: short aliases such as
//! `-nt` / `-xt`, positional messages, standalone `@file` arguments and `--`
//! all fall out of it. clap cannot express those directly (a multi-character
//! short like `-nt` would be read as `-n t`, i.e. `--name t`), so this module
//! walks argv once, rewrites every recognised flag into its long `--flag=value`
//! form and pulls the positional messages and `@file` arguments out. clap then
//! only ever sees flags (plus a subcommand and its own arguments).

use std::ffi::OsString;

/// Result of [`prepare`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreparedArgv {
    /// The argv clap parses: program name, flags in long form and, when a
    /// subcommand was named, the subcommand with its raw arguments.
    pub argv: Vec<OsString>,
    /// Positional messages, in command-line order (upstream `messages`).
    pub messages: Vec<String>,
    /// Standalone `@path` arguments without the `@` (upstream `fileArgs`).
    pub file_args: Vec<String>,
    /// Unknown `--name[=value]` options (upstream `unknownFlags`):
    /// `Some(value)` for `--name=value` or `--name value` (the next argument
    /// is taken when it is not an option or `@file`), `None` for a bare flag.
    pub unknown_flags: Vec<(String, Option<String>)>,
}

/// Flags that always take the next argument as their value (upstream
/// consumes it even when it starts with `-`).
const VALUE_FLAGS: &[&str] = &[
    "provider",
    "api-key",
    "extension",
    "extensions-dir",
    "thinking",
    "permission",
    "model",
    "system-prompt",
    "models",
    "append-system-prompt",
    "tools",
    "exclude-tools",
    "theme",
    "skill",
    "prompt-template",
    "session-dir",
    "storage",
    "session",
    "session-id",
    "name",
    "fork",
    "output-format",
    "max-turns",
];

/// Value flags whose value must not look like a flag (upstream reports a
/// missing value instead of consuming the next option).
const STRICT_VALUE_FLAGS: &[&str] = &["mode", "use-theme", "tui-mode"];

/// Boolean flags passed through unchanged.
const BOOL_FLAGS: &[&str] = &[
    "help",
    "version",
    "continue",
    "rpc",
    "yolo",
    "clear-history",
    "no-extensions",
    "no-mcp",
    "no-builtin-tools",
    "no-tools",
    "verbose",
    "offline",
    "no-skills",
    "no-context-files",
    "no-header",
    "no-themes",
    "no-prompt-templates",
    "approve",
    "no-approve",
    "no-session",
];

/// Subcommands clap parses. The package / config / auth / mcp words are
/// dispatched on the raw argv before this module runs (upstream `main.ts`);
/// `mcp` is listed too so flags placed before it still reach it. The rest
/// are Rust extensions kept working. Any other first word is a message.
const SUBCOMMANDS: &[&str] = &[
    "version",
    "mcp",
    "update-models",
    "interactive",
    "print",
    "rpc",
    "list-models",
    "session",
    "help",
];

/// Long options with special value handling in [`prepare`].
const SPECIAL_FLAGS: &[&str] = &["print", "resume", "list-models", "export"];

/// Whether `name` is an option this CLI knows (anything else is an
/// extension flag candidate).
fn is_known_long(name: &str) -> bool {
    VALUE_FLAGS.contains(&name)
        || STRICT_VALUE_FLAGS.contains(&name)
        || BOOL_FLAGS.contains(&name)
        || SPECIAL_FLAGS.contains(&name)
}

/// Upstream short aliases (plus this port's `-x`) and their long names.
fn short_alias(arg: &str) -> Option<&'static str> {
    Some(match arg {
        "-h" => "help",
        "-v" => "version",
        "-p" => "print",
        "-c" => "continue",
        "-r" => "resume",
        "-t" => "tools",
        "-xt" | "-x" => "exclude-tools",
        "-e" => "extension",
        "-n" => "name",
        "-a" => "approve",
        "-na" => "no-approve",
        "-np" => "no-prompt-templates",
        "-nt" => "no-tools",
        "-nbt" => "no-builtin-tools",
        "-ne" => "no-extensions",
        "-ns" => "no-skills",
        "-nc" => "no-context-files",
        _ => return None,
    })
}

/// Whether `--resume <next>` should take `next` as a session reference.
///
/// Upstream's `--resume` is a boolean that opens the picker; this port also
/// accepts `--resume <id|path>`. Only arguments that look like a session
/// file or an id are taken, so `pi --resume "fix the bug"` stays a message.
fn looks_like_session_ref(next: &str) -> bool {
    if next.is_empty() || next.starts_with('-') || next.starts_with('@') {
        return false;
    }
    if next.ends_with(".jsonl") || next.ends_with(".sqlite") {
        return true;
    }
    next.len() >= 8 && next.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn push_long(argv: &mut Vec<OsString>, name: &str, value: Option<&str>) {
    argv.push(OsString::from(match value {
        Some(value) => format!("--{name}={value}"),
        None => format!("--{name}"),
    }));
}

/// Rewrite `args` (program name first) into the form clap parses.
///
/// Returns `Err` with upstream's `Unknown option: <arg>` message for an
/// unrecognised single-dash option, which clap would otherwise misread as a
/// short flag with an attached value.
pub fn prepare<I>(args: I) -> Result<PreparedArgv, String>
where
    I: IntoIterator<Item = OsString>,
{
    let raw: Vec<String> = args
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .unwrap_or_else(|os| os.to_string_lossy().into_owned())
        })
        .collect();
    let mut out = PreparedArgv::default();
    let mut iter = raw.into_iter();
    if let Some(program) = iter.next() {
        out.argv.push(OsString::from(program));
    }
    let args: Vec<String> = iter.collect();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next = args.get(i + 1).map(String::as_str);
        i += 1;

        if arg == "--" {
            for positional in &args[i..] {
                push_positional(&mut out, positional);
            }
            break;
        }

        // `--flag=value` keeps its value; only the name is checked. An
        // unknown name is an extension flag candidate (upstream
        // `unknownFlags`).
        if let Some(body) = arg.strip_prefix("--") {
            if let Some((name, value)) = body.split_once('=') {
                if is_known_long(name) {
                    out.argv.push(OsString::from(arg));
                } else {
                    out.unknown_flags
                        .push((name.to_string(), Some(value.to_string())));
                }
                continue;
            }
        }

        let long = if let Some(body) = arg.strip_prefix("--") {
            Some(body)
        } else if arg.starts_with('-') && arg.len() > 1 {
            match short_alias(arg) {
                Some(long) => Some(long),
                None => return Err(format!("Unknown option: {arg}")),
            }
        } else {
            None
        };

        let Some(long) = long else {
            if let Some(path) = arg.strip_prefix('@') {
                out.file_args.push(path.to_string());
                continue;
            }
            if out.messages.is_empty() && out.file_args.is_empty() && SUBCOMMANDS.contains(&arg) {
                out.argv.push(OsString::from(arg));
                out.argv.extend(args[i..].iter().map(OsString::from));
                break;
            }
            out.messages.push(arg.to_string());
            continue;
        };

        match long {
            // Upstream `printHelp` (with extension flags) answers a top-level
            // `--help`; see `Cli::help`.
            "help" => push_long(&mut out.argv, "pi-help", None),
            "print" => {
                push_long(&mut out.argv, "print", None);
                // Upstream: the next argument is the message unless it is an
                // `@file` or an option (`---` still counts as text).
                if let Some(next) = next {
                    if !next.starts_with('@') && (!next.starts_with('-') || next.starts_with("---"))
                    {
                        out.messages.push(next.to_string());
                        i += 1;
                    }
                }
            }
            "resume" => match next.filter(|next| looks_like_session_ref(next)) {
                Some(reference) => {
                    push_long(&mut out.argv, "resume", Some(reference));
                    i += 1;
                }
                None => push_long(&mut out.argv, "resume", None),
            },
            "list-models" => match next.filter(|n| !n.starts_with('-') && !n.starts_with('@')) {
                Some(search) => {
                    push_long(&mut out.argv, "list-models", Some(search));
                    i += 1;
                }
                None => push_long(&mut out.argv, "list-models", None),
            },
            "export" => {
                out.argv.push(OsString::from("--export"));
                if let Some(input) = next {
                    out.argv.push(OsString::from(input));
                    i += 1;
                    // Upstream takes the output path from the first message.
                    if let Some(output) = args
                        .get(i)
                        .filter(|n| !n.starts_with('-') && !n.starts_with('@') && !n.is_empty())
                    {
                        out.argv.push(OsString::from(output));
                        i += 1;
                    }
                }
            }
            name if VALUE_FLAGS.contains(&name) => match next {
                Some(value) => {
                    push_long(&mut out.argv, name, Some(value));
                    i += 1;
                }
                None => push_long(&mut out.argv, name, None),
            },
            name if STRICT_VALUE_FLAGS.contains(&name) => match next {
                Some(value) if !value.starts_with('-') => {
                    push_long(&mut out.argv, name, Some(value));
                    i += 1;
                }
                _ => push_long(&mut out.argv, name, None),
            },
            name if BOOL_FLAGS.contains(&name) => push_long(&mut out.argv, name, None),
            // Unknown long flag: an extension flag candidate. Upstream takes
            // the next argument as its value unless it is an option or an
            // `@file`; `main` rejects names no extension registered.
            other => match next.filter(|n| !n.starts_with('-') && !n.starts_with('@')) {
                Some(value) => {
                    out.unknown_flags
                        .push((other.to_string(), Some(value.to_string())));
                    i += 1;
                }
                None => out.unknown_flags.push((other.to_string(), None)),
            },
        }
    }
    Ok(out)
}

fn push_positional(out: &mut PreparedArgv, arg: &str) {
    match arg.strip_prefix('@') {
        Some(path) => out.file_args.push(path.to_string()),
        None => out.messages.push(arg.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> PreparedArgv {
        let mut full = vec![OsString::from("pi")];
        full.extend(args.iter().map(OsString::from));
        prepare(full).expect("prepares")
    }

    fn argv(prepared: &PreparedArgv) -> Vec<String> {
        prepared.argv[1..]
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn positional_messages_and_file_args_are_split_out() {
        let out = run(&["hello", "@a.txt", "world"]);
        assert_eq!(out.messages, vec!["hello", "world"]);
        assert_eq!(out.file_args, vec!["a.txt"]);
        assert!(argv(&out).is_empty());
    }

    #[test]
    fn multi_char_short_flags_never_become_name() {
        let out = run(&[
            "-nt", "-nbt", "-ne", "-ns", "-nc", "-np", "-na", "-xt", "read",
        ]);
        assert_eq!(
            argv(&out),
            vec![
                "--no-tools",
                "--no-builtin-tools",
                "--no-extensions",
                "--no-skills",
                "--no-context-files",
                "--no-prompt-templates",
                "--no-approve",
                "--exclude-tools=read",
            ]
        );
    }

    #[test]
    fn print_takes_the_next_message_but_not_a_file() {
        let out = run(&["-p", "hi", "there"]);
        assert_eq!(argv(&out), vec!["--print"]);
        assert_eq!(out.messages, vec!["hi", "there"]);

        let out = run(&["-p", "@f.txt"]);
        assert!(out.messages.is_empty());
        assert_eq!(out.file_args, vec!["f.txt"]);
    }

    #[test]
    fn continue_does_not_swallow_the_message() {
        let out = run(&["-c", "go on"]);
        assert_eq!(argv(&out), vec!["--continue"]);
        assert_eq!(out.messages, vec!["go on"]);
    }

    #[test]
    fn resume_is_boolean_unless_given_a_session_reference() {
        let out = run(&["-r", "fix it"]);
        assert_eq!(argv(&out), vec!["--resume"]);
        assert_eq!(out.messages, vec!["fix it"]);

        let out = run(&["--resume", "0192abcd-ef01"]);
        assert_eq!(argv(&out), vec!["--resume=0192abcd-ef01"]);
    }

    #[test]
    fn double_dash_ends_options() {
        let out = run(&["--", "-p", "@x"]);
        assert_eq!(out.messages, vec!["-p"]);
        assert_eq!(out.file_args, vec!["x"]);
    }

    #[test]
    fn subcommands_pass_through_but_other_words_are_messages() {
        let out = run(&["--model", "a/b", "session", "list"]);
        assert_eq!(argv(&out), vec!["--model=a/b", "session", "list"]);
        assert!(out.messages.is_empty());

        let out = run(&["explain", "list"]);
        assert_eq!(out.messages, vec!["explain", "list"]);
    }

    #[test]
    fn unknown_short_option_is_an_error() {
        let err = prepare(["pi", "-zz"].map(OsString::from)).expect_err("rejected");
        assert_eq!(err, "Unknown option: -zz");
    }

    #[test]
    fn unknown_long_flags_become_extension_flags() {
        let out = run(&["--plan", "--mode-x=fast", "--ssh", "host", "hello"]);
        assert_eq!(
            out.unknown_flags,
            vec![
                ("plan".to_string(), None),
                ("mode-x".to_string(), Some("fast".to_string())),
                ("ssh".to_string(), Some("host".to_string())),
            ]
        );
        assert_eq!(out.messages, vec!["hello"]);
        assert!(argv(&out).is_empty());
    }

    #[test]
    fn value_flags_keep_dash_values() {
        let out = run(&["--append-system-prompt", "-be terse"]);
        assert_eq!(argv(&out), vec!["--append-system-prompt=-be terse"]);
    }
}
