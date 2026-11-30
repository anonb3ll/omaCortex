//! The database key, and where it is kept: the desktop's Secret Service
//! keyring, reached by running `secret-tool` (libsecret), the same way the
//! media sensor reaches MPRIS through `busctl`. No D-Bus library is linked.
//!
//! The key is 32 random bytes from the kernel. It goes to `secret-tool store`
//! as one base64 line on stdin, never in argv, and is never printed or logged.
//! A value with a line break in it is refused in both directions.

use std::ffi::OsString;
use std::fmt;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const KEY_LEN: usize = 32;
pub const LABEL: &str = "omaCortex database key";
/// The fixed attributes the keyring entry is stored and found under.
pub const ATTRIBUTES: [&str; 4] = ["application", "omacortex", "item", "database-key"];
/// An unlock prompt can be on screen; wait for the person, but not forever.
const TIMEOUT: Duration = Duration::from_secs(120);

/// 32 key bytes. Debug never shows them, and they are wiped on drop.
pub struct Key([u8; KEY_LEN]);

impl Key {
    /// 32 bytes from getrandom(2), or /dev/urandom if that is unavailable.
    pub fn generate() -> std::io::Result<Self> {
        let mut k = [0u8; KEY_LEN];
        let mut filled = 0;
        while filled < KEY_LEN {
            let n =
                unsafe { libc::getrandom(k[filled..].as_mut_ptr().cast(), KEY_LEN - filled, 0) };
            if n > 0 {
                filled += n as usize;
                continue;
            }
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            std::fs::File::open("/dev/urandom")?.read_exact(&mut k)?;
            break;
        }
        if k.iter().all(|&b| b == 0) {
            return Err(std::io::Error::other("the random source returned zeros"));
        }
        Ok(Self(k))
    }

    fn base64(&self) -> String {
        base64_encode(&self.0)
    }

    fn from_base64(s: &str) -> Result<Self, KeyError> {
        let v = base64_decode(s).ok_or(KeyError::Malformed)?;
        let k: [u8; KEY_LEN] = v.as_slice().try_into().map_err(|_| KeyError::Malformed)?;
        Ok(Self(k))
    }

    /// The raw-key form SQLCipher takes, `x'<64 hex>'`, so no KDF runs on
    /// open. Use it only as a bound value or a PRAGMA value, never in SQL text.
    pub fn sqlcipher_value(&self) -> Wiped {
        let mut s = String::with_capacity(3 + 2 * KEY_LEN);
        s.push_str("x'");
        for b in self.0 {
            s.push(char::from(b"0123456789ABCDEF"[usize::from(b >> 4)]));
            s.push(char::from(b"0123456789ABCDEF"[usize::from(b & 15)]));
        }
        s.push('\'');
        Wiped(s)
    }

    /// Byte-for-byte equality without an early exit.
    pub fn same_as(&self, other: &Key) -> bool {
        self.0
            .iter()
            .zip(other.0.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(<hidden>)")
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        for b in self.0.iter_mut() {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

/// A string holding key material, overwritten when dropped.
pub struct Wiped(String);

impl Wiped {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for Wiped {
    fn drop(&mut self) {
        // SAFETY: zero bytes are valid UTF-8.
        for b in unsafe { self.0.as_bytes_mut() } {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.len();
        let v = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= n {
                out.push(char::from(B64[((v >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.as_bytes();
    if s.is_empty() || !s.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    for (ci, chunk) in s.chunks(4).enumerate() {
        let last = ci == s.len() / 4 - 1;
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut v = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            let d = if i >= 4 - pad {
                0
            } else {
                B64.iter().position(|&x| x == c)? as u32
            };
            v = (v << 6) | d;
        }
        let bytes = [(v >> 16) as u8, (v >> 8) as u8, v as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    Some(out)
}

#[derive(Debug, PartialEq, Eq)]
pub enum KeyError {
    /// `secret-tool` is not on PATH.
    NotInstalled,
    /// No Secret Service answered on the session bus.
    NoService(String),
    /// The keyring is locked and was not unlocked.
    Locked(String),
    /// The keyring has no omaCortex key.
    Missing,
    /// The entry is not one base64 line holding 32 bytes.
    Malformed,
    /// What was read back is not what was stored.
    Mismatch,
    /// A value with a line break was about to be stored.
    MultiLine,
    TimedOut,
    Failed(String),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::NotInstalled => {
                f.write_str("`secret-tool` is not installed (it comes with libsecret)")
            }
            KeyError::NoService(m) => write!(
                f,
                "no Secret Service is running on the session bus (gnome-keyring, KeePassXC or similar): {m}"
            ),
            KeyError::Locked(m) => write!(
                f,
                "the keyring is locked; unlock it (log in again, or open your keyring manager) and retry: {m}"
            ),
            KeyError::Missing => write!(
                f,
                "the keyring has no omaCortex database key (attributes application=omacortex item=database-key)"
            ),
            KeyError::Malformed => f.write_str(
                "the keyring entry for the omaCortex database key is not one base64 line holding 32 bytes",
            ),
            KeyError::Mismatch => f.write_str(
                "the key read back from the keyring does not match the key that was stored",
            ),
            KeyError::MultiLine => {
                f.write_str("refused to store a value with a line break in the keyring")
            }
            KeyError::TimedOut => write!(
                f,
                "the keyring did not answer within {} s (an unlock prompt left open?)",
                TIMEOUT.as_secs()
            ),
            KeyError::Failed(m) => write!(f, "secret-tool failed: {m}"),
        }
    }
}

impl std::error::Error for KeyError {}

/// Where the database key lives. Production uses [`SecretTool`]; tests use
/// fakes, and never the real keyring.
pub trait Keyring {
    fn store(&self, key: &Key) -> Result<(), KeyError>;
    /// The stored key, or [`KeyError::Missing`].
    fn lookup(&self) -> Result<Key, KeyError>;
    fn clear(&self) -> Result<(), KeyError>;
}

/// Store a key, read it back and check it byte for byte. Returns the key as
/// read back.
pub fn store_verified(keys: &dyn Keyring, key: &Key) -> Result<Key, KeyError> {
    keys.store(key)?;
    let back = keys.lookup()?;
    if back.same_as(key) {
        Ok(back)
    } else {
        Err(KeyError::Mismatch)
    }
}

/// The `secret-tool` program.
pub struct SecretTool {
    program: OsString,
    /// Arguments before secret-tool's own: a test runs a stand-in through `sh`.
    prefix: Vec<OsString>,
}

impl SecretTool {
    /// `secret-tool` from PATH. A test build points nowhere, so no test can
    /// reach the real keyring through this.
    pub fn system() -> Self {
        #[cfg(not(test))]
        let program = OsString::from("secret-tool");
        #[cfg(test)]
        let program = OsString::from("/dev/null/secret-tool-is-not-used-in-tests");
        Self {
            program,
            prefix: Vec::new(),
        }
    }

    /// A stand-in shell script, for tests.
    #[cfg(test)]
    pub fn stand_in(script: &std::path::Path) -> Self {
        Self {
            program: OsString::from("sh"),
            prefix: vec![script.as_os_str().to_owned()],
        }
    }

    fn command(&self, verb: &str, extra: &[&str]) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.prefix)
            .arg(verb)
            .args(extra)
            .args(ATTRIBUTES)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    /// Run one secret-tool command; `input` goes to its stdin.
    fn run(&self, mut cmd: Command, input: Option<&[u8]>) -> Result<Done, KeyError> {
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => KeyError::NotInstalled,
            _ => KeyError::Failed(e.to_string()),
        })?;
        if let Some(bytes) = input
            && let Some(mut stdin) = child.stdin.take()
        {
            let wrote = stdin.write_all(bytes);
            drop(stdin);
            if let Err(e) = wrote {
                let _ = child.kill();
                let _ = child.wait();
                return Err(KeyError::Failed(e.to_string()));
            }
        }
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if started.elapsed() > TIMEOUT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(KeyError::TimedOut);
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(KeyError::Failed(e.to_string())),
            }
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        if let Some(mut s) = child.stdout.take() {
            let _ = s.read_to_end(&mut out);
        }
        if let Some(mut s) = child.stderr.take() {
            let _ = s.read_to_end(&mut err);
        }
        Ok(Done {
            ok: status.success(),
            out,
            err: String::from_utf8_lossy(&err)
                .trim()
                .chars()
                .take(300)
                .collect(),
        })
    }

    /// Store one line. Anything with a line break is refused before
    /// secret-tool runs.
    fn store_line(&self, line: &str) -> Result<(), KeyError> {
        if line.is_empty() || line.contains(['\n', '\r']) {
            return Err(KeyError::MultiLine);
        }
        let done = self.run(
            self.command("store", &[&format!("--label={LABEL}")]),
            Some(line.as_bytes()),
        )?;
        if done.ok {
            Ok(())
        } else {
            Err(classify(done.err.clone()))
        }
    }
}

struct Done {
    ok: bool,
    out: Vec<u8>,
    err: String,
}

impl Drop for Done {
    fn drop(&mut self) {
        for b in self.out.iter_mut() {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

/// Name the cause from secret-tool's error text.
fn classify(err: String) -> KeyError {
    let lower = err.to_lowercase();
    if lower.contains("org.freedesktop.secrets")
        || lower.contains("not provided by any")
        || lower.contains("autolaunch")
        || lower.contains("session bus")
        || lower.contains("dbus_session_bus_address")
    {
        KeyError::NoService(err)
    } else if lower.contains("lock") || lower.contains("dismissed") || lower.contains("prompt") {
        KeyError::Locked(err)
    } else if err.is_empty() {
        KeyError::Failed("exited with an error and no message".into())
    } else {
        KeyError::Failed(err)
    }
}

impl Keyring for SecretTool {
    fn store(&self, key: &Key) -> Result<(), KeyError> {
        let line = Wiped(key.base64());
        self.store_line(line.as_str())
    }

    fn lookup(&self) -> Result<Key, KeyError> {
        let done = self.run(self.command("lookup", &[]), None)?;
        if !done.ok {
            // secret-tool exits 1 with no message when nothing matches.
            return Err(if done.err.is_empty() && done.out.is_empty() {
                KeyError::Missing
            } else {
                classify(done.err.clone())
            });
        }
        let text = std::str::from_utf8(&done.out).map_err(|_| KeyError::Malformed)?;
        let text = text.strip_suffix('\n').unwrap_or(text);
        if text.is_empty() {
            return Err(KeyError::Missing);
        }
        if text.contains(['\n', '\r']) {
            return Err(KeyError::Malformed);
        }
        Key::from_base64(text)
    }

    fn clear(&self) -> Result<(), KeyError> {
        let done = self.run(self.command("clear", &[]), None)?;
        if done.ok {
            Ok(())
        } else {
            Err(classify(done.err.clone()))
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    /// An in-memory keyring for the migration tests.
    #[derive(Default)]
    pub struct FakeKeyring {
        pub stored: RefCell<Option<[u8; KEY_LEN]>>,
        pub locked: Cell<bool>,
        /// Lookups return a different key.
        pub mismatch: Cell<bool>,
        pub stores: Cell<u32>,
        pub lookups: Cell<u32>,
        pub clears: Cell<u32>,
    }

    impl Keyring for FakeKeyring {
        fn store(&self, key: &Key) -> Result<(), KeyError> {
            self.stores.set(self.stores.get() + 1);
            if self.locked.get() {
                return Err(KeyError::Locked("fake keyring is locked".into()));
            }
            *self.stored.borrow_mut() = Some(key.0);
            Ok(())
        }
        fn lookup(&self) -> Result<Key, KeyError> {
            self.lookups.set(self.lookups.get() + 1);
            if self.locked.get() {
                return Err(KeyError::Locked("fake keyring is locked".into()));
            }
            let mut k = self.stored.borrow().ok_or(KeyError::Missing)?;
            if self.mismatch.get() {
                k[0] ^= 1;
            }
            Ok(Key(k))
        }
        fn clear(&self) -> Result<(), KeyError> {
            self.clears.set(self.clears.get() + 1);
            *self.stored.borrow_mut() = None;
            Ok(())
        }
    }

    /// A `secret-tool` stand-in in its own directory. It logs its argv, keeps
    /// the secret in a file, and behaves as `mode` says.
    struct StandIn {
        dir: PathBuf,
        tool: SecretTool,
    }

    impl StandIn {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("oc-secret-tool-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("secret-tool.sh");
            std::fs::write(
                &script,
                format!(
                    r#"d='{}'
printf '%s\n' "$*" >> "$d/argv"
mode=$(cat "$d/mode" 2>/dev/null)
case "$mode" in
  locked) echo "secret-tool: Cannot get secret of a locked object" >&2; exit 1;;
  noservice) echo "secret-tool: The name org.freedesktop.secrets was not provided by any .service files" >&2; exit 1;;
esac
case "$1" in
  store) cat > "$d/secret";;
  lookup)
    [ -f "$d/secret" ] || exit 1
    if [ "$mode" = mismatch ]; then printf 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='; else cat "$d/secret"; fi;;
  clear) rm -f "$d/secret";;
esac
"#,
                    dir.display()
                ),
            )
            .unwrap();
            Self {
                tool: SecretTool::stand_in(&script),
                dir,
            }
        }
        fn mode(&self, m: &str) {
            std::fs::write(self.dir.join("mode"), m).unwrap();
        }
        fn argv(&self) -> String {
            std::fs::read_to_string(self.dir.join("argv")).unwrap_or_default()
        }
        fn secret_file(&self) -> PathBuf {
            self.dir.join("secret")
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn assert_not_in(haystack: &str, key: &Key) {
        assert!(!haystack.contains(&key.base64()), "base64 key leaked");
        let hex = key.sqlcipher_value();
        let hex = &hex.as_str()[2..2 + 2 * KEY_LEN];
        assert!(!haystack.to_uppercase().contains(hex), "hex key leaked");
    }

    #[test]
    fn base64_matches_known_vectors_and_round_trips() {
        for (raw, enc) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(raw), enc);
            if !raw.is_empty() {
                assert_eq!(base64_decode(enc).unwrap(), raw);
            }
        }
        let k = Key::generate().unwrap();
        let b = k.base64();
        assert_eq!(b.len(), 44);
        assert!(Key::from_base64(&b).unwrap().same_as(&k));
        for bad in ["", "Zg=", "Z===", "Zg==Zg==", "Zm9v!A==", "Zm9v"] {
            assert!(Key::from_base64(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_are_random_hidden_and_in_raw_form() {
        let (a, b) = (Key::generate().unwrap(), Key::generate().unwrap());
        assert!(!a.same_as(&b));
        assert_eq!(format!("{a:?}"), "Key(<hidden>)");
        let v = a.sqlcipher_value();
        assert_eq!(v.as_str().len(), 67);
        assert!(v.as_str().starts_with("x'") && v.as_str().ends_with('\''));
    }

    #[test]
    fn store_reads_back_and_keeps_the_key_out_of_argv() {
        let s = StandIn::new("store");
        let k = Key::generate().unwrap();
        let back = store_verified(&s.tool, &k).unwrap();
        assert!(back.same_as(&k));
        // One base64 line, no newline, on stdin.
        let stored = std::fs::read_to_string(s.secret_file()).unwrap();
        assert_eq!(stored.len(), 44);
        assert!(!stored.contains('\n'));
        let argv = s.argv();
        assert!(argv.starts_with(
            "store --label=omaCortex database key application omacortex item database-key\n"
        ));
        assert!(argv.contains("lookup application omacortex item database-key\n"));
        assert_not_in(&argv, &k);
        s.tool.clear().unwrap();
        assert!(!s.secret_file().exists());
        assert_eq!(s.tool.lookup().unwrap_err(), KeyError::Missing);
    }

    #[test]
    fn a_read_back_that_differs_is_refused() {
        let s = StandIn::new("mismatch");
        s.mode("mismatch");
        let k = Key::generate().unwrap();
        assert_eq!(store_verified(&s.tool, &k).unwrap_err(), KeyError::Mismatch);
    }

    #[test]
    fn locked_and_absent_keyrings_name_the_cause() {
        let s = StandIn::new("locked");
        s.mode("locked");
        let e = s.tool.lookup().unwrap_err();
        assert!(matches!(e, KeyError::Locked(_)), "{e:?}");
        assert!(e.to_string().contains("keyring is locked"));
        assert!(matches!(
            s.tool.store(&Key::generate().unwrap()),
            Err(KeyError::Locked(_))
        ));
        s.mode("noservice");
        let e = s.tool.lookup().unwrap_err();
        assert!(matches!(e, KeyError::NoService(_)), "{e:?}");
        s.mode("");
        assert_eq!(s.tool.lookup().unwrap_err(), KeyError::Missing);
        let missing = SecretTool {
            program: "/nonexistent/secret-tool".into(),
            prefix: Vec::new(),
        };
        assert_eq!(missing.lookup().unwrap_err(), KeyError::NotInstalled);
    }

    #[test]
    fn multi_line_values_are_refused_both_ways() {
        let s = StandIn::new("multiline");
        assert_eq!(
            s.tool.store_line("Zm9v\nYmFy").unwrap_err(),
            KeyError::MultiLine
        );
        assert_eq!(
            s.tool.store_line("Zm9v\r").unwrap_err(),
            KeyError::MultiLine
        );
        assert_eq!(s.argv(), "", "secret-tool must not run for a refused value");
        let k = Key::generate().unwrap();
        std::fs::write(s.secret_file(), format!("{}\n{}\n", k.base64(), k.base64())).unwrap();
        assert_eq!(s.tool.lookup().unwrap_err(), KeyError::Malformed);
        // One trailing newline, as a terminal-minded tool might add, is fine.
        std::fs::write(s.secret_file(), format!("{}\n", k.base64())).unwrap();
        assert!(s.tool.lookup().unwrap().same_as(&k));
    }

    #[test]
    fn the_test_build_cannot_reach_the_real_keyring() {
        let e = SecretTool::system().lookup().unwrap_err();
        assert!(matches!(e, KeyError::Failed(_)), "{e:?}");
    }
}
