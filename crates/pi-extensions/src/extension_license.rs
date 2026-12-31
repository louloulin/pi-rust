//! Extension license classification.
//!
//! Mirrors `pi_agent_rust::extension_license`. Reads a license tag
//! from a descriptor / manifest / package.json heuristic and maps it
//! to a [`LicenseClass`] for inclusion decisions.
//!
//! License inference is intentionally best-effort: real-world
//! packages ship one of several equivalent tags (`"MIT"` /
//! `"MIT License"` / `"Expat"`), SPDX identifiers (`"MIT"`,
//! `"Apache-2.0"`), or a `LICENSE` file. This module handles the
//! SPDX and `LICENSE`-file cases; the upstream pi extension
//! descriptors should always carry an explicit SPDX tag.

use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Licence families the scanner distinguishes.
pub enum LicenseClass {
    /// MIT.
    Mit,
    /// Apache License 2.0.
    Apache2,
    /// 2-clause or 3-clause BSD.
    Bsd,
    /// All rights reserved.
    Proprietary,
    /// SPDX id or wording the host could not classify.
    Unknown,
}

impl LicenseClass {
    /// SPDX identifier, or `"Unknown"`.
    pub fn label(&self) -> &'static str {
        match self {
            LicenseClass::Mit => "MIT",
            LicenseClass::Apache2 => "Apache-2.0",
            LicenseClass::Bsd => "BSD",
            LicenseClass::Proprietary => "Proprietary",
            LicenseClass::Unknown => "Unknown",
        }
    }

    /// Whether the OSI approved this licence family.
    pub fn is_osi_approved(&self) -> bool {
        matches!(
            self,
            LicenseClass::Mit | LicenseClass::Apache2 | LicenseClass::Bsd
        )
    }
}

/// Map a free-form SPDX-ish tag to a [`LicenseClass`].
pub fn classify_tag(tag: &str) -> LicenseClass {
    let normalized = tag.trim().to_ascii_uppercase();
    match normalized.as_str() {
        "MIT" | "MIT LICENSE" | "EXPAT" => LicenseClass::Mit,
        "APACHE-2.0" | "APACHE 2.0" | "APACHE2" => LicenseClass::Apache2,
        "BSD-2-CLAUSE" | "BSD-3-CLAUSE" | "BSD" => LicenseClass::Bsd,
        "PROPRIETARY" | "COMMERCIAL" | "UNLICENSED" => LicenseClass::Proprietary,
        _ => LicenseClass::Unknown,
    }
}

/// Heuristic license detection from a `LICENSE` file in `dir`. Reads
/// the first 4 KiB and looks for SPDX markers.
pub fn classify_from_license_file(dir: &Path) -> LicenseClass {
    let Ok(text) = fs::read_to_string(dir.join("LICENSE")) else {
        return LicenseClass::Unknown;
    };
    let head = text.get(..4096).unwrap_or(&text);
    let upper = head.to_ascii_uppercase();
    if upper.contains("APACHE LICENSE") {
        LicenseClass::Apache2
    } else if upper.contains("MIT LICENSE") || upper.contains("PERMISSION IS HEREBY GRANTED") {
        LicenseClass::Mit
    } else if upper.contains("REDISTRIBUTION AND USE") && upper.contains("BSD") {
        LicenseClass::Bsd
    } else {
        LicenseClass::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_known_tags() {
        assert_eq!(classify_tag("MIT"), LicenseClass::Mit);
        assert_eq!(classify_tag("Apache-2.0"), LicenseClass::Apache2);
        assert_eq!(classify_tag("BSD-3-Clause"), LicenseClass::Bsd);
        assert_eq!(classify_tag("  mit  "), LicenseClass::Mit);
    }

    #[test]
    fn classify_proprietary_tags() {
        assert_eq!(classify_tag("Proprietary"), LicenseClass::Proprietary);
        assert_eq!(classify_tag("UNLICENSED"), LicenseClass::Proprietary);
    }

    #[test]
    fn classify_unknown_tag() {
        assert_eq!(classify_tag("WTFPL"), LicenseClass::Unknown);
    }

    #[test]
    fn osi_approval() {
        assert!(LicenseClass::Mit.is_osi_approved());
        assert!(LicenseClass::Apache2.is_osi_approved());
        assert!(!LicenseClass::Proprietary.is_osi_approved());
        assert!(!LicenseClass::Unknown.is_osi_approved());
    }
}
