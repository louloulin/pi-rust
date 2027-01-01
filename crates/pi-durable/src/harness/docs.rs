//! Typed access to the built-in documents, which are JSON objects underneath. The TypeScript harness mutates
//! `Draft<T>` proxies; here a document is read into its serde type, changed, and written back as a whole value,
//! which the Session diffs against the committed value at prepare time.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::documents::{DocOwner, DocToken};
use crate::error::{Error, Result};
use crate::session::Tx;
use crate::types::JsonObject;

/// A serde value as a JSON object.
pub fn to_object<T: Serialize>(value: &T) -> Result<JsonObject> {
    match serde_json::to_value(value)? {
        Value::Object(object) => Ok(object),
        other => Err(Error::msg(format!(
            "Document state must be a JSON object, got {other}"
        ))),
    }
}

/// Deserialize a document value.
pub fn from_object<T: DeserializeOwned>(object: JsonObject) -> Result<T> {
    Ok(serde_json::from_value(Value::Object(object))?)
}

/// Read a singleton document of `owner` in `tx`, apply `change`, and write the result back.
pub async fn update_doc<T, R>(
    tx: &Tx,
    token: &DocToken,
    owner: impl Into<DocOwner>,
    change: impl FnOnce(&mut T) -> R,
) -> Result<R>
where
    T: Serialize + DeserializeOwned,
{
    let draft = tx.doc(token, owner).await?;
    let object = draft.get()?;
    let mut state: T = from_object(object.clone())?;
    let result = change(&mut state);
    let next = to_object(&state)?;
    if next != object {
        draft.replace(next)?;
    }
    Ok(result)
}

/// Read a family member of `owner` in `tx`, apply `change`, and write the result back.
pub async fn update_doc_family<T, R>(
    tx: &Tx,
    token: &DocToken,
    owner: impl Into<DocOwner>,
    key: &str,
    seed: Value,
    change: impl FnOnce(&mut T) -> R,
) -> Result<R>
where
    T: Serialize + DeserializeOwned,
{
    let draft = tx.doc_family(token, owner, key, seed).await?;
    let object = draft.get()?;
    let mut state: T = from_object(object.clone())?;
    let result = change(&mut state);
    let next = to_object(&state)?;
    if next != object {
        draft.replace(next)?;
    }
    Ok(result)
}

/// Read a singleton document of `owner` in `tx` as its serde type, without writing.
pub async fn read_doc<T: DeserializeOwned>(
    tx: &Tx,
    token: &DocToken,
    owner: impl Into<DocOwner>,
) -> Result<T> {
    let draft = tx.doc(token, owner).await?;
    from_object(draft.get()?)
}
