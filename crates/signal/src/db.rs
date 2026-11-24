//! Account passwords and device proofs have independent revocation boundaries.
use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use rand::{RngCore, rngs::OsRng};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// A single SQLite connection. HTTP tasks run its short queries on Tokio's blocking pool.
#[derive(Clone)]
pub struct Store(Arc<Mutex<Connection>>);

/// Capabilities belong to the enrolled device; its role for each session is fixed on connect.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Host,
    Client,
    Both,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Client => "client",
            Self::Both => "both",
        }
    }
}

/// Public device card, excluding its internal account identifier and enrollment secret.
#[derive(Clone, Serialize)]
pub struct Device {
    pub id: String,
    #[serde(skip)]
    pub owner: i64,
    pub name: String,
    pub kind: Kind,
}

impl Device {
    fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let kind = match row.get::<_, String>(3)?.as_str() {
            "host" => Kind::Host,
            "client" => Kind::Client,
            "both" => Kind::Both,
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        Ok(Self {
            id: row.get(0)?,
            owner: row.get(1)?,
            name: row.get(2)?,
            kind,
        })
    }
}

/// Generate URL-safe enrollment, bearer or ticket material with 256 bits of OS randomness.
pub fn secret() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn digest(value: &str) -> Vec<u8> {
    Sha256::digest(value.as_bytes()).to_vec()
}

/// A machine profile can advertise presence without keeping a secret accepted for signaling.
pub fn presence_proof(device_digest: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b"deskstream:presence:v1:");
    h.update(device_digest);
    URL_SAFE_NO_PAD.encode(h.finalize())
}

pub fn label_valid(value: &str) -> bool {
    (1..=64).contains(&value.chars().count())
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

pub fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|x| x.to_string())
        .map_err(|_| anyhow::anyhow!("could not hash password"))
}

pub fn matches_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path).context("open signal database")?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch("
            PRAGMA foreign_keys=ON;
            PRAGMA journal_mode=WAL;
            BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS users (
              id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, password TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS tokens (
              hash BLOB PRIMARY KEY, owner INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE);
            CREATE INDEX IF NOT EXISTS tokens_owner ON tokens(owner);
            CREATE TABLE IF NOT EXISTS devices (
              id TEXT PRIMARY KEY, owner INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
              name TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('host','client','both')), proof BLOB NOT NULL);
            CREATE INDEX IF NOT EXISTS devices_owner ON devices(owner);
            COMMIT;
        ")?;
        // Tie persisted logins to their profile as soon as a device is enrolled/proven.
        // Migrate a database created by the initial unbound-token schema under a writer lock.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let has_binding: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tokens') WHERE name='device_id')",
            [],
            |r| r.get(0),
        )?;
        if !has_binding {
            tx.execute_batch("ALTER TABLE tokens ADD COLUMN device_id TEXT REFERENCES devices(id) ON DELETE CASCADE;
                DELETE FROM tokens; CREATE INDEX tokens_device ON tokens(device_id);")?;
        }
        tx.commit()?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    /// Run one blocking SQLite operation without holding a Tokio executor thread.
    pub async fn run<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let db = self.0.clone();
        tokio::task::spawn_blocking(move || f(&mut db.lock())).await?
    }

    /// A password reset removes all previously issued bearer tokens and bound devices in the same commit.
    pub fn set_user(&self, username: &str, password: &str, reset: bool) -> Result<()> {
        ensure!(
            label_valid(username),
            "username must contain 1–64 characters, with no control or surrounding whitespace"
        );
        ensure!(
            (12..=1024).contains(&password.len()),
            "password must contain 12–1024 UTF-8 bytes"
        );
        let hash = hash_password(password)?;
        let mut db = self.0.lock();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if reset {
            let owner: i64 = tx
                .query_row("SELECT id FROM users WHERE name=?1", [username], |r| {
                    r.get(0)
                })
                .optional()?
                .context("unknown username")?;
            tx.execute(
                "UPDATE users SET password=?1 WHERE id=?2",
                params![hash, owner],
            )?;
            tx.execute("DELETE FROM tokens WHERE owner=?1", [owner])?;
            tx.execute("DELETE FROM devices WHERE owner=?1", [owner])?;
        } else {
            tx.execute(
                "INSERT INTO users(name,password) VALUES (?1,?2)",
                params![username, hash],
            )
            .context("could not add user (username must be unique)")?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn admin_devices(&self, username: &str) -> Result<Vec<Device>> {
        let db = self.0.lock();
        let owner: i64 = db
            .query_row("SELECT id FROM users WHERE name=?1", [username], |r| {
                r.get(0)
            })
            .optional()?
            .context("unknown username")?;
        list(&db, owner)
    }

    pub fn admin_revoke(&self, username: &str, device: &str) -> Result<()> {
        let deleted = self.0.lock().execute(
            "DELETE FROM devices WHERE id=?1 AND owner=(SELECT id FROM users WHERE name=?2)",
            [device, username],
        )?;
        ensure!(deleted == 1, "unknown device for this owner");
        Ok(())
    }

    /// Produce one consistent SQLite snapshot, including committed WAL pages, without replacing an older backup.
    pub fn backup(&self, destination: &Path) -> Result<()> {
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temp = tempfile::NamedTempFile::new_in(parent)?;
        self.0.lock().execute(
            "VACUUM INTO ?1",
            [temp.path().to_str().context("backup path must be UTF-8")?],
        )?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(destination)
            .context("publish backup (destination file must be new)")?;
        Ok(())
    }
}

pub fn owner(db: &Connection, bearer: &[u8]) -> Result<Option<i64>> {
    Ok(db
        .query_row("SELECT owner FROM tokens WHERE hash=?1", [bearer], |r| {
            r.get(0)
        })
        .optional()?)
}

pub fn device(db: &Connection, id: &str) -> Result<Option<Device>> {
    Ok(db
        .query_row(
            "SELECT id,owner,name,kind FROM devices WHERE id=?1",
            [id],
            Device::row,
        )
        .optional()?)
}

pub fn list(db: &Connection, owner: i64) -> Result<Vec<Device>> {
    let mut stmt =
        db.prepare("SELECT id,owner,name,kind FROM devices WHERE owner=?1 ORDER BY name,id")?;
    Ok(stmt
        .query_map([owner], Device::row)?
        .collect::<rusqlite::Result<_>>()?)
}

/// Enroll and bind an unused login atomically. Revoking the device also invalidates its saved login.
pub fn register(
    db: &mut Connection,
    bearer: &[u8],
    name: &str,
    kind: Kind,
) -> Result<Option<(String, String)>> {
    let id = Uuid::new_v4().to_string();
    let proof = secret();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "INSERT INTO devices(id,owner,name,kind,proof)
        SELECT ?1,t.owner,?2,?3,?4 FROM tokens t WHERE t.hash=?5 AND t.device_id IS NULL
        AND (SELECT COUNT(*) FROM devices WHERE owner=t.owner)<128",
        params![id, name, kind.as_str(), digest(&proof), bearer],
    )?;
    if changed == 1 {
        tx.execute(
            "UPDATE tokens SET device_id=?1 WHERE hash=?2",
            params![id, bearer],
        )?;
    }
    tx.commit()?;
    Ok((changed == 1).then_some((id, proof)))
}
