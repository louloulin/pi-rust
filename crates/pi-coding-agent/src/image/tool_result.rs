//! Tool-result image normalization — port of `utils/tool-result-images.ts`.
//!
//! `read` and `@file` already run their images through
//! [`process_image`](super::process::process_image), but tools that produce
//! images themselves (extensions, MCP bridges, screenshot tools) hand back
//! arbitrary base64 payloads. An oversized one makes the provider reject the
//! whole conversation, so they are normalized once, as they enter history.

use base64::Engine as _;
use pi_protocol::{Content, ImageContent};

use super::process::{process_image_async, ProcessImageOptions, ProcessedImage};

/// Normalize every image block in `content` (upstream
/// `normalizeToolResultImages`). Returns `None` when nothing changed, so the
/// caller can keep the original blocks.
///
/// A block that cannot be processed is kept as it is: the tool already
/// produced it, and dropping it would silently delete its output.
pub async fn normalize_tool_result_images(
    content: &[Content],
    options: ProcessImageOptions,
) -> Option<Vec<Content>> {
    if !content
        .iter()
        .any(|block| matches!(block, Content::Image(_)))
    {
        return None;
    }

    let mut normalized = Vec::with_capacity(content.len());
    let mut changed = false;
    for block in content {
        let Content::Image(image) = block else {
            normalized.push(block.clone());
            continue;
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(image.data.trim()) else {
            normalized.push(block.clone());
            continue;
        };
        match process_image_async(bytes, image.mime_type.clone(), options).await {
            ProcessedImage::Ok {
                data,
                mime_type,
                hints,
            } => {
                if data == image.data && mime_type == image.mime_type && hints.is_empty() {
                    normalized.push(block.clone());
                    continue;
                }
                normalized.push(Content::Image(ImageContent { mime_type, data }));
                if !hints.is_empty() {
                    normalized.push(Content::text(hints.join("\n")));
                }
                changed = true;
            }
            ProcessedImage::Omitted { .. } => normalized.push(block.clone()),
        }
    }
    changed.then_some(normalized)
}
