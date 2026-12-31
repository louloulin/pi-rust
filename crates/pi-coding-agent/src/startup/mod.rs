//! Interactive startup flow — the pieces upstream runs between argument
//! parsing and the first frame (`main.ts`, `cli/startup-ui.ts`,
//! `interactive-mode.ts`).
//!
//! Each concern is its own module with one small entry point:
//!
//! * [`first_time_setup`] — theme / analytics choice on a fresh install
//!   (`PI_EXPERIMENTAL` only, like upstream).
//! * [`trust_prompt`] — "Trust project folder?" before project resources
//!   load (`resolveProjectTrusted` with `defaultProjectTrust`).
//! * [`cwd_check`] — the stored session's working directory is gone.
//! * [`changelog_notice`] — "What's New" after an update
//!   (`lastChangelogVersion`, `collapseChangelog`).
//! * [`version_check`] — the background "new version" check.
//!
//! The prompts that run before the TUI exists share [`selector`], a small
//! inline list on the terminal.

pub mod changelog_notice;
pub mod cwd_check;
pub mod first_time_setup;
pub mod selector;
pub mod trust_prompt;
pub mod version_check;
