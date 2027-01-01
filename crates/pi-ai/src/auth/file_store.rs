//! File-backed credential store — port of
//! `packages/coding-agent/src/core/auth-storage.ts`.
//!
//! Reads and writes `~/.pi/agent/auth.json`, whose wire shape is
//! `{ providerId: Credential }`. The [`Credential`] enum already serializes to
//! exactly that shape (the `type` discriminator, `rename_all = "snake_case"`),
//! so this module adds only the file side: a revision-cached read, an atomic
//! write, and the cooperative file lock the TypeScript implementation takes
//! through `proper-lockfile`.
//!
//! # Deliberate differences from the TypeScript implementation
//!
//! * **`modify` / `delete` are implemented, not rejected.** Upstream has two
//!   classes: `ReadOnlyAuthStorage` (rejects writes) and `AuthStorage` (the
//!   real one). This is the `AuthStorage` half — `/login` and the OAuth
//!   refresh path both write through `modify`.
//! * **Reads do not take the file lock.** Writes publish with
//!   `rename(2)`, so a reader observes either the old or the new file, never a
//!   partial one. Upstream locks reads to stay consistent with its own
//!   write path; with an atomic publish the lock buys nothing on the read side
//!   and would make every credential lookup a blocking critical section.
//! * **`!command` credentials run through `sh -c`** (10 s timeout, result
//!   cached per process), exactly as upstream's `resolveConfigValue`; see
//!   [`super::config_value`].
//! * The lock is a sibling `<auth.json>.lock` *directory* created with
//!   `mkdir` (the `proper-lockfile` form, so the two implementations exclude
//!   each other), retried 10× at 20 ms and broken when older than 30 s. The
//!   directory's mtime is not refreshed while held (`proper-lockfile`
//!   touches it every stale/2); the critical section is far shorter than the
//!   stale window.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;

use super::config_value::resolve_config_value;
use super::credential_store::{acquire, signal_of};
use super::types::{
    ApiKeyCredential, AuthOperationOptions, Credential, CredentialInfo, CredentialModifyFn,
    CredentialStore,
};
use super::{check_abort, AuthError};

/// Attempts made to take the credential file's cooperative lock before giving
/// up (upstream `maxAttempts`).
const LOCK_MAX_ATTEMPTS: u32 = 10;
/// Delay between lock attempts (upstream `delayMs`).
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(20);
/// A lock file older than this is treated as abandoned (upstream `staleMs`).
const LOCK_STALE_AFTER: Duration = Duration::from_secs(30);

/// `mtime` + length of the credential file, used to skip re-parsing it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Revision {
    modified_ns: u64,
    len: u64,
}

/// Last successfully parsed contents of the credential file.
#[derive(Default)]
struct Cache {
    revision: Option<Revision>,
    data: BTreeMap<String, Credential>,
}

/// Credential storage backed by `auth.json`
/// (`AuthStorage.create()` upstream).
///
/// Cheap to share: the parsed file sits behind an `RwLock` and is re-read only
/// when the file's revision changes, and writes to the same provider are
/// serialized by a per-provider async mutex (the property the OAuth refresh
/// relies on so two requests cannot double-refresh a rotated token).
pub struct FileCredentialStore {
    path: PathBuf,
    cache: RwLock<Cache>,
    /// Per-provider write locks. Entries live for the lifetime of the store;
    /// the provider-id space is small and bounded in practice (the same
    /// trade-off [`super::InMemoryCredentialStore`] makes).
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl std::fmt::Debug for FileCredentialStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the parsed credentials: they hold live secrets.
        f.debug_struct("FileCredentialStore")
            .field("path", &self.path)
            .finish()
    }
}

impl FileCredentialStore {
    /// Open (or lazily create) the store at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            cache: RwLock::new(Cache::default()),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// Path of the backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Provider ids with a stored credential, from the cached file parse.
    ///
    /// The synchronous counterpart to [`CredentialStore::list`], for a caller
    /// that has to answer a synchronous question: the extension host's
    /// `ctx.modelRegistry.hasConfiguredAuth` / `getProviderAuthStatus` are
    /// plain (non-`Promise`) methods upstream, and blocking on the async
    /// store from the JS thread would deadlock against the host's own
    /// runtime. A file that cannot be read or parsed is an empty set, which
    /// is the same answer the async path gives for a missing file.
    pub fn configured_providers(&self) -> std::collections::BTreeSet<String> {
        match self.load() {
            Ok(data) => data.keys().cloned().collect(),
            Err(_) => std::collections::BTreeSet::new(),
        }
    }

    fn provider_lock(&self, provider_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .locks
            .lock()
            .expect("credential-store lock registry poisoned");
        locks
            .entry(provider_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// The parsed file, re-read only when its revision moved.
    fn load(&self) -> Result<BTreeMap<String, Credential>, AuthError> {
        let revision = file_revision(&self.path);
        {
            let cache = self.cache.read().expect("credential store poisoned");
            if revision.is_some() && cache.revision == revision {
                return Ok(cache.data.clone());
            }
        }
        let data = self.read_file()?;
        self.store_cache(data.clone(), revision);
        Ok(data)
    }

    fn store_cache(&self, data: BTreeMap<String, Credential>, revision: Option<Revision>) {
        let mut cache = self.cache.write().expect("credential store poisoned");
        cache.data = data;
        cache.revision = revision;
    }

    /// Parse the file. A missing file is an empty store, not an error.
    fn read_file(&self) -> Result<BTreeMap<String, Credential>, AuthError> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new())
            }
            Err(error) => {
                return Err(AuthError::Store(format!(
                    "Failed to read {}: {error}",
                    self.path.display()
                )))
            }
        };
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|error| {
            AuthError::Store(format!("Failed to read {}: {error}", self.path.display()))
        })?;
        let Some(object) = parsed.as_object() else {
            return Err(AuthError::Store(format!(
                "Invalid {}: expected an object",
                self.path.display()
            )));
        };

        let mut data = BTreeMap::new();
        for (provider_id, value) in object {
            let credential: Credential = serde_json::from_value(value.clone()).map_err(|_| {
                AuthError::Store(format!(
                    "Invalid auth.json credential for provider \"{provider_id}\""
                ))
            })?;
            data.insert(provider_id.clone(), credential);
        }
        Ok(data)
    }

    /// Publish `data` with an atomic `rename(2)` so a concurrent reader never
    /// observes a truncated file.
    fn write_file(&self, data: &BTreeMap<String, Credential>) -> Result<(), AuthError> {
        self.ensure_parent_dir()?;
        let json = serde_json::to_string_pretty(data)
            .map_err(|error| AuthError::Store(format!("Failed to encode credentials: {error}")))?;

        let temp = self.temp_path();
        let write = || -> std::io::Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            // Created 0600: the file holds live credentials. The mode applies
            // only on creation, so an administrator-managed mode is kept.
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()
        };
        if let Err(error) = write() {
            let _ = fs::remove_file(&temp);
            return Err(AuthError::Store(format!(
                "Failed to write {}: {error}",
                self.path.display()
            )));
        }
        fs::rename(&temp, &self.path).map_err(|error| {
            let _ = fs::remove_file(&temp);
            AuthError::Store(format!("Failed to write {}: {error}", self.path.display()))
        })
    }

    fn temp_path(&self) -> PathBuf {
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "auth.json".to_string());
        self.path
            .with_file_name(format!(".{name}.{}.tmp", std::process::id()))
    }

    fn ensure_parent_dir(&self) -> Result<(), AuthError> {
        let Some(dir) = self.path.parent() else {
            return Ok(());
        };
        if dir.as_os_str().is_empty() || dir.exists() {
            return Ok(());
        }
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir_all(dir);
        created.map_err(|error| {
            AuthError::Store(format!("Failed to create {}: {error}", dir.display()))
        })
    }
}

#[async_trait]
impl CredentialStore for FileCredentialStore {
    async fn read(
        &self,
        provider_id: &str,
        options: Option<AuthOperationOptions>,
    ) -> Result<Option<Credential>, AuthError> {
        let signal = signal_of(options.as_ref());
        check_abort(&signal)?;
        let data = self.load()?;
        check_abort(&signal)?;
        let Some(credential) = data.get(provider_id) else {
            return Ok(None);
        };
        Ok(Some(resolve_credential_key(credential)))
    }

    async fn list(
        &self,
        options: Option<AuthOperationOptions>,
    ) -> Result<Vec<CredentialInfo>, AuthError> {
        let signal = signal_of(options.as_ref());
        check_abort(&signal)?;
        let data = self.load()?;
        check_abort(&signal)?;
        Ok(data
            .into_iter()
            .map(|(provider_id, credential)| CredentialInfo {
                provider_id,
                r#type: credential.auth_type(),
            })
            .collect())
    }

    async fn modify(
        &self,
        provider_id: &str,
        f: CredentialModifyFn,
        options: Option<AuthOperationOptions>,
    ) -> Result<Option<Credential>, AuthError> {
        let signal = signal_of(options.as_ref());
        let lock = self.provider_lock(provider_id);
        let _guard = acquire(&lock, &signal).await?;

        let _file_lock = FileLock::acquire(&self.path)?;
        // Read fresh under the lock: another process may have written since
        // this store last loaded.
        let mut data = self.read_file()?;
        let current = data.get(provider_id).cloned();
        let next = f(current.clone()).await?;
        check_abort(&signal)?;
        if let Some(credential) = next.as_ref() {
            data.insert(provider_id.to_string(), credential.clone());
            self.write_file(&data)?;
        }
        self.store_cache(data, file_revision(&self.path));
        // Upstream returns `next ?? current`.
        Ok(next.or(current))
    }

    async fn delete(
        &self,
        provider_id: &str,
        options: Option<AuthOperationOptions>,
    ) -> Result<(), AuthError> {
        let signal = signal_of(options.as_ref());
        let lock = self.provider_lock(provider_id);
        let _guard = acquire(&lock, &signal).await?;

        let _file_lock = FileLock::acquire(&self.path)?;
        let mut data = self.read_file()?;
        data.remove(provider_id);
        self.write_file(&data)?;
        self.store_cache(data, file_revision(&self.path));
        Ok(())
    }
}

/// Apply upstream's `AuthStorage.read` key resolution to a stored credential.
///
/// Only api-key credentials change: a literal key passes through, `$VAR` /
/// `${VAR}` interpolates against the credential's own `env` and then the
/// process environment, and a `!command` key is run through the shell (cached
/// for the process lifetime). A failed command or unset variable clears the
/// key, as upstream's `undefined` does.
fn resolve_credential_key(credential: &Credential) -> Credential {
    let Credential::ApiKey(api_key) = credential else {
        return credential.clone();
    };
    let Some(raw) = api_key.key.as_deref() else {
        return credential.clone();
    };
    Credential::ApiKey(ApiKeyCredential {
        key: resolve_config_value(raw, api_key.env.as_ref()),
        env: api_key.env.clone(),
    })
}

/// `mtime` + length, used only to decide whether the cache is still current.
///
/// A missed change costs one re-read; the nanosecond+length pair makes a
/// spurious hit effectively impossible.
fn file_revision(path: &Path) -> Option<Revision> {
    let metadata = fs::metadata(path).ok()?;
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| since.as_nanos() as u64)
        .unwrap_or(0);
    Some(Revision {
        modified_ns,
        len: metadata.len(),
    })
}

/// Cooperative write lock on the credential file.
///
/// Blocks the calling thread: the critical section is a read plus a rename of
/// a file that holds a handful of entries, and the surrounding auth path is
/// synchronous underneath anyway (see
/// `pi-coding-agent::provider::resolve_provider_key`).
struct FileLock {
    path: PathBuf,
}

impl FileLock {
    fn acquire(target: &Path) -> Result<Self, AuthError> {
        let path = lock_path(target);
        let mut last_error: Option<std::io::Error> = None;

        for attempt in 1..=LOCK_MAX_ATTEMPTS {
            // `proper-lockfile` locks with `mkdir`: the lock is a directory.
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if is_stale(&path) {
                        // The holder died without releasing; take it over.
                        // (A plain file is a lock left by an older build.)
                        if fs::remove_dir(&path).is_err() {
                            let _ = fs::remove_file(&path);
                        }
                        continue;
                    }
                    last_error = Some(error);
                    if attempt == LOCK_MAX_ATTEMPTS {
                        break;
                    }
                    std::thread::sleep(LOCK_RETRY_DELAY);
                }
                Err(error) => {
                    return Err(AuthError::Store(format!(
                        "Failed to lock {}: {error}",
                        target.display()
                    )))
                }
            }
        }

        let detail = last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "another process holds the lock".to_string());
        Err(AuthError::Store(format!(
            "Failed to acquire the lock on {}: {detail}",
            target.display()
        )))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

fn lock_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "auth.json".to_string());
    target.with_file_name(format!("{name}.lock"))
}

fn is_stale(path: &Path) -> bool {
    let Some(modified) = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
    else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age > LOCK_STALE_AFTER,
        // A future mtime means clock skew, not staleness.
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::types::{ApiKeyCredential, OAuthCredential, ProviderEnv};
    use futures::executor::block_on;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pi-auth-store-{name}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn api_key(key: &str) -> Credential {
        Credential::ApiKey(ApiKeyCredential {
            key: Some(key.to_string()),
            env: None,
        })
    }

    fn write_auth_json(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
    }

    #[test]
    fn parses_the_auth_json_wire_shape() {
        let dir = temp_dir("wire");
        let path = dir.join("auth.json");
        write_auth_json(
            &path,
            r#"{
              "minimax-cn": { "type": "api_key", "key": "sk-secret" },
              "lumos": {
                "type": "oauth",
                "refresh": "r",
                "access": "a",
                "expires": 1790477027000,
                "validationNonce": "nonce"
              }
            }"#,
        );
        let store = FileCredentialStore::new(&path);

        let read = block_on(store.read("minimax-cn", None));
        assert_eq!(read.unwrap(), Some(api_key("sk-secret")));

        let oauth = block_on(store.read("lumos", None)).unwrap().unwrap();
        let oauth = oauth.as_oauth().expect("oauth credential");
        assert_eq!(oauth.access, "a");
        // Unknown fields survive the round-trip through `extra`.
        assert_eq!(
            oauth.extra.get("validationNonce"),
            Some(&serde_json::json!("nonce"))
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_file_is_an_empty_store() {
        let dir = temp_dir("missing");
        let store = FileCredentialStore::new(dir.join("auth.json"));

        let read = block_on(store.read("anything", None)).unwrap();
        assert!(read.is_none());

        let listed = block_on(store.list(None)).unwrap();
        assert!(listed.is_empty());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_malformed_file_is_reported() {
        let dir = temp_dir("malformed");
        let path = dir.join("auth.json");

        write_auth_json(&path, "{ not json");
        let store = FileCredentialStore::new(&path);
        let error = block_on(store.read("x", None)).unwrap_err();
        assert!(error.to_string().contains("Failed to read"), "{error}");

        write_auth_json(&path, r#"["not", "an", "object"]"#);
        let error = block_on(store.read("x", None)).unwrap_err();
        assert!(error.to_string().contains("expected an object"), "{error}");

        write_auth_json(&path, r#"{"x": {"type": "api_key"}}"#);
        let store = FileCredentialStore::new(&path);
        let read = block_on(store.read("x", None)).unwrap();
        assert_eq!(read, Some(Credential::ApiKey(ApiKeyCredential::default())));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_child_provider_entry_may_omit_the_key() {
        let dir = temp_dir("keyless");
        let path = dir.join("auth.json");
        write_auth_json(
            &path,
            r#"{"bedrock": {"type": "api_key", "env": {"AWS_REGION": "us-east-1"}}}"#,
        );
        let store = FileCredentialStore::new(&path);

        let read = block_on(store.read("bedrock", None)).unwrap().unwrap();
        assert_eq!(read.as_api_key().and_then(|k| k.key.as_deref()), None);
        assert_eq!(
            read.as_api_key()
                .and_then(|k| k.env.as_ref())
                .and_then(|env| env.get("AWS_REGION"))
                .map(String::as_str),
            Some("us-east-1")
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn modify_preserves_sibling_entries_and_persists() {
        let dir = temp_dir("modify");
        let path = dir.join("auth.json");
        write_auth_json(&path, r#"{"keep": {"type": "api_key", "key": "one"}}"#);
        let store = FileCredentialStore::new(&path);

        let next = block_on(store.modify(
            "added",
            Box::new(|current| {
                assert!(current.is_none());
                Box::pin(async { Ok(Some(api_key("two"))) })
            }),
            None,
        ))
        .unwrap();
        assert_eq!(next, Some(api_key("two")));

        // A fresh store sees both entries, so the write really landed.
        let reader = FileCredentialStore::new(&path);
        let read = block_on(reader.read("keep", None)).unwrap();
        assert_eq!(read, Some(api_key("one")));
        let read = block_on(reader.read("added", None)).unwrap();
        assert_eq!(read, Some(api_key("two")));

        // Returning None leaves the entry untouched but reports `current`.
        let unchanged = block_on(store.modify(
            "keep",
            Box::new(|current| Box::pin(async move { Ok(current) })),
            None,
        ))
        .unwrap();
        assert_eq!(unchanged, Some(api_key("one")));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn delete_removes_only_the_named_provider() {
        let dir = temp_dir("delete");
        let path = dir.join("auth.json");
        write_auth_json(
            &path,
            r#"{"a": {"type": "api_key", "key": "1"}, "b": {"type": "api_key", "key": "2"}}"#,
        );
        let store = FileCredentialStore::new(&path);

        block_on(store.delete("a", None)).unwrap();

        let reader = FileCredentialStore::new(&path);
        assert!(block_on(reader.read("a", None)).unwrap().is_none());
        assert_eq!(
            block_on(reader.read("b", None)).unwrap(),
            Some(api_key("2"))
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_cache_follows_the_file_revision() {
        use std::thread::sleep;

        let dir = temp_dir("revision");
        let path = dir.join("auth.json");
        write_auth_json(&path, r#"{"a": {"type": "api_key", "key": "first"}}"#);
        let store = FileCredentialStore::new(&path);
        assert_eq!(
            block_on(store.read("a", None)).unwrap(),
            Some(api_key("first"))
        );

        // Rewrite with a different length so the revision cannot collide even
        // if the filesystem's mtime resolution is coarse.
        sleep(Duration::from_millis(10));
        write_auth_json(
            &path,
            r#"{"a": {"type": "api_key", "key": "second-longer"}}"#,
        );
        assert_eq!(
            block_on(store.read("a", None)).unwrap(),
            Some(api_key("second-longer"))
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_stored_key_reference_resolves_against_its_env() {
        let dir = temp_dir("template");
        let path = dir.join("auth.json");
        write_auth_json(
            &path,
            r#"{"cf": {"type": "api_key", "key": "${CF_TOKEN}", "env": {"CF_TOKEN": "resolved"}}}"#,
        );
        let store = FileCredentialStore::new(&path);
        let read = block_on(store.read("cf", None)).unwrap().unwrap();
        assert_eq!(
            read.as_api_key().and_then(|k| k.key.as_deref()),
            Some("resolved")
        );
        // The scoped env travels with the credential, as upstream's spread does.
        assert_eq!(
            read.as_api_key()
                .and_then(|k| k.env.as_ref())
                .and_then(|env| env.get("CF_TOKEN"))
                .map(String::as_str),
            Some("resolved")
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_credential_value_is_never_logged() {
        let dir = temp_dir("nolog");
        let path = dir.join("auth.json");
        write_auth_json(
            &path,
            r#"{"a": {"type": "api_key", "key": "super-secret"}}"#,
        );
        let store = FileCredentialStore::new(&path);
        let rendered = format!("{store:?}");
        assert!(!rendered.contains("super-secret"), "{rendered}");
        assert!(rendered.contains("auth.json"), "{rendered}");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_created_file_is_owner_only() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let dir = temp_dir("mode");
            let path = dir.join("auth.json");
            let store = FileCredentialStore::new(&path);
            block_on(store.modify(
                "a",
                Box::new(|_| Box::pin(async { Ok(Some(api_key("secret"))) })),
                None,
            ))
            .unwrap();

            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "mode {mode:o}");
            // The temporary file is renamed away, not left behind.
            assert!(!store.temp_path().exists());

            fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn the_command_form_is_executed_and_a_failing_one_clears_the_key() {
        let dir = temp_dir("command");
        let path = dir.join("auth.json");
        write_auth_json(&path, r#"{"a": {"type": "api_key", "key": "!echo hi"}}"#);
        let store = FileCredentialStore::new(&path);
        let read = block_on(store.read("a", None)).unwrap().unwrap();
        assert_eq!(read.as_api_key().and_then(|k| k.key.as_deref()), Some("hi"));

        write_auth_json(&path, r#"{"a": {"type": "api_key", "key": "!exit 1"}}"#);
        let store = FileCredentialStore::new(&path);
        let read = block_on(store.read("a", None)).unwrap().unwrap();
        assert_eq!(read.as_api_key().and_then(|k| k.key.as_deref()), None);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_oauth_credential_round_trips_with_its_extra_fields() {
        let dir = temp_dir("oauth-roundtrip");
        let path = dir.join("auth.json");
        let store = FileCredentialStore::new(&path);

        let mut extra = BTreeMap::new();
        extra.insert("validationNonce".to_string(), serde_json::json!("nonce-1"));
        let credential = Credential::OAuth(OAuthCredential {
            refresh: "refresh-token".into(),
            access: "access-token".into(),
            expires: 1_790_477_027_000,
            extra,
        });
        let written = credential.clone();
        block_on(store.modify(
            "lumos",
            Box::new(move |_| {
                let written = written.clone();
                Box::pin(async move { Ok(Some(written)) })
            }),
            None,
        ))
        .unwrap();

        // The `type` discriminator and the unknown field both survive the write.
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"type\": \"oauth\""), "{raw}");
        assert!(raw.contains("validationNonce"), "{raw}");

        // And a fresh store reads the entry back field for field.
        let reader = FileCredentialStore::new(&path);
        let read = block_on(reader.read("lumos", None)).unwrap().unwrap();
        let oauth = read.as_oauth().expect("oauth credential");
        assert_eq!(oauth.refresh, "refresh-token");
        assert_eq!(oauth.access, "access-token");
        assert_eq!(oauth.expires, 1_790_477_027_000);
        assert_eq!(
            oauth.extra.get("validationNonce"),
            Some(&serde_json::json!("nonce-1"))
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_unknown_credential_type_is_reported() {
        let dir = temp_dir("unknown-type");
        let path = dir.join("auth.json");
        write_auth_json(&path, r#"{"a": {"type": "wat"}}"#);
        let store = FileCredentialStore::new(&path);
        let error = block_on(store.read("a", None)).unwrap_err();
        assert!(
            error.to_string().contains("Invalid auth.json credential"),
            "{error}"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn templates_follow_the_upstream_grammar() {
        let mut env = ProviderEnv::new();
        env.insert("A".to_string(), "one".to_string());
        let resolved = |config: &str| resolve_config_value(config, Some(&env));

        assert_eq!(resolved("literal").as_deref(), Some("literal"));
        assert_eq!(resolved("$A").as_deref(), Some("one"));
        assert_eq!(resolved("${A}").as_deref(), Some("one"));
        assert_eq!(resolved("x-$A-y").as_deref(), Some("x-one-y"));
        assert_eq!(resolved("$$A").as_deref(), Some("$A"));
        assert_eq!(resolved("$!A").as_deref(), Some("!A"));
        assert_eq!(resolved("$MISSING"), None);
        // A `{`-form that is not a valid name is left verbatim.
        assert_eq!(resolved("${1BAD}").as_deref(), Some("${1BAD}"));
        // An unterminated brace keeps the raw `$`.
        assert_eq!(resolved("${A").as_deref(), Some("${A"));
    }

    #[test]
    fn a_lock_file_is_released_after_a_write() {
        let dir = temp_dir("lock");
        let path = dir.join("auth.json");
        let store = FileCredentialStore::new(&path);
        block_on(store.modify(
            "a",
            Box::new(|_| Box::pin(async { Ok(Some(api_key("1"))) })),
            None,
        ))
        .unwrap();
        assert!(
            !lock_path(&path).exists(),
            "the lock directory must be removed"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_held_lock_directory_blocks_writes() {
        let dir = temp_dir("held-lock");
        let path = dir.join("auth.json");
        fs::create_dir(lock_path(&path)).unwrap();
        let store = FileCredentialStore::new(&path);
        let result = block_on(store.modify(
            "a",
            Box::new(|_| Box::pin(async { Ok(Some(api_key("1"))) })),
            None,
        ));
        assert!(
            result.is_err(),
            "a live `<file>.lock` directory excludes writers"
        );
        // The holder's lock is untouched.
        assert!(lock_path(&path).is_dir());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn oauth_credentials_are_returned_unresolved() {
        let dir = temp_dir("oauth");
        let path = dir.join("auth.json");
        write_auth_json(
            &path,
            r#"{"l": {"type": "oauth", "refresh": "$R", "access": "$A", "expires": 1}}"#,
        );
        let store = FileCredentialStore::new(&path);
        let credential = block_on(store.read("l", None)).unwrap().unwrap();
        let oauth: &OAuthCredential = credential.as_oauth().unwrap();
        // Only api-key credentials go through config-value resolution.
        assert_eq!(oauth.access, "$A");
        assert_eq!(oauth.refresh, "$R");

        fs::remove_dir_all(&dir).ok();
    }
}
