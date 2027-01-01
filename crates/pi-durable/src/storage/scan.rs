//! Cursor and order helpers shared by the built-in storages. Port of `src/storage/scan.ts`.

use serde_json::Value;

use crate::error::{Error, Result};
use crate::types::{Cursor, ScanOrder};

/// Where a built-in storage scan starts: its order and the last ID a previous page returned.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ScanStart {
    /// The scan's order.
    pub order: ScanOrder,
    /// The last ID the previous page returned.
    pub after: Option<i64>,
}

/// Resolve a scan's order and position. A cursor continues in the order it was created with, whether
/// the query repeats that order or omits it; a different `order` is rejected. A cursor without an
/// order, written before scans had one, continues in the scan's default order.
pub fn scan_start(
    requested: Option<ScanOrder>,
    cursor: Option<&Cursor>,
    fallback: ScanOrder,
) -> Result<ScanStart> {
    let Some(cursor) = cursor else {
        return Ok(ScanStart {
            order: requested.unwrap_or(fallback),
            after: None,
        });
    };
    let after = cursor_after(cursor)?;
    let stored = match cursor.get("order") {
        None => None,
        Some(Value::String(text)) if text == "ascending" => Some(ScanOrder::Ascending),
        Some(Value::String(text)) if text == "descending" => Some(ScanOrder::Descending),
        Some(_) => return Err(Error::storage_request("Invalid storage cursor")),
    };
    let order = stored.unwrap_or(fallback);
    if let Some(requested) = requested {
        if requested != order {
            return Err(Error::storage_request(format!(
                "The cursor continues a {} scan; the query asks for {}",
                order.as_str(),
                requested.as_str()
            )));
        }
    }
    Ok(ScanStart {
        order,
        after: Some(after),
    })
}

/// The `after` ID of a cursor, rejecting anything that is not a safe integer.
pub fn cursor_after(cursor: &Cursor) -> Result<i64> {
    match cursor.get("after") {
        Some(Value::Number(number)) => number
            .as_i64()
            .filter(|value| value.unsigned_abs() <= crate::ids::MAX_SAFE_INTEGER)
            .ok_or_else(|| Error::storage_request("Invalid storage cursor")),
        _ => Err(Error::storage_request("Invalid storage cursor")),
    }
}

/// The `after` ID of an optional cursor.
pub fn optional_cursor_after(cursor: Option<&Cursor>) -> Result<Option<i64>> {
    cursor.map(cursor_after).transpose()
}

/// The continuation of a scan whose last returned item has `id`: `{ after, order }`.
pub fn next_cursor(id: u64, order: ScanOrder) -> Cursor {
    let mut cursor = Cursor::new();
    cursor.insert("after".to_owned(), Value::from(id));
    cursor.insert("order".to_owned(), Value::from(order.as_str()));
    cursor
}
