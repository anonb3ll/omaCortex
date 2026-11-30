//! Focused-window sensor over Hyprland's IPC sockets.
//!
//! Reads `.socket2.sock` (the event stream) and asks `.socket.sock` for the
//! active window at start and after each reconnect. Only the window class,
//! title and workspace name are used; nothing is read from the window itself.
//!
//! Window capture pauses while the screen is shared. If a share's stop event
//! may have been missed, capture resumes only once the compositor's monitor
//! report confirms that nothing is being captured (Hyprland 0.57 or newer).

use super::wait;
use crate::recorder::Window;
use serde_json::Value;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub fn socket_dir() -> Option<PathBuf> {
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
    let base = Path::new(&runtime).join("hypr");
    if let Ok(sig) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        let dir = base.join(sig);
        if dir.join(".socket2.sock").exists() {
            return Some(dir);
        }
    }
    // Not inherited (e.g. a systemd unit started before Hyprland exported its
    // environment): use the newest live instance.
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&base)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let sock = e.path().join(".socket2.sock");
            let mtime = std::fs::metadata(&sock).ok()?.modified().ok()?;
            Some((mtime, e.path()))
        })
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().next().map(|(_, p)| p)
}

pub fn request(dir: &Path, command: &str) -> std::io::Result<String> {
    let mut sock = UnixStream::connect(dir.join(".socket.sock"))?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    sock.write_all(command.as_bytes())?;
    let mut buf = Vec::new();
    sock.take(4 * 1024 * 1024).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// The focused window, with its address spelled the way events spell it.
pub fn active_window(dir: &Path) -> Option<Focus> {
    parse_active_window(&request(dir, "j/activewindow").ok()?)
}

/// A focused window and the address Hyprland events use for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Focus {
    pub window: Window,
    pub address: String,
}

fn parse_active_window(json: &str) -> Option<Focus> {
    let v: Value = serde_json::from_str(json).ok()?;
    let app = v["class"].as_str().unwrap_or_default();
    let title = v["title"].as_str().unwrap_or_default();
    if app.is_empty() && title.is_empty() {
        return None;
    }
    Some(Focus {
        window: Window::new(
            app,
            title,
            v["workspace"]["name"].as_str().unwrap_or_default(),
        ),
        address: event_address(v["address"].as_str().unwrap_or_default()).to_string(),
    })
}

/// Events write a window address as bare hex; `j/activewindow` adds `0x`.
fn event_address(address: &str) -> &str {
    let address = address.trim();
    address.strip_prefix("0x").unwrap_or(address)
}

/// The first Hyprland release whose monitor report ties the `RECORD`
/// direct-scanout blocker to live screen-share sessions. Earlier releases
/// set it from a renderer flag that is only up while a frame is copied, so
/// its absence there says nothing about whether a share is running.
const CAPTURE_REPORT_SINCE: (u64, u64) = (0, 57);

/// Asks the compositor whether any screen capture is running.
///
/// `Some(false)` means Hyprland 0.57 or newer listed the direct-scanout
/// blockers of every monitor and none of them is a capture. Every other
/// outcome (an older Hyprland, a failed request, a reply in an unexpected
/// shape) is `None`: unknown, never "not sharing".
pub fn capture_active(dir: &Path) -> Option<bool> {
    let version = request(dir, "j/version").ok()?;
    let monitors = request(dir, "j/monitors all").ok()?;
    parse_capture_active(&version, &monitors)
}

fn parse_capture_active(version: &str, monitors: &str) -> Option<bool> {
    let version: Value = serde_json::from_str(version).ok()?;
    let mut parts = version["version"].as_str()?.split('.');
    let mut number = || -> Option<u64> {
        let part = parts.next()?;
        let digits = part
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(part.len());
        part[..digits].parse().ok()
    };
    if (number()?, number()?) < CAPTURE_REPORT_SINCE {
        return None;
    }
    let monitors: Value = serde_json::from_str(monitors).ok()?;
    let monitors = monitors.as_array().filter(|m| !m.is_empty())?;
    let mut capturing = false;
    for monitor in monitors {
        match monitor.get("directScanoutBlockedBy")? {
            Value::Null => {}
            Value::Array(reasons) => capturing |= reasons.iter().any(|r| r == "RECORD"),
            _ => return None,
        }
    }
    Some(capturing)
}

/// Folds Hyprland events into "the focused window is now X" readings.
///
/// ```text
/// activewindow>>CLASS,TITLE        focus moved (CLASS never contains a comma)
/// activewindowv2>>ADDRESS          address of the newly focused window
/// windowtitlev2>>ADDRESS,TITLE     a window's title changed
/// workspacev2>>ID,NAME             the active workspace changed
/// activespecial>>NAME,MONITOR      a special workspace was shown or hidden
/// closewindow>>ADDRESS             a window closed
/// screencast>>STATE,OWNER          sharing started (1) or stopped (0)
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventEffect {
    /// Nothing the recorder needs to hear.
    Ignore,
    /// The focused window changed and capture is allowed.
    Window,
    /// Screen sharing started (`true`) or stopped (`false`).
    Sharing(bool),
}

#[derive(Default)]
pub struct EventParser {
    address: String,
    pub window: Option<Window>,
    workspace: String,
    special: String,
    /// Number of observed shares that have not sent a stop event.
    active_shares: usize,
}

impl EventParser {
    /// Starts again from a snapshot of the focused window. The address comes
    /// from the snapshot too, so title changes on that window keep being
    /// followed without waiting for the next focus change.
    pub fn seed(&mut self, focus: Option<Focus>) {
        let (window, address) = match focus {
            Some(f) => (Some(f.window), f.address),
            None => (None, String::new()),
        };
        self.address = address;
        self.workspace = window
            .as_ref()
            .map(|w| w.workspace.clone())
            .unwrap_or_default();
        self.special = if self.workspace.starts_with("special:") {
            self.workspace.clone()
        } else {
            String::new()
        };
        self.window = window;
    }

    /// A window change is reported only while nothing is being shared.
    /// The focused window is still tracked during a share, so capture can
    /// resume on the same window when sharing stops.
    pub fn feed(&mut self, line: &str) -> EventEffect {
        let Some((name, data)) = line.trim_end_matches('\n').split_once(">>") else {
            return EventEffect::Ignore;
        };
        match name {
            "activewindow" => {
                let (app, title) = data.split_once(',').unwrap_or((data, ""));
                let ws = if self.special.is_empty() {
                    self.workspace.clone()
                } else {
                    self.special.clone()
                };
                self.window = if app.is_empty() && title.is_empty() {
                    None
                } else {
                    Some(Window::new(app, title, &ws))
                };
                self.visible(true)
            }
            "activewindowv2" => {
                self.address = event_address(data).to_string();
                EventEffect::Ignore
            }
            "windowtitlev2" => {
                let (addr, title) = data.split_once(',').unwrap_or((data, ""));
                let changed = match &mut self.window {
                    Some(w) if event_address(addr) == self.address && w.title != title => {
                        w.title = title.to_string();
                        true
                    }
                    _ => false,
                };
                self.visible(changed)
            }
            "workspacev2" => {
                self.workspace = data.split_once(',').map_or("", |(_, n)| n).to_string();
                EventEffect::Ignore
            }
            "activespecial" => {
                self.special = data.split_once(',').map_or(data, |(s, _)| s).to_string();
                EventEffect::Ignore
            }
            "closewindow" => {
                if event_address(data) == self.address {
                    self.address.clear();
                }
                EventEffect::Ignore
            }
            "screencast" => self.screencast(data),
            _ => EventEffect::Ignore,
        }
    }

    fn visible(&self, changed: bool) -> EventEffect {
        if changed && !self.is_sharing() {
            EventEffect::Window
        } else {
            EventEffect::Ignore
        }
    }

    fn is_sharing(&self) -> bool {
        self.active_shares > 0
    }

    /// Drops every counted share. Only for when the compositor has confirmed
    /// that nothing is being captured: a stop event can be lost while the
    /// event socket is down, and the count would otherwise never reach zero.
    fn shares_ended(&mut self) {
        self.active_shares = 0;
    }

    /// `screencast>>1,...` starts a share. `screencast>>0` (with or without
    /// a trailing owner) stops it. Anything else is ignored.
    fn screencast(&mut self, data: &str) -> EventEffect {
        let state = data.split(',').next().unwrap_or(data).trim();
        let was_sharing = self.is_sharing();
        match state {
            "1" => self.active_shares = self.active_shares.saturating_add(1),
            "0" => self.active_shares = self.active_shares.saturating_sub(1),
            _ => return EventEffect::Ignore,
        }
        let sharing = self.is_sharing();
        if sharing == was_sharing {
            return EventEffect::Ignore;
        }
        EventEffect::Sharing(sharing)
    }
}

/// While capture is paused for a share, how often to ask the compositor
/// whether any capture is still running.
const SHARE_RECHECK: Duration = Duration::from_secs(15);

pub fn run(on_window: impl Fn(Option<Window>), stop: &AtomicBool) {
    reconnect(
        socket_dir,
        |dir, parser| stream(dir, parser, &on_window, stop, SHARE_RECHECK),
        |secs| wait(stop, secs),
        stop,
    );
}

/// Finds the compositor and follows its event stream until `stop` is set,
/// reconnecting with backoff. The parser lives as long as the compositor
/// instance: a dropped socket does not end a share, so its share count must
/// survive the reconnect. A new instance starts from a fresh parser.
fn reconnect(
    mut locate: impl FnMut() -> Option<PathBuf>,
    mut connect: impl FnMut(&Path, &mut EventParser) -> std::io::Result<()>,
    mut pause: impl FnMut(f64),
    stop: &AtomicBool,
) {
    let mut backoff = 1.0_f64;
    let mut instance = None;
    let mut parser = EventParser::default();
    while !stop.load(Ordering::Relaxed) {
        match locate() {
            None => eprintln!("omacortex: hyprland: no running instance found; retrying"),
            Some(dir) => {
                if instance.as_ref() != Some(&dir) {
                    parser = EventParser::default();
                    instance = Some(dir.clone());
                }
                match connect(&dir, &mut parser) {
                    Ok(()) => backoff = 1.0,
                    Err(e) => eprintln!("omacortex: hyprland: event socket: {e}"),
                }
            }
        }
        pause(backoff);
        backoff = (backoff * 2.0).min(30.0);
    }
}

/// Clears the share count when the compositor confirms that no capture is
/// running, and says so. Returns whether capture may resume.
fn confirm_capture_ended(dir: &Path, parser: &mut EventParser, why: &str) -> bool {
    if capture_active(dir) != Some(false) {
        return false;
    }
    eprintln!("omacortex: hyprland: {why}; window capture resumed");
    parser.shares_ended();
    true
}

fn stream(
    dir: &Path,
    parser: &mut EventParser,
    on_window: &impl Fn(Option<Window>),
    stop: &AtomicBool,
    recheck: Duration,
) -> std::io::Result<()> {
    let sock = UnixStream::connect(dir.join(".socket2.sock"))?;
    sock.set_read_timeout(Some(Duration::from_secs(1)))?;
    // Still paused from before the reconnect: the stop may have been sent
    // while nobody was listening. Ask rather than guess.
    if parser.is_sharing() {
        confirm_capture_ended(
            dir,
            parser,
            "no screen capture is running after reconnecting",
        );
    }
    let mut checked = Instant::now();
    parser.seed(active_window(dir));
    if !parser.is_sharing() {
        on_window(parser.window.clone());
    }
    let mut reader = BufReader::new(sock);
    let mut line = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "event socket closed",
                ));
            }
            Ok(_) if line.ends_with(b"\n") => {
                match parser.feed(&String::from_utf8_lossy(&line)) {
                    EventEffect::Window => on_window(parser.window.clone()),
                    EventEffect::Sharing(true) => {
                        eprintln!(
                            "omacortex: hyprland: screen sharing started; window capture paused"
                        );
                        checked = Instant::now();
                        on_window(None);
                    }
                    EventEffect::Sharing(false) => {
                        eprintln!(
                            "omacortex: hyprland: screen sharing stopped; window capture resumed"
                        );
                        parser.seed(active_window(dir));
                        on_window(parser.window.clone());
                    }
                    EventEffect::Ignore => {}
                }
                line.clear();
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e),
        }
        if line.len() > 1024 * 1024 {
            line.clear();
        }
        // A share count that never returns to zero would pause capture for
        // good. While paused, check now and then that something is still
        // being captured.
        if parser.is_sharing() && checked.elapsed() >= recheck {
            checked = Instant::now();
            if confirm_capture_ended(dir, parser, "no screen capture is running any more") {
                parser.seed(active_window(dir));
                on_window(parser.window.clone());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    fn focus(app: &str, title: &str, workspace: &str, address: &str) -> Option<Focus> {
        Some(Focus {
            window: Window::new(app, title, workspace),
            address: address.into(),
        })
    }

    #[test]
    fn parser_tracks_focus_and_titles() {
        let mut p = EventParser::default();
        p.seed(focus("kitty", "shell", "1", "0f0"));
        assert_eq!(p.feed("workspacev2>>2,2"), EventEffect::Ignore);
        p.feed("activewindowv2>>abc");
        assert_eq!(
            p.feed("activewindow>>chromium,Issue 12, comments - GitHub"),
            EventEffect::Window
        );
        assert_eq!(
            p.window,
            Some(Window::new("chromium", "Issue 12, comments - GitHub", "2"))
        );
        assert_eq!(
            p.feed("windowtitlev2>>abc,Pull 13 - GitHub"),
            EventEffect::Window
        );
        assert_eq!(p.window.as_ref().unwrap().title, "Pull 13 - GitHub");
        assert_eq!(p.feed("windowtitlev2>>def,Other"), EventEffect::Ignore);
        p.feed("activespecial>>special:scratch,DP-1");
        p.feed("activewindow>>kitty,scratch");
        assert_eq!(p.window.as_ref().unwrap().workspace, "special:scratch");
        assert_eq!(p.feed("activewindow>>,"), EventEffect::Window);
        assert_eq!(p.window, None);
        assert_eq!(p.feed("garbage without separator"), EventEffect::Ignore);
    }

    #[test]
    fn seed_follows_title_changes_of_the_snapshot_window() {
        let mut p = EventParser::default();
        p.seed(focus("kitty", "shell", "1", "5a1"));
        assert_eq!(p.feed("windowtitlev2>>5a1,vim notes"), EventEffect::Window);
        assert_eq!(p.window, Some(Window::new("kitty", "vim notes", "1")));
        // Another window's title is still not ours.
        assert_eq!(p.feed("windowtitlev2>>7b2,elsewhere"), EventEffect::Ignore);

        // After a share, capture resumes from a fresh snapshot of the same
        // window, and its title changes keep counting.
        p.feed("screencast>>1,monitor");
        assert_eq!(p.feed("windowtitlev2>>5a1,during"), EventEffect::Ignore);
        assert_eq!(p.feed("screencast>>0,monitor"), EventEffect::Sharing(false));
        p.seed(focus("kitty", "during", "1", "5a1"));
        assert_eq!(p.feed("windowtitlev2>>5a1,after"), EventEffect::Window);
        assert_eq!(p.window.as_ref().unwrap().title, "after");

        // A snapshot on a special workspace keeps later focus there.
        p.seed(focus("kitty", "scratch", "special:term", "9c3"));
        p.feed("activewindow>>kitty,other tab");
        assert_eq!(p.window.as_ref().unwrap().workspace, "special:term");
    }

    #[test]
    fn active_window_reply_gives_the_event_address() {
        let reply = r#"{"address":"0x55d0c3a8b2f0","class":"kitty","title":"shell","workspace":{"id":1,"name":"1"}}"#;
        assert_eq!(
            parse_active_window(reply),
            focus("kitty", "shell", "1", "55d0c3a8b2f0")
        );
        assert_eq!(parse_active_window(r#"{"class":"","title":""}"#), None);
        assert_eq!(parse_active_window("{}"), None);
        assert_eq!(parse_active_window("not json"), None);
    }

    #[test]
    fn capture_report_is_trusted_only_when_complete() {
        let v57 = r#"{"version":"0.57.2"}"#;
        let idle = r#"[{"directScanoutBlockedBy":["CANDIDATE"]},{"directScanoutBlockedBy":null}]"#;
        let busy = r#"[{"directScanoutBlockedBy":["CANDIDATE"]},{"directScanoutBlockedBy":["RECORD","CANDIDATE"]}]"#;
        assert_eq!(parse_capture_active(v57, idle), Some(false));
        assert_eq!(parse_capture_active(v57, busy), Some(true));
        assert_eq!(
            parse_capture_active(r#"{"version":"0.58.0-dev"}"#, idle),
            Some(false)
        );
        assert_eq!(
            parse_capture_active(r#"{"version":"1.0"}"#, idle),
            Some(false)
        );

        // Older Hyprland: RECORD is a per-frame flag there, so silence is no proof.
        assert_eq!(parse_capture_active(r#"{"version":"0.56.0"}"#, idle), None);
        assert_eq!(parse_capture_active(r#"{"version":"0.56.0"}"#, busy), None);
        // Anything incomplete or unexpected is unknown, never "not sharing".
        for monitors in [
            "[]",
            "{}",
            "not json",
            r#"[{"directScanoutBlockedBy":["CANDIDATE"]},{"name":"DP-2"}]"#,
            r#"[{"directScanoutBlockedBy":"RECORD"}]"#,
        ] {
            assert_eq!(parse_capture_active(v57, monitors), None, "{monitors}");
        }
        for version in [
            "{}",
            r#"{"version":""}"#,
            r#"{"version":"0"}"#,
            r#"{"version":"x.57"}"#,
            "nope",
        ] {
            assert_eq!(parse_capture_active(version, idle), None, "{version}");
        }
    }

    #[test]
    fn screencast_pauses_capture_and_remembers_the_window() {
        let mut p = EventParser::default();
        p.seed(focus("kitty", "shell", "1", "0f0"));
        assert!(!p.is_sharing());

        assert_eq!(p.feed("screencast>>1,0"), EventEffect::Sharing(true));
        assert!(p.is_sharing());
        // A second client keeps capture paused after the first one stops.
        assert_eq!(p.feed("screencast>>1,1"), EventEffect::Ignore);
        assert_eq!(p.feed("screencast>>2,0"), EventEffect::Ignore);
        assert_eq!(p.feed("screencast>>0,1"), EventEffect::Ignore);
        assert!(p.is_sharing());

        // Focus still updates, but nothing is emitted while sharing.
        assert_eq!(p.feed("activewindowv2>>abc"), EventEffect::Ignore);
        assert_eq!(p.feed("windowtitlev2>>abc,notes"), EventEffect::Ignore);
        assert_eq!(p.window.as_ref().unwrap().title, "notes");
        assert_eq!(p.feed("activewindow>>editor,buffer"), EventEffect::Ignore);
        assert_eq!(p.window, Some(Window::new("editor", "buffer", "1")));

        assert_eq!(p.feed("screencast>>0"), EventEffect::Sharing(false));
        assert!(!p.is_sharing());
        assert_eq!(p.window, Some(Window::new("editor", "buffer", "1")));
        // Already stopped: `>>0,...` is not another transition.
        assert_eq!(p.feed("screencast>>0,1"), EventEffect::Ignore);
        assert_eq!(p.feed("activewindow>>kitty,shell"), EventEffect::Window);
    }

    #[test]
    fn reconnect_loop_keeps_the_parser_for_one_instance() {
        let stop = AtomicBool::new(false);
        let dirs = RefCell::new(vec!["/a", "/a", "/b", "/b"].into_iter());
        let sharing_on_entry = RefCell::new(Vec::new());
        let pauses = RefCell::new(Vec::new());
        reconnect(
            || dirs.borrow_mut().next().map(PathBuf::from),
            |dir, parser| {
                sharing_on_entry
                    .borrow_mut()
                    .push((dir.to_str().unwrap().to_string(), parser.is_sharing()));
                parser.feed("screencast>>1,monitor");
                if sharing_on_entry.borrow().len() == 4 {
                    stop.store(true, Ordering::Relaxed);
                }
                Err(std::io::Error::new(ErrorKind::UnexpectedEof, "closed"))
            },
            |secs| pauses.borrow_mut().push(secs),
            &stop,
        );
        // Same instance: the share survives the reconnect. A new instance
        // starts clean.
        assert_eq!(
            sharing_on_entry.into_inner(),
            [
                ("/a".to_string(), false),
                ("/a".to_string(), true),
                ("/b".to_string(), false),
                ("/b".to_string(), true),
            ]
        );
        assert_eq!(pauses.into_inner(), [1.0, 2.0, 4.0, 8.0]);
    }

    /// What the fake compositor answers on its request socket.
    struct Compositor {
        version: &'static str,
        title: &'static str,
        capturing: bool,
        asked: Vec<String>,
    }

    /// A fake Hyprland instance: the test drives the event socket, and a
    /// thread answers requests from the shared [`Compositor`] state.
    struct FakeHyprland {
        dir: PathBuf,
        events: UnixListener,
        state: Arc<Mutex<Compositor>>,
        done: Arc<AtomicBool>,
        server: Option<JoinHandle<()>>,
    }

    impl FakeHyprland {
        fn new(name: &str, version: &'static str) -> Self {
            let dir = std::env::temp_dir().join(format!("oc-hypr-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir(&dir).unwrap();
            let events = UnixListener::bind(dir.join(".socket2.sock")).unwrap();
            let requests = UnixListener::bind(dir.join(".socket.sock")).unwrap();
            requests.set_nonblocking(true).unwrap();
            let state = Arc::new(Mutex::new(Compositor {
                version,
                title: "initial",
                capturing: false,
                asked: Vec::new(),
            }));
            let done = Arc::new(AtomicBool::new(false));
            let server = {
                let (state, done) = (state.clone(), done.clone());
                std::thread::spawn(move || {
                    while !done.load(Ordering::Relaxed) {
                        let Ok((mut conn, _)) = requests.accept() else {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        };
                        conn.set_nonblocking(false).unwrap();
                        let mut buf = [0; 64];
                        let n = conn.read(&mut buf).unwrap();
                        let command = String::from_utf8_lossy(&buf[..n]).into_owned();
                        let mut s = state.lock().unwrap();
                        let reply = match command.as_str() {
                            "j/activewindow" => format!(
                                r#"{{"address":"0xabc","class":"editor","title":"{}","workspace":{{"name":"1"}}}}"#,
                                s.title
                            ),
                            "j/version" => format!(r#"{{"version":"{}"}}"#, s.version),
                            "j/monitors all" => format!(
                                r#"[{{"directScanoutBlockedBy":["CANDIDATE"]}},{{"directScanoutBlockedBy":{}}}]"#,
                                if s.capturing { r#"["RECORD"]"# } else { "null" }
                            ),
                            other => panic!("unexpected request {other:?}"),
                        };
                        s.asked.push(command);
                        drop(s);
                        conn.write_all(reply.as_bytes()).unwrap();
                    }
                })
            };
            Self {
                dir,
                events,
                state,
                done,
                server: Some(server),
            }
        }

        fn set(&self, title: &'static str, capturing: bool) {
            let mut s = self.state.lock().unwrap();
            s.title = title;
            s.capturing = capturing;
        }

        /// Waits until `command` has been asked `times` times in all.
        fn wait_for(&self, command: &str, times: usize) {
            for _ in 0..1000 {
                let s = self.state.lock().unwrap();
                if s.asked.iter().filter(|c| *c == command).count() >= times {
                    return;
                }
                drop(s);
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("{command} was not asked {times} times");
        }

        fn asked(&self, command: &str) -> usize {
            let s = self.state.lock().unwrap();
            s.asked.iter().filter(|c| *c == command).count()
        }
    }

    impl Drop for FakeHyprland {
        fn drop(&mut self) {
            self.done.store(true, Ordering::Relaxed);
            if let Some(server) = self.server.take() {
                let _ = server.join();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Runs the real reconnect loop against `hypr` for `connections` event
    /// connections, with `script` playing the compositor's side, and returns
    /// the titles the recorder was given (`None` is a pause).
    fn record(
        hypr: &FakeHyprland,
        connections: usize,
        recheck: Duration,
        script: impl FnOnce(&FakeHyprland, &mut dyn FnMut() -> UnixStream) + Send,
    ) -> Vec<Option<String>> {
        let seen = RefCell::new(Vec::new());
        let emit = |window: Option<Window>| seen.borrow_mut().push(window.map(|w| w.title));
        let stop = AtomicBool::new(false);
        let opened = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let compositor = scope.spawn(|| {
                let mut accept = || hypr.events.accept().unwrap().0;
                script(hypr, &mut accept);
            });
            reconnect(
                || Some(hypr.dir.clone()),
                |dir, parser| {
                    let result = stream(dir, parser, &emit, &stop, recheck);
                    if opened.fetch_add(1, Ordering::Relaxed) + 1 == connections {
                        stop.store(true, Ordering::Relaxed);
                    }
                    result
                },
                |_| {},
                &stop,
            );
            compositor.join().unwrap();
        });
        seen.into_inner()
    }

    #[test]
    fn reconnect_keeps_capture_paused_until_share_stops() {
        let hypr = FakeHyprland::new("paused", "0.57.2");
        let seen = record(&hypr, 2, Duration::from_secs(3600), |hypr, accept| {
            let mut first = accept();
            hypr.wait_for("j/activewindow", 1);
            hypr.set("during share", true);
            first.write_all(b"screencast>>1,monitor\n").unwrap();
            drop(first);
            // The share is still running: the reconnect asks, and stays paused.
            let mut second = accept();
            hypr.wait_for("j/activewindow", 2);
            hypr.set("resumed", false);
            second
                .write_all(b"activewindow>>editor,also during share\nscreencast>>0,monitor\n")
                .unwrap();
            hypr.wait_for("j/activewindow", 3);
        });
        assert_eq!(seen, [Some("initial".into()), None, Some("resumed".into())]);
        assert_eq!(hypr.asked("j/monitors all"), 1);
    }

    #[test]
    fn stop_lost_while_disconnected_resumes_once_confirmed() {
        let hypr = FakeHyprland::new("lost-stop", "0.57.2");
        let seen = record(&hypr, 2, Duration::from_secs(3600), |hypr, accept| {
            let mut first = accept();
            hypr.wait_for("j/activewindow", 1);
            hypr.set("during share", true);
            first.write_all(b"screencast>>1,monitor\n").unwrap();
            drop(first);
            // The share ends while nobody listens; its stop is never seen.
            hypr.set("after share", false);
            let _second = accept();
            hypr.wait_for("j/activewindow", 2);
        });
        assert_eq!(
            seen,
            [Some("initial".into()), None, Some("after share".into())]
        );
    }

    #[test]
    fn stop_lost_on_older_hyprland_stays_paused() {
        let hypr = FakeHyprland::new("old", "0.56.0");
        let seen = record(&hypr, 2, Duration::ZERO, |hypr, accept| {
            let mut first = accept();
            hypr.wait_for("j/activewindow", 1);
            hypr.set("during share", true);
            first.write_all(b"screencast>>1,monitor\n").unwrap();
            drop(first);
            hypr.set("after share", false);
            let mut second = accept();
            hypr.wait_for("j/activewindow", 2);
            // Its report cannot prove the share ended, however often it is asked.
            hypr.wait_for("j/monitors all", 3);
            second.write_all(b"workspacev2>>2,2\n").unwrap();
        });
        assert_eq!(seen, [Some("initial".into()), None]);
    }

    #[test]
    fn paused_capture_rechecks_and_resumes_when_nothing_is_captured() {
        let hypr = FakeHyprland::new("recheck", "0.57.2");
        let seen = record(&hypr, 1, Duration::ZERO, |hypr, accept| {
            let mut events = accept();
            hypr.wait_for("j/activewindow", 1);
            hypr.set("during share", true);
            // Two shares start, but only one stop arrives: the count is stuck.
            events
                .write_all(b"screencast>>1,monitor\nscreencast>>1,monitor\n")
                .unwrap();
            hypr.wait_for("j/monitors all", 1);
            events.write_all(b"screencast>>0,monitor\n").unwrap();
            hypr.wait_for("j/monitors all", 2);
            // Still capturing: nothing resumes. Then capture really ends.
            hypr.set("after share", false);
            hypr.wait_for("j/activewindow", 2);
        });
        assert_eq!(
            seen,
            [Some("initial".into()), None, Some("after share".into())]
        );
    }
}
