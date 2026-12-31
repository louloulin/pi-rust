//! Serde helpers that keep the JSON shapes of the TypeScript package.

use pi_chord::delta::{ops_from_json, ops_to_json, Op};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Deserialize an optional field whose JSON `null` is a present value, not an absent one
/// (`data: null` differs from no `data`). Use with `#[serde(default)]`.
pub mod present_value {
    use super::*;

    /// `Some(value)` for any present JSON value, including `null`.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Value>, D::Error> {
        Value::deserialize(deserializer).map(Some)
    }
}

/// An `Op` batch as the TypeScript tuple form (`["s", path, value]`, ...).
pub mod ops_serde {
    use super::*;

    /// Serialize a batch.
    pub fn serialize<S: Serializer>(ops: &[Op], serializer: S) -> Result<S::Ok, S::Error> {
        ops_to_json(ops).serialize(serializer)
    }

    /// Deserialize and validate a batch.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Op>, D::Error> {
        let value = Value::deserialize(deserializer)?;
        ops_from_json(&value).map_err(D::Error::custom)
    }
}
