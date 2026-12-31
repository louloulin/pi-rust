//! Extension preflight.
//!
//! Mirrors `pi_agent_rust::extension_preflight`. Before loading a
//! JS/WASM/native extension we run a static + descriptor-level
//! preflight to flag obvious problems:
//!
//! - descriptor fails [`crate::extension_validation::validate_descriptor`]
//! - JS source is empty or has no `register(api)` call
//! - WASM module has the wrong magic bytes
//! - file is too large for the host's limit
//!
//! Output is a [`PreflightReport`] — collected findings + an
//! overall verdict. The loader should refuse to load a file with
//! verdict `Fail`.

use std::path::Path;

use crate::extension_index::ExtensionKind;
use crate::extension_validation::{validate_descriptor, ValidationError};
use crate::native_runtime::NativeRustExtensionDescriptor;

#[derive(Debug, Clone, PartialEq, Eq)]
/// One thing worth knowing about an extension before it loads.
pub enum PreflightFinding {
    /// The native descriptor parsed but broke an invariant.
    DescriptorInvalid(ValidationError),
    /// The native descriptor was not valid JSON.
    DescriptorParseFailed(String),
    /// A JS extension file has no content.
    JsSourceEmpty,
    /// A JS extension never calls `pi.register` — it will expose nothing.
    JsNoRegisterCall,
    /// A `.wasm` file does not start with `\0asm`.
    WasmMagicMismatch,
    /// The file exceeds the configured size ceiling.
    TooLarge {
        /// Size of the file in bytes.
        size: u64,
        /// Ceiling that was exceeded.
        max: u64,
    },
    /// The path does not exist or is unreadable.
    MissingFile,
}

impl PreflightFinding {
    /// Whether this finding alone should stop the load.
    pub fn is_blocking(&self) -> bool {
        match self {
            PreflightFinding::DescriptorInvalid(_)
            | PreflightFinding::DescriptorParseFailed(_)
            | PreflightFinding::JsSourceEmpty
            | PreflightFinding::WasmMagicMismatch
            | PreflightFinding::TooLarge { .. }
            | PreflightFinding::MissingFile => true,
            PreflightFinding::JsNoRegisterCall => false,
        }
    }

    /// Stable name for logs and test assertions.
    pub fn label(&self) -> &'static str {
        match self {
            PreflightFinding::DescriptorInvalid(_) => "descriptor_invalid",
            PreflightFinding::DescriptorParseFailed(_) => "descriptor_parse_failed",
            PreflightFinding::JsSourceEmpty => "js_source_empty",
            PreflightFinding::JsNoRegisterCall => "js_no_register_call",
            PreflightFinding::WasmMagicMismatch => "wasm_magic_mismatch",
            PreflightFinding::TooLarge { .. } => "too_large",
            PreflightFinding::MissingFile => "missing_file",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The gate's decision.
pub enum PreflightVerdict {
    /// Load normally.
    Pass,
    /// Load, but surface the finding.
    Warn,
    /// Refuse the load.
    Fail,
}

#[derive(Debug, Clone)]
/// Everything preflight learned about one file.
pub struct PreflightReport {
    /// File the report is about.
    pub path: std::path::PathBuf,
    /// Extension kind inferred from the file extension.
    pub kind: ExtensionKind,
    /// Problems found while inspecting the file.
    pub findings: Vec<PreflightFinding>,
    /// The decision the gate reached.
    pub verdict: PreflightVerdict,
}

impl PreflightReport {
    /// Whether the extension may load.
    pub fn ok(&self) -> bool {
        matches!(
            self.verdict,
            PreflightVerdict::Pass | PreflightVerdict::Warn
        )
    }
}

/// Knobs for how strict the gate is.
pub struct PreflightOptions {
    /// Largest extension file preflight will accept, in bytes.
    pub max_size_bytes: u64,
}

impl Default for PreflightOptions {
    fn default() -> Self {
        Self {
            max_size_bytes: 4 * 1024 * 1024, // 4 MiB
        }
    }
}

/// WASM magic prefix `\\0asm`.
const WASM_MAGIC: &[u8; 4] = &[0x00, 0x61, 0x73, 0x6d];

/// Inspect `path` and report whether it is safe to load.
pub fn preflight(path: &Path, kind: ExtensionKind, opts: &PreflightOptions) -> PreflightReport {
    let mut findings = Vec::new();

    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => {
            findings.push(PreflightFinding::MissingFile);
            return finish(path, kind, findings);
        }
    };
    let size = meta.len();
    if size > opts.max_size_bytes {
        findings.push(PreflightFinding::TooLarge {
            size,
            max: opts.max_size_bytes,
        });
    }

    match kind {
        ExtensionKind::Js => preflight_js(path, &mut findings),
        ExtensionKind::Wasm => preflight_wasm(path, &mut findings),
        ExtensionKind::Native => preflight_native(path, &mut findings),
    }

    finish(path, kind, findings)
}

fn preflight_js(path: &Path, findings: &mut Vec<PreflightFinding>) {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => {
            findings.push(PreflightFinding::MissingFile);
            return;
        }
    };
    if src.trim().is_empty() {
        findings.push(PreflightFinding::JsSourceEmpty);
        return;
    }
    if !src.contains("register(") {
        findings.push(PreflightFinding::JsNoRegisterCall);
    }
}

fn preflight_wasm(path: &Path, findings: &mut Vec<PreflightFinding>) {
    let Ok(bytes) = std::fs::read(path) else {
        findings.push(PreflightFinding::MissingFile);
        return;
    };
    if bytes.len() < 4 || &bytes[..4] != WASM_MAGIC {
        findings.push(PreflightFinding::WasmMagicMismatch);
    }
}

fn preflight_native(path: &Path, findings: &mut Vec<PreflightFinding>) {
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => {
            findings.push(PreflightFinding::MissingFile);
            return;
        }
    };
    let descriptor: Result<NativeRustExtensionDescriptor, _> = serde_json::from_str(&text);
    match descriptor {
        Ok(d) => {
            if let Err(e) = validate_descriptor(&d) {
                findings.push(PreflightFinding::DescriptorInvalid(e));
            }
        }
        Err(e) => findings.push(PreflightFinding::DescriptorParseFailed(e.to_string())),
    }
}

fn finish(path: &Path, kind: ExtensionKind, findings: Vec<PreflightFinding>) -> PreflightReport {
    let verdict = if findings.iter().any(PreflightFinding::is_blocking) {
        PreflightVerdict::Fail
    } else if findings.is_empty() {
        PreflightVerdict::Pass
    } else {
        PreflightVerdict::Warn
    };
    PreflightReport {
        path: path.to_path_buf(),
        kind,
        findings,
        verdict,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp(name: &str, body: &[u8]) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        let unique = format!(
            "pi-preflight-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        p.push(format!("{unique}-{name}"));
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(body).unwrap();
        p
    }

    #[test]
    fn js_with_register_passes() {
        let p = write_temp(
            "ok.js",
            b"export default function(api) { api.register({}); }",
        );
        let r = preflight(&p, ExtensionKind::Js, &PreflightOptions::default());
        assert!(r.ok());
        assert_eq!(r.verdict, PreflightVerdict::Pass);
    }

    #[test]
    fn js_without_register_warns() {
        let p = write_temp("no-register.js", b"export const x = 1;");
        let r = preflight(&p, ExtensionKind::Js, &PreflightOptions::default());
        assert_eq!(r.verdict, PreflightVerdict::Warn);
        assert!(r
            .findings
            .iter()
            .any(|f| matches!(f, PreflightFinding::JsNoRegisterCall)));
    }

    #[test]
    fn js_empty_fails() {
        let p = write_temp("empty.js", b"   ");
        let r = preflight(&p, ExtensionKind::Js, &PreflightOptions::default());
        assert_eq!(r.verdict, PreflightVerdict::Fail);
    }

    #[test]
    fn wasm_magic_mismatch_fails() {
        let p = write_temp("bad.wasm", b"NOT_WASM");
        let r = preflight(&p, ExtensionKind::Wasm, &PreflightOptions::default());
        assert_eq!(r.verdict, PreflightVerdict::Fail);
    }

    #[test]
    fn wasm_correct_magic_passes() {
        let p = write_temp("ok.wasm", &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
        let r = preflight(&p, ExtensionKind::Wasm, &PreflightOptions::default());
        assert!(r.ok());
    }

    #[test]
    fn native_descriptor_invalid_fails() {
        let p = write_temp(
            "bad.json",
            br#"{"id":"","name":"x","version":"0.1","api_version":"1"}"#,
        );
        let r = preflight(&p, ExtensionKind::Native, &PreflightOptions::default());
        assert_eq!(r.verdict, PreflightVerdict::Fail);
        assert!(r
            .findings
            .iter()
            .any(|f| matches!(f, PreflightFinding::DescriptorInvalid(_))));
    }

    #[test]
    fn missing_file_fails() {
        let mut p = std::env::temp_dir();
        p.push("definitely-not-here-9999.json");
        let r = preflight(&p, ExtensionKind::Native, &PreflightOptions::default());
        assert_eq!(r.verdict, PreflightVerdict::Fail);
    }
}
