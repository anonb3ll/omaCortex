//! Optional encryption at rest, with SQLCipher.
//!
//! A database is encrypted exactly when its file does not start with SQLite's
//! plain header. Every opener (daemon, CLI, MCP server, browser host) goes
//! through [`connect`]. A plain file opens as it always did. An encrypted one
//! needs its key from the keyring first, and when the key cannot be had,
//! nothing is opened, created or written.
//!
//! The user's choice is also recorded outside the database, by a marker in
//! the state directory ([`Paths::encryption_marker`]). While it exists, a
//! missing database is created encrypted and a plain one is refused, so
//! losing or replacing `cortex.db` never silently brings back plaintext.
//!
//! `omacortex encrypt` and `decrypt` copy the database with
//! `sqlcipher_export` into a temporary file next to it, reopen the copy and
//! check it, and only then rename it over the original. Any failure before
//! the rename leaves the original as it was.

use crate::api::Res;
use crate::config::Paths;
use crate::daemon::{self, LockError};
use crate::keyring::{self, Key, KeyError, Keyring};
use rusqlite::{Connection, OpenFlags, params};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The first 16 bytes of every plain SQLite database.
pub const PLAIN_HEADER: &[u8; 16] = b"SQLite format 3\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Missing,
    /// Zero bytes: what [`connect`] creates before SQLite writes the first
    /// page, and what a new plain database stays while its first pages are
    /// only in the write-ahead log. An encrypted file is never empty: it is
    /// made whole by `sqlcipher_export` and renamed into place.
    Empty,
    Plain,
    Encrypted,
}

pub fn file_kind(path: &Path) -> std::io::Result<FileKind> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileKind::Missing),
        Err(e) => return Err(e),
    };
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(match n {
        0 => FileKind::Empty,
        16 if &head == PLAIN_HEADER => FileKind::Plain,
        _ => FileKind::Encrypted,
    })
}

fn private(path: &Path) {
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

/// Give an open connection its key. This must come before anything else.
fn apply_key(conn: &Connection, key: &Key) -> rusqlite::Result<()> {
    conn.pragma_update(None, "key", key.sqlcipher_value().as_str())
}

/// Open an existing encrypted file with `key` and check that the key fits.
/// Never creates a file.
fn open_encrypted(path: &Path, key: &Key) -> Res<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    apply_key(&conn, key)?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    })
    .map_err(|_| {
        format!(
            "the key in the keyring does not open {} (a different key, or a damaged file)",
            path.display()
        )
    })?;
    Ok(conn)
}

/// How much of a plain database SQLite may read through a memory map: a
/// meaning-recall scan reads every stored vector, and mapping halves its
/// time. Never set on an encrypted connection, where the map would hold
/// ciphertext that the pager decrypts anyway.
const PLAIN_MMAP: i64 = 256 << 20;

fn wants_encryption(marker: &Path) -> Res<bool> {
    marker.try_exists().map_err(|e| {
        format!(
            "could not check whether encryption is on ({}): {e}. Nothing was opened",
            marker.display()
        )
        .into()
    })
}

/// The one way to open the database: plain as before, encrypted with the key
/// from `keys`, or not at all. Returns the connection and whether it is
/// encrypted.
///
/// `marker` records outside the database that the user chose encryption.
/// While it exists, a missing or empty database is created encrypted (or
/// not at all, when the key cannot be read), and a plain file is refused, so
/// a lost or replaced database never silently comes back as plaintext.
pub fn connect(path: &Path, marker: &Path, keys: &dyn Keyring) -> Res<(Connection, bool)> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let kind = file_kind(path)?;
    let wanted = wants_encryption(marker)?;
    match (kind, wanted) {
        (FileKind::Encrypted, _) => {
            let key = keys.lookup().map_err(|e| {
                format!(
                    "{} is encrypted, but its key could not be read: {e}. Nothing was opened or written",
                    path.display()
                )
            })?;
            private(path);
            let conn = open_encrypted(path, &key)?;
            if !wanted {
                // An encrypted file found with encryption off: a database
                // brought in from elsewhere. Record the choice it implies.
                if let Err(e) = mark_encrypted(marker) {
                    eprintln!(
                        "omacortex: could not record that encryption is on ({}: {e}). \
                         If this database is lost, a new one would be created unencrypted",
                        marker.display()
                    );
                }
            }
            Ok((conn, true))
        }
        (FileKind::Missing | FileKind::Empty, true) => {
            let key = keys.lookup().map_err(|e| {
                format!(
                    "encryption is on ({}), but the key could not be read: {e}. \
                     No new database was created, encrypted or not",
                    marker.display()
                )
            })?;
            create_private(path);
            let conn = Connection::open(path)?;
            apply_key(&conn, &key)?;
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })?;
            Ok((conn, true))
        }
        (FileKind::Plain, true) => Err(format!(
            "{} is a plain file, but encryption is on ({}). Nothing was opened. \
             Run `omacortex encrypt` to encrypt it, or `omacortex decrypt` to keep it plain \
             and turn encryption off",
            path.display(),
            marker.display()
        )
        .into()),
        (FileKind::Missing | FileKind::Empty | FileKind::Plain, false) => {
            create_private(path);
            let conn = Connection::open(path)?;
            conn.pragma_update(None, "mmap_size", PLAIN_MMAP)?;
            Ok((conn, false))
        }
    }
}

/// Create the file 0600 before SQLite opens it.
fn create_private(path: &Path) {
    let _ = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path);
    private(path);
}

/// Turn encryption on: a 0600 marker in the state directory, synced.
fn mark_encrypted(marker: &Path) -> std::io::Result<()> {
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(marker)?;
    private(marker);
    f.sync_all()?;
    if let Some(dir) = marker.parent() {
        fsync_dir(dir)?;
    }
    Ok(())
}

fn unmark_encrypted(marker: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(marker) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    if let Some(dir) = marker.parent() {
        fsync_dir(dir)?;
    }
    Ok(())
}

// -- migration -----------------------------------------------------------------

pub const DAEMON_RUNNING: &str = "the recorder is running, and the database cannot be converted under it. \
Stop it first: `systemctl --user stop omacortex` if you use the systemd unit, otherwise \
`pkill -TERM -f 'omacortex daemon'` (the bar plugin does not restart a recorder that stopped cleanly). \
Run this command again, then start the recorder: `systemctl --user start omacortex`, or reload the shell plugins";

/// Other processes that have the database open, as "name (pid N)". Only this
/// user's processes are visible, which is everyone who can open the file.
pub fn other_openers(db: &Path) -> Vec<String> {
    let db = db
        .parent()
        .and_then(|d| d.canonicalize().ok())
        .zip(db.file_name())
        .map(|(d, n)| d.join(n))
        .unwrap_or_else(|| db.to_path_buf());
    let mut names: Vec<PathBuf> = vec![db.clone()];
    for suffix in ["-wal", "-shm"] {
        let mut s = db.clone().into_os_string();
        s.push(suffix);
        names.push(PathBuf::from(s));
    }
    let me = std::process::id().to_string();
    let mut found = Vec::new();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return found;
    };
    for p in procs.flatten() {
        let pid = p.file_name().to_string_lossy().into_owned();
        if pid == me || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        if fds
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .any(|target| names.contains(&target))
        {
            let comm = std::fs::read_to_string(p.path().join("comm")).unwrap_or_default();
            found.push(format!("{} (pid {pid})", comm.trim()));
        }
    }
    found.sort();
    found
}

/// Hold the daemon lock, so no recorder starts during the conversion, and
/// refuse while anything else has the file open.
fn exclusive(paths: &Paths) -> Res<File> {
    let lock = match daemon::acquire_lock(paths) {
        Ok(f) => f,
        Err(LockError::AlreadyRunning) => return Err(DAEMON_RUNNING.into()),
        Err(LockError::Io(e)) => return Err(format!("cannot take the daemon lock: {e}").into()),
    };
    let others = other_openers(&paths.db());
    if !others.is_empty() {
        return Err(format!(
            "other programs have the database open: {}. Close them (a browser with the omaCortex \
             extension, an agent using `omacortex mcp`) and run this again",
            others.join(", ")
        )
        .into());
    }
    Ok(lock)
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Row count of every table, virtual and FTS shadow tables included.
fn row_counts(conn: &Connection, schema: &str) -> Res<Vec<(String, i64)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT name FROM {schema}.sqlite_master WHERE type = 'table' ORDER BY name"
    ))?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    names
        .into_iter()
        .map(|n| {
            let c: i64 = conn.query_row(
                &format!("SELECT count(*) FROM {schema}.{}", quote_ident(&n)),
                [],
                |r| r.get(0),
            )?;
            Ok((n, c))
        })
        .collect()
}

/// Check a finished copy: SQLite's integrity check, SQLCipher's page check
/// when encrypted, the FTS index, the schema version, and the same row count
/// in every table as the original.
fn verify_copy(
    conn: &Connection,
    encrypted: bool,
    expected: &[(String, i64)],
    user_version: i64,
) -> Res<()> {
    let integrity: Vec<String> = conn
        .prepare("PRAGMA integrity_check")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if integrity != ["ok"] {
        return Err(format!("integrity check failed: {}", integrity.join("; ")).into());
    }
    if encrypted {
        let bad: Vec<String> = conn
            .prepare("PRAGMA cipher_integrity_check")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if !bad.is_empty() {
            return Err(format!("cipher integrity check failed: {}", bad.join("; ")).into());
        }
    }
    let has_fts: bool = conn.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE name = 'activity_fts'",
        [],
        |r| r.get(0),
    )?;
    if has_fts {
        conn.execute(
            "INSERT INTO activity_fts(activity_fts) VALUES ('integrity-check')",
            [],
        )
        .map_err(|e| format!("full-text index check failed: {e}"))?;
    }
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != user_version {
        return Err(
            format!("schema version {version} in the copy, {user_version} expected").into(),
        );
    }
    let got = row_counts(conn, "main")?;
    if got != expected {
        let diff: Vec<String> = expected
            .iter()
            .map(|(n, c)| {
                let g = got.iter().find(|(gn, _)| gn == n).map(|(_, c)| *c);
                (n, c, g)
            })
            .filter(|(_, c, g)| *g != Some(**c))
            .map(|(n, c, g)| match g {
                Some(g) => format!("{n}: {g} rows, {c} expected"),
                None => format!("{n}: missing"),
            })
            .collect();
        return Err(format!(
            "row counts differ from the original: {}",
            if diff.is_empty() {
                "extra tables in the copy".to_string()
            } else {
                diff.join(", ")
            }
        )
        .into());
    }
    Ok(())
}

fn sibling(db: &Path, suffix: &str) -> PathBuf {
    let mut s = db.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn remove_temp(tmp: &Path) {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let _ = std::fs::remove_file(sibling(tmp, suffix));
    }
}

fn fsync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

type Tamper<'a> = &'a dyn Fn(&Connection) -> rusqlite::Result<()>;

/// Export `db` into a fresh temp file beside it, check the copy, and rename
/// it over `db`. `src_key` opens the original, `dst_key` encrypts the copy
/// (`None` for plain), and `reopen_key` gives the key to check the copy with.
/// `tamper` runs between export and check; only tests pass one.
fn convert(
    db: &Path,
    src_key: Option<&Key>,
    dst_key: Option<&Key>,
    reopen_key: &dyn Fn() -> Res<Option<Key>>,
    tamper: Tamper,
) -> Res<()> {
    let dir = db.parent().ok_or("the database path has no directory")?;
    let tmp = sibling(
        db,
        if dst_key.is_some() {
            ".encrypting"
        } else {
            ".decrypting"
        },
    );
    remove_temp(&tmp);
    let result = (|| -> Res<()> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let src = match src_key {
            Some(k) => open_encrypted(db, k)?,
            None => Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?,
        };
        src.busy_timeout(std::time::Duration::from_secs(10))?;
        // Fold the write-ahead log into the file, so the copy and the counts
        // see the same thing.
        src.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        let user_version: i64 = src.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let expected = row_counts(&src, "main")?;
        let attach_key = dst_key.map(Key::sqlcipher_value);
        src.execute(
            "ATTACH DATABASE ?1 AS copy KEY ?2",
            params![
                tmp.to_string_lossy(),
                attach_key.as_ref().map_or("", |k| k.as_str())
            ],
        )?;
        drop(attach_key);
        src.query_row("SELECT sqlcipher_export('copy')", [], |_| Ok(()))?;
        src.execute_batch(&format!("PRAGMA copy.user_version = {user_version};"))?;
        tamper(&src)?;
        src.execute_batch("DETACH DATABASE copy;")?;

        // Check the copy through a fresh connection, with the key as the
        // keyring returns it now.
        let encrypted = dst_key.is_some();
        match (file_kind(&tmp)?, encrypted) {
            (FileKind::Encrypted, true) | (FileKind::Plain, false) => {}
            (kind, _) => return Err(format!("the copy came out {kind:?}").into()),
        }
        {
            let check = match reopen_key()? {
                Some(k) => open_encrypted(&tmp, &k)?,
                None => Connection::open_with_flags(&tmp, OpenFlags::SQLITE_OPEN_READ_WRITE)?,
            };
            verify_copy(&check, encrypted, &expected, user_version)?;
        }
        // Closing the original checkpoints and removes its write-ahead log.
        drop(src);
        File::open(&tmp)?.sync_all()?;
        Ok(())
    })();
    if let Err(e) = result {
        remove_temp(&tmp);
        return Err(format!("{e}. {} was not changed", db.display()).into());
    }
    private(&tmp);
    if let Err(e) = std::fs::rename(&tmp, db) {
        remove_temp(&tmp);
        return Err(format!(
            "could not replace the database: {e}. {} was not changed",
            db.display()
        )
        .into());
    }
    let _ = fsync_dir(dir);
    // Any log left beside the new file belonged to the old one.
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(sibling(db, suffix));
    }
    let _ = fsync_dir(dir);
    Ok(())
}

fn no_tamper(_: &Connection) -> rusqlite::Result<()> {
    Ok(())
}

/// Encrypt the database in place. Returns what happened, for the user.
pub fn encrypt(paths: &Paths, keys: &dyn Keyring) -> Res<String> {
    encrypt_with(paths, keys, &no_tamper)
}

fn encrypt_with(paths: &Paths, keys: &dyn Keyring, tamper: Tamper) -> Res<String> {
    paths.ensure()?;
    let _lock = exclusive(paths)?;
    let db = paths.db();
    let marker = paths.encryption_marker();
    let was_on = wants_encryption(&marker)?;
    match file_kind(&db)? {
        FileKind::Encrypted => {
            if !was_on {
                mark_encrypted(&marker)?;
            }
            return Err(format!("{} is already encrypted", db.display()).into());
        }
        FileKind::Missing | FileKind::Empty if was_on => {
            // Encryption is on and the database is gone: make a new,
            // encrypted one with the key already in the keyring.
            drop(crate::store::Store::open_with(
                paths,
                crate::timeutil::system_clock(),
                keys,
            )?);
            return Ok(format!(
                "encryption was already on; a new encrypted database was created at {}",
                db.display()
            ));
        }
        FileKind::Missing | FileKind::Empty => {
            // Nothing recorded yet: create the empty store, then encrypt it.
            drop(crate::store::Store::open_with(
                paths,
                crate::timeutil::system_clock(),
                keys,
            )?);
        }
        FileKind::Plain => {}
    }
    // An entry left from before (a decrypt with --keep-key) may still open
    // an encrypted backup, so it is reused rather than replaced.
    let (key, reused) = match keys.lookup() {
        Ok(k) => (k, true),
        Err(KeyError::Missing) => {
            let fresh = Key::generate()?;
            let back = keyring::store_verified(keys, &fresh).map_err(|e| {
                format!("the key could not be stored safely: {e}. Nothing was changed")
            })?;
            (back, false)
        }
        Err(e) => {
            return Err(format!("the keyring is not usable: {e}. Nothing was changed").into());
        }
    };
    // The choice is recorded before the database changes, so no crash can
    // leave an encrypted file that a later loss would recreate as plaintext.
    // A crash in between leaves a plain file with encryption on, which
    // refuses to open and names both ways out.
    mark_encrypted(&marker)
        .map_err(|e| format!("could not record that encryption is on: {e}. Nothing was changed"))?;
    if let Err(e) = convert(&db, None, Some(&key), &|| Ok(Some(keys.lookup()?)), tamper) {
        if !was_on {
            let _ = unmark_encrypted(&marker);
        }
        return Err(e);
    }
    Ok(format!(
        "{} is now encrypted with SQLCipher. Its key is in your keyring as \"{}\"{}. \
         Losing that keyring entry makes the database unreadable.",
        db.display(),
        keyring::LABEL,
        if reused {
            " (the entry that was already there)"
        } else {
            ""
        }
    ))
}

/// Turn the encrypted database back into a plain file. The keyring entry is
/// deleted only after the plain copy is checked and in place, and kept with
/// `keep_key`.
pub fn decrypt(paths: &Paths, keys: &dyn Keyring, keep_key: bool) -> Res<String> {
    decrypt_with(paths, keys, keep_key, &no_tamper)
}

fn decrypt_with(paths: &Paths, keys: &dyn Keyring, keep_key: bool, tamper: Tamper) -> Res<String> {
    paths.ensure()?;
    let _lock = exclusive(paths)?;
    let db = paths.db();
    let marker = paths.encryption_marker();
    if file_kind(&db)? != FileKind::Encrypted {
        if wants_encryption(&marker)? {
            unmark_encrypted(&marker)?;
            let mut msg = format!(
                "{} is not encrypted; encryption is off now, so the database stays plain.",
                db.display()
            );
            forget_key(keys, keep_key, &mut msg);
            return Ok(msg);
        }
        return Err(format!("{} is not encrypted", db.display()).into());
    }
    let key = keys
        .lookup()
        .map_err(|e| format!("the key could not be read: {e}. Nothing was changed"))?;
    convert(&db, Some(&key), None, &|| Ok(None), tamper)?;
    let mut msg = format!("{} is a plain SQLite file again.", db.display());
    if let Err(e) = unmark_encrypted(&marker) {
        // The plain file now refuses to open until this is settled.
        return Err(format!(
            "{msg} But turning encryption off failed ({}: {e}); run `omacortex decrypt` again",
            marker.display()
        )
        .into());
    }
    forget_key(keys, keep_key, &mut msg);
    Ok(msg)
}

/// Delete the key from the keyring, unless `keep_key`, and say what happened.
fn forget_key(keys: &dyn Keyring, keep_key: bool, msg: &mut String) {
    if keep_key {
        msg.push_str(" The key stays in your keyring, for any encrypted backup.");
        return;
    }
    match keys.clear() {
        Ok(()) => msg.push_str(" Its key was removed from your keyring."),
        Err(e) => msg.push_str(&format!(
            " Removing its key from your keyring failed ({e}); the entry is \"{}\".",
            keyring::LABEL
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyring::tests::FakeKeyring;
    use crate::recorder::tests::temp_paths;
    use crate::store::Store;
    use crate::store::tests::TestClock;

    /// Made by the sqlite3 shell (plain SQLite 3.54.1, no SQLCipher) from the
    /// 0.1 schema in store.rs, with `PRAGMA page_size = 1024` and
    /// `journal_mode = DELETE`: three activity rows, one with "rates" in its
    /// title, and one summary.
    const PLAIN_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/plain-sqlite.db");

    fn store(paths: &Paths, keys: &dyn Keyring) -> Res<Store> {
        Store::open_with(paths, TestClock::new().clock(), keys)
    }

    fn seeded(tag: &str) -> Paths {
        let p = temp_paths(tag);
        let s = store(&p, &FakeKeyring::default()).unwrap();
        s.add_event("note", "cli", "", "left off at the auth refactor", "", None)
            .unwrap();
        let a = s
            .open_span("focus", "h", "kitty", "interest rates", "", None)
            .unwrap();
        s.close_span(a, Some(TestClock::new().now() + 60.0), 0.0)
            .unwrap();
        s.set_meta("heartbeat", "1").unwrap();
        p
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn the_header_decides() {
        let p = temp_paths("kind");
        let f = p.data_dir.join("x.db");
        assert_eq!(file_kind(&f).unwrap(), FileKind::Missing);
        std::fs::write(&f, b"").unwrap();
        assert_eq!(file_kind(&f).unwrap(), FileKind::Empty);
        std::fs::write(&f, PLAIN_FIXTURE).unwrap();
        assert_eq!(file_kind(&f).unwrap(), FileKind::Plain);
        std::fs::write(&f, b"SQLite format 3").unwrap();
        assert_eq!(file_kind(&f).unwrap(), FileKind::Encrypted);
        std::fs::write(&f, b"SQLite format 4\0 and more").unwrap();
        assert_eq!(file_kind(&f).unwrap(), FileKind::Encrypted);
        std::fs::write(&f, [0x5au8; 4096]).unwrap();
        assert_eq!(file_kind(&f).unwrap(), FileKind::Encrypted);
    }

    #[test]
    fn a_database_made_by_plain_sqlite_opens_without_a_key() {
        assert_eq!(&PLAIN_FIXTURE[..16], PLAIN_HEADER);
        let p = temp_paths("fixture");
        std::fs::write(p.db(), PLAIN_FIXTURE).unwrap();
        let keys = FakeKeyring::default();
        let s = store(&p, &keys).unwrap();
        let q = crate::store::Query {
            start: Some(0.0),
            limit: 10,
            ..Default::default()
        };
        assert_eq!(s.timeline(&q).unwrap().len(), 3);
        assert_eq!(s.search("rates", &q).unwrap().len(), 1);
        s.add_event("note", "cli", "", "still plain", "", None)
            .unwrap();
        drop(s);
        assert_eq!(keys.lookups.get(), 0, "a plain file needs no key");
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Plain);
        let s = store(&p, &keys).unwrap();
        assert_eq!(s.timeline(&q).unwrap().len(), 4);
    }

    #[test]
    fn encrypt_then_decrypt_keeps_every_row() {
        let p = seeded("roundtrip");
        let keys = FakeKeyring::default();
        let before = store(&p, &keys).unwrap().export().unwrap();
        let msg = encrypt(&p, &keys).unwrap();
        assert!(msg.contains("now encrypted"), "{msg}");
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Encrypted);
        assert_eq!(keys.stores.get(), 1);
        assert_eq!(listing(&p.data_dir), ["cortex.db"]);
        assert_eq!(
            std::fs::metadata(p.db()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let raw = std::fs::read(p.db()).unwrap();
        assert!(
            !raw.windows(5).any(|w| w == b"rates"),
            "plaintext in the file"
        );

        let s = store(&p, &keys).unwrap();
        assert_eq!(s.export().unwrap(), before);
        let q = crate::store::Query {
            start: Some(0.0),
            limit: 10,
            ..Default::default()
        };
        assert_eq!(s.search("auth refactor", &q).unwrap().len(), 1);
        s.add_event("note", "cli", "", "written encrypted", "", None)
            .unwrap();
        drop(s);
        assert!(
            encrypt(&p, &keys)
                .unwrap_err()
                .to_string()
                .contains("already encrypted")
        );

        let after = store(&p, &keys).unwrap().export().unwrap();
        decrypt(&p, &keys, true).unwrap();
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Plain);
        assert!(keys.stored.borrow().is_some(), "--keep-key keeps it");
        assert_eq!(store(&p, &keys).unwrap().export().unwrap(), after);

        // Encrypting again reuses the entry that was kept.
        encrypt(&p, &keys).unwrap();
        assert_eq!(keys.stores.get(), 1);
        let msg = decrypt(&p, &keys, false).unwrap();
        assert!(msg.contains("removed from your keyring"), "{msg}");
        assert!(keys.stored.borrow().is_none());
        assert_eq!(store(&p, &keys).unwrap().export().unwrap(), after);
        assert_eq!(listing(&p.data_dir), ["cortex.db"]);
    }

    #[test]
    fn an_encrypted_file_without_its_key_fails_closed() {
        let p = seeded("closed");
        let keys = FakeKeyring::default();
        encrypt(&p, &keys).unwrap();
        let bytes = std::fs::read(p.db()).unwrap();
        let files = listing(&p.data_dir);

        let gone = FakeKeyring::default();
        let e = store(&p, &gone).err().unwrap().to_string();
        assert!(
            e.contains("is encrypted") && e.contains("no omaCortex database key"),
            "{e}"
        );
        keys.locked.set(true);
        let e = store(&p, &keys).err().unwrap().to_string();
        assert!(e.contains("keyring is locked"), "{e}");
        keys.locked.set(false);
        keys.mismatch.set(true);
        let e = store(&p, &keys).err().unwrap().to_string();
        assert!(e.contains("does not open"), "{e}");
        // The daemon, through the default keyring (unreachable in tests),
        // refuses too and starts no plaintext file beside it.
        let cfg = crate::config::Config::with_settings(p.clone(), Default::default());
        assert!(crate::daemon::Daemon::new(cfg.clone(), TestClock::new().clock()).is_err());
        assert!(crate::api::Cortex::open(cfg, TestClock::new().clock()).is_err());

        assert_eq!(std::fs::read(p.db()).unwrap(), bytes);
        assert_eq!(listing(&p.data_dir), files);
        assert!(
            !decrypt(&p, &gone, false)
                .unwrap_err()
                .to_string()
                .is_empty()
        );
        assert_eq!(std::fs::read(p.db()).unwrap(), bytes);
    }

    #[test]
    fn encrypt_refuses_while_the_recorder_runs() {
        let p = seeded("running");
        let keys = FakeKeyring::default();
        let bytes = std::fs::read(p.db()).unwrap();
        let held = crate::daemon::acquire_lock(&p).ok().unwrap();
        let e = encrypt(&p, &keys).unwrap_err().to_string();
        assert!(
            e.contains("recorder is running") && e.contains("systemctl --user stop"),
            "{e}"
        );
        assert_eq!(
            keys.stores.get() + keys.lookups.get(),
            0,
            "the keyring was touched"
        );
        assert_eq!(std::fs::read(p.db()).unwrap(), bytes);
        drop(held);
        encrypt(&p, &keys).unwrap();
        let held = crate::daemon::acquire_lock(&p).ok().unwrap();
        let e = decrypt(&p, &keys, false).unwrap_err().to_string();
        assert!(e.contains("recorder is running"), "{e}");
        assert!(keys.stored.borrow().is_some());
        drop(held);
    }

    #[test]
    fn encrypt_refuses_while_another_program_has_the_file_open() {
        let p = seeded("openers");
        let keys = FakeKeyring::default();
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("exec 3<\"$1\"; echo ready; exec sleep 30")
            .arg("sh")
            .arg(p.db())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        let e = encrypt(&p, &keys).unwrap_err().to_string();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            e.contains("other programs have the database open") && e.contains("sleep (pid"),
            "{e}"
        );
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Plain);
        assert_eq!(keys.stores.get(), 0);
    }

    #[test]
    fn a_key_that_does_not_read_back_stops_before_any_copy() {
        let p = seeded("readback");
        let keys = FakeKeyring::default();
        keys.mismatch.set(true);
        let bytes = std::fs::read(p.db()).unwrap();
        let e = encrypt(&p, &keys).unwrap_err().to_string();
        assert!(e.contains("does not match"), "{e}");
        assert_eq!(std::fs::read(p.db()).unwrap(), bytes);
        assert_eq!(listing(&p.data_dir), ["cortex.db"]);
    }

    fn remove_db(p: &Paths) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(sibling(&p.db(), suffix));
        }
    }

    fn mmap_size(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "mmap_size", |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn encrypt_records_the_choice_outside_the_database_and_decrypt_clears_it() {
        let p = seeded("marker");
        let keys = FakeKeyring::default();
        assert!(!p.encryption_marker().exists());
        encrypt(&p, &keys).unwrap();
        let marker = p.encryption_marker();
        assert!(marker.starts_with(&p.state_dir), "{}", marker.display());
        assert_eq!(
            std::fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
            0o600
        );
        decrypt(&p, &keys, false).unwrap();
        assert!(!marker.exists(), "decrypt leaves encryption on");
    }

    #[test]
    fn a_lost_encrypted_database_is_recreated_encrypted() {
        let p = seeded("lost");
        let keys = FakeKeyring::default();
        encrypt(&p, &keys).unwrap();
        remove_db(&p);

        let s = store(&p, &keys).unwrap();
        assert!(s.encrypted(), "a recreated store says it is plain");
        s.add_event("note", "cli", "", "after the loss", "", None)
            .unwrap();
        drop(s);
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Encrypted);
        let raw = std::fs::read(p.db()).unwrap();
        assert!(!raw.windows(10).any(|w| w == b"after the "));
        assert_eq!(store(&p, &keys).unwrap().export().unwrap().len(), 1);
    }

    #[test]
    fn a_lost_encrypted_database_without_its_key_is_not_recreated() {
        let p = seeded("lostkey");
        let keys = FakeKeyring::default();
        encrypt(&p, &keys).unwrap();
        remove_db(&p);
        let e = store(&p, &FakeKeyring::default())
            .err()
            .unwrap()
            .to_string();
        assert!(
            e.contains("encryption is on") && e.contains("no omaCortex database key"),
            "{e}"
        );
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Missing);
        // The daemon refuses the same way.
        let cfg = crate::config::Config::with_settings(p.clone(), Default::default());
        assert!(crate::daemon::Daemon::new(cfg, TestClock::new().clock()).is_err());
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Missing);
    }

    #[test]
    fn a_plain_file_where_encryption_was_on_is_refused_until_the_user_chooses() {
        let p = seeded("swapped");
        let keys = FakeKeyring::default();
        encrypt(&p, &keys).unwrap();
        remove_db(&p);
        std::fs::write(p.db(), PLAIN_FIXTURE).unwrap();

        let e = store(&p, &keys).err().unwrap().to_string();
        assert!(
            e.contains("plain")
                && e.contains("omacortex encrypt")
                && e.contains("omacortex decrypt"),
            "{e}"
        );
        assert_eq!(std::fs::read(p.db()).unwrap(), PLAIN_FIXTURE);

        // Choosing plain turns encryption off without touching the file.
        let msg = decrypt(&p, &keys, true).unwrap();
        assert!(msg.contains("encryption is off"), "{msg}");
        assert!(msg.contains("stays in your keyring"), "{msg}");
        assert!(keys.stored.borrow().is_some(), "--keep-key keeps it");
        assert!(!p.encryption_marker().exists());
        assert_eq!(std::fs::read(p.db()).unwrap(), PLAIN_FIXTURE);
        assert!(!store(&p, &keys).unwrap().encrypted());

        // Choosing encrypted converts it and turns encryption back on.
        encrypt(&p, &keys).unwrap();
        assert!(p.encryption_marker().exists());
        assert_eq!(file_kind(&p.db()).unwrap(), FileKind::Encrypted);
    }

    #[test]
    fn turning_encryption_off_over_a_plain_file_honours_keep_key() {
        let p = seeded("plainoff");
        let keys = FakeKeyring::default();
        encrypt(&p, &keys).unwrap();
        remove_db(&p);
        std::fs::write(p.db(), PLAIN_FIXTURE).unwrap();
        let msg = decrypt(&p, &keys, false).unwrap();
        assert!(msg.contains("removed from your keyring"), "{msg}");
        assert!(keys.stored.borrow().is_none());
        assert!(!p.encryption_marker().exists());
        assert_eq!(std::fs::read(p.db()).unwrap(), PLAIN_FIXTURE);
    }

    #[test]
    fn an_encrypted_file_brought_in_records_that_encryption_is_on() {
        let p = seeded("import");
        let keys = FakeKeyring::default();
        encrypt(&p, &keys).unwrap();
        std::fs::remove_file(p.encryption_marker()).unwrap();
        drop(store(&p, &keys).unwrap());
        assert!(p.encryption_marker().exists());
    }

    #[test]
    fn encrypt_with_encryption_on_and_no_database_makes_an_encrypted_one() {
        let p = seeded("fresh");
        let keys = FakeKeyring::default();
        encrypt(&p, &keys).unwrap();
        remove_db(&p);
        let msg = encrypt(&p, &keys).unwrap();
        assert!(msg.contains("new encrypted database"), "{msg}");
        assert!(store(&p, &keys).unwrap().encrypted());
    }

    #[test]
    fn memory_mapping_is_only_for_a_plain_connection() {
        let p = seeded("mmap");
        let keys = FakeKeyring::default();
        let marker = p.encryption_marker();
        let plain = connect(&p.db(), &marker, &keys).unwrap();
        assert_eq!(mmap_size(&plain.0), 256 << 20);
        assert!(!plain.1);
        drop(plain);
        encrypt(&p, &keys).unwrap();
        let enc = connect(&p.db(), &marker, &keys).unwrap();
        assert_eq!(mmap_size(&enc.0), 0);
        assert!(enc.1);
        drop(enc);
        remove_db(&p);
        let fresh = connect(&p.db(), &marker, &keys).unwrap();
        assert_eq!(mmap_size(&fresh.0), 0);
        assert!(fresh.1);
    }

    #[test]
    fn a_copy_with_missing_rows_is_never_renamed_into_place() {
        let p = seeded("counts");
        let keys = FakeKeyring::default();
        let bytes = std::fs::read(p.db()).unwrap();
        let drop_row = |c: &Connection| {
            c.execute("DELETE FROM copy.meta WHERE key = 'heartbeat'", [])
                .map(|_| ())
        };
        let e = encrypt_with(&p, &keys, &drop_row).unwrap_err().to_string();
        assert!(
            e.contains("row counts differ") && e.contains("meta: 0 rows, 1 expected"),
            "{e}"
        );
        assert!(e.contains("was not changed"), "{e}");
        assert_eq!(std::fs::read(p.db()).unwrap(), bytes);
        assert_eq!(listing(&p.data_dir), ["cortex.db"]);
        assert!(
            !p.encryption_marker().exists(),
            "a failed encrypt leaves encryption on for a plain file"
        );

        // The same on the way back, and the key is kept.
        encrypt(&p, &keys).unwrap();
        let bytes = std::fs::read(p.db()).unwrap();
        let e = decrypt_with(&p, &keys, false, &drop_row)
            .unwrap_err()
            .to_string();
        assert!(e.contains("row counts differ"), "{e}");
        assert_eq!(std::fs::read(p.db()).unwrap(), bytes);
        assert!(
            keys.stored.borrow().is_some(),
            "key deleted after a failed decrypt"
        );
        assert_eq!(keys.clears.get(), 0);
    }
}
