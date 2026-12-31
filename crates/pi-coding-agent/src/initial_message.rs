//! The first prompt of a run, built the way upstream does it.
//!
//! Port of `cli/initial-message.ts` plus `prepareInitialMessage` in
//! `main.ts`: piped stdin, the text of the `@file` arguments and the first
//! positional message are concatenated (in that order, no separator) into
//! one initial prompt; images from `@file` arguments ride along with it; the
//! remaining messages are sent one after another.

use pi_protocol::ImageContent;

use crate::file_processor::{process_file_arguments, FileError};

/// What the run sends first, and what it sends after.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InitialMessages {
    /// The combined first prompt, when there is anything to send.
    pub initial: Option<String>,
    /// Images attached to the first prompt.
    pub images: Vec<ImageContent>,
    /// Messages sent sequentially after the first prompt.
    pub rest: Vec<String>,
}

impl InitialMessages {
    /// True when nothing at all would be sent.
    pub fn is_empty(&self) -> bool {
        self.initial.is_none() && self.rest.is_empty()
    }
}

/// Combine stdin, `@file` text and the first message
/// (upstream `buildInitialMessage`).
///
/// `stdin` is the already trimmed piped content; upstream treats empty
/// stdin as absent.
pub fn build_initial_messages(
    messages: &[String],
    stdin: Option<&str>,
    file_text: &str,
    file_images: Vec<ImageContent>,
) -> InitialMessages {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(stdin) = stdin {
        parts.push(stdin);
    }
    if !file_text.is_empty() {
        parts.push(file_text);
    }
    let (first, rest) = match messages.split_first() {
        Some((first, rest)) => (Some(first.as_str()), rest.to_vec()),
        None => (None, Vec::new()),
    };
    if let Some(first) = first {
        parts.push(first);
    }
    InitialMessages {
        initial: (!parts.is_empty()).then(|| parts.concat()),
        images: file_images,
        rest,
    }
}

/// [`build_initial_messages`] after processing `file_args`
/// (upstream `prepareInitialMessage`).
pub fn prepare_initial_messages(
    messages: &[String],
    file_args: &[String],
    stdin: Option<&str>,
) -> Result<InitialMessages, FileError> {
    let stdin = stdin.map(str::trim).filter(|content| !content.is_empty());
    if file_args.is_empty() {
        return Ok(build_initial_messages(messages, stdin, "", Vec::new()));
    }
    let files = process_file_arguments(file_args)?;
    let mut built = build_initial_messages(messages, stdin, &files.text, files.images);
    // The session-side half of upstream's `@file` image handling: the file
    // processor only converted the images, and `_normalizePromptImages`
    // resizes them when the prompt is sent, appending its hints to the text.
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let settings = crate::image::ImageSettings::load(&cwd);
    let (images, hints) =
        crate::image::normalize_prompt_images(std::mem::take(&mut built.images), &settings);
    built.images = images;
    if !hints.is_empty() {
        if let Some(initial) = built.initial.as_mut() {
            initial.push_str("\n\n");
            initial.push_str(&hints.join("\n"));
        }
    }
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn stdin_files_and_first_message_are_concatenated() {
        let built = build_initial_messages(
            &strings(&["first", "second"]),
            Some("piped"),
            "<file name=\"a\">\nA\n</file>\n",
            Vec::new(),
        );
        assert_eq!(
            built.initial.as_deref(),
            Some("piped<file name=\"a\">\nA\n</file>\nfirst")
        );
        assert_eq!(built.rest, strings(&["second"]));
    }

    #[test]
    fn nothing_to_send_is_empty() {
        let built = prepare_initial_messages(&[], &[], Some("   ")).expect("builds");
        assert!(built.is_empty());
    }
}
