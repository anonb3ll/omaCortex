# omaCortex

A private, local memory of your day for [Omarchy](https://omarchy.org).

omaCortex keeps track of what you were doing on your computer: which windows
you worked in, what you watched and listened to, which pages you read and
which files you opened. It shows that in a bar panel ("Where was I?"), finds
the thing you half remember (`omacortex recall "that article about rates
last week"`), summarizes your day with a **local** model, and gives your AI
agents the same memory over **MCP**, so they stop asking you to repeat
yourself.

It is the operating-system counterpart of a browser memory extension: one
timeline across every app, kept on your machine.

<p align="center"><img src="preview.png" alt="The omaCortex panel: today's sessions, media, files, notes and a summary" width="420"></p>

## Privacy first

- **Off until you say so.** Nothing is recorded until you press *Start
  recording* or run `omacortex enable`.
- **Local only.** One SQLite database in `~/.local/share/omacortex/`, mode
  `0600`, directory `0700`. omaCortex makes no network connections except to
  a model server on `127.0.0.1`; any other model endpoint is refused unless
  you set `model.allow_remote = true`. The optional
  [meaning recall](#meaning-recall) model is a download you start; omacortex
  never fetches it.
- **Metadata, not content.** It records the focused window's app and title,
  the title of what is playing, and the paths of files you open. If you
  connect a browser, also the title, site, author and address of the pages
  you read, never their text. It never takes screenshots, reads window
  contents, logs keystrokes or reads the clipboard.
- **Never recorded:** password managers (1Password, Bitwarden, KeePassXC,
  Proton Pass), pinentry and polkit prompts, private/incognito browser
  windows, sign-in, banking and 2FA pages, account, sign-in, bank and
  password-manager web sites, workspaces you exclude, and files under
  `~/.ssh`, `~/.gnupg`, `~/.password-store` or with key-like names. An
  excluded window leaves a gap; it is not stored under another name.
- **Paused while you share your screen.** Window capture stops while
  Hyprland reports a screen share or screenshot, and resumes when it ends.
  If the connection to Hyprland drops during a share and the stop is
  missed, capture stays paused until Hyprland confirms that nothing is
  being captured; it asks on reconnect and every 15 seconds while paused.
  That needs Hyprland 0.57 or newer. On older versions capture stays paused
  until the share's stop arrives or Hyprland or omaCortex restarts.
- **Scrubbed:** e-mail addresses, API tokens and long secrets, and URL query
  strings are removed from every title before it is stored.
- **You stay in control.** Pause from the bar (right-click), for an hour, or
  until you resume. *Forget last 15 min* in the panel, or
  `omacortex forget --app signal`, `--since/--until`, `--all`. Window
  history older than 30 days is deleted automatically; what you watched,
  read, opened and noted is kept for a year so a title can still be found
  months later (both are settings). Deleted rows are overwritten
  (`secure_delete`), and `forget --all` also vacuums the file.
- **Optional encryption at rest.** `omacortex encrypt` turns the database
  into a SQLCipher file whose random key is kept in your desktop keyring.
  It protects a stolen or discarded disk, a copied file and backups, not
  your data from programs running in your unlocked session. See
  [Encryption at rest](#encryption-at-rest).
- **Agents can read, not erase or resume.** The MCP server is read-only apart
  from adding notes (which you can turn off). It cannot delete history,
  change privacy settings or resume a paused recorder.

See [PRIVACY.md](PRIVACY.md) for the full list.

## Install

### As an Omarchy plugin

```bash
omarchy plugin add https://github.com/anonb3ll/omaCortex --enable
```

This adds the bar icon. The recorder itself is a small Rust binary, so the
first time you open the panel it offers **Install recorder**, which runs
`install.sh` in a terminal. If `cargo` is on `PATH` it builds. That build
needs Rust 1.89 or newer, a C compiler (`cc`, `gcc`, or `clang`), `make` and
`perl`, because SQLite, SQLCipher and OpenSSL's crypto library are compiled
in, and it stops with install advice when one is missing. Otherwise it
downloads the release binary for your architecture and checks its sha256.
Examples: `sudo pacman -S rust base-devel perl`,
`sudo apt install rustc cargo build-essential perl`,
`sudo dnf install rust cargo gcc make perl`. Then press **Start recording**.

Or do both steps from a terminal:

```bash
omarchy plugin add https://github.com/anonb3ll/omaCortex --enable
~/.config/omarchy/plugins/io.github.anonb3ll.omacortex/install.sh
```

At run time it needs only what Omarchy ships (`busctl` from systemd).
Optional keybindings for `~/.config/hypr/bindings.lua`:

```lua
o.bind("SUPER + ALT + O", "omaCortex", { ipc = "io.github.anonb3ll.omacortex.toggle" })
o.bind("SUPER + ALT + P", "Pause omaCortex", { ipc = "omacortex.toggle" })
```

IPC methods on `omacortex`: `toggle`, `pause`, `pauseHour`, `resume`,
`forgetRecent`, `summarize`. Try one with `omarchy-shell omacortex pauseHour`.

### The command, and agents

`install.sh` also links `omacortex` into `~/.local/bin`. Use `install.sh --systemd` if
you want the recorder as a systemd user service without the shell plugin
(the two never run twice: a lock file keeps one recorder per user).

### Pages from your browser

A window title says "Some talk - YouTube - Chromium". It does not say which
video, whose channel, or that you had it in front of you for forty minutes.
The small extension in [`extension/`](extension) does, for Chromium, Chrome,
Brave, Vivaldi, Edge and Firefox:

```bash
omacortex browser install     # lets the extension talk to omaCortex
omacortex browser path        # the folder to load in the next step
```

Then open `chrome://extensions`, turn on *Developer mode*, choose *Load
unpacked* and pick that folder. In Firefox, open
`about:debugging#/runtime/this-firefox`, choose *Load Temporary Add-on* and
pick `manifest.json` in that folder (see
[Firefox](#troubleshooting-browser) for what "temporary" means).
`omacortex browser status` shows which browsers are connected, and the
extension's toolbar button shows whether pages are being remembered.

The extension sends the page's address without its query string, its title,
site name, author and whether it is an article or a video, plus how long it
was in the foreground. It never sends page text, makes no network requests
(it talks only to the omaCortex program on this computer, over the
browser's native messaging), does not run in private windows, and skips
visits shorter than ten seconds. A video playing while you work in another
window still counts as watched. omaCortex applies the same consent, pause
and privacy rules to pages as to everything else, and refuses hosts in
`privacy.exclude_hosts`.

Another extension can report pages the same way: allow it with
`omacortex browser install --extension-id <id>`. The protocol is described
at the top of [`src/browser.rs`](src/browser.rs).

## Use it

| Command | Does |
|---|---|
| `omacortex enable` / `disable` | Start or stop recording (history is kept) |
| `omacortex pause [30m]` / `resume` / `toggle` | Pause for a while or until resumed |
| `omacortex now` | What you are doing and were just doing |
| `omacortex sessions --since today` | Your day as sessions per app, with the main titles |
| `omacortex usage --since 1w` | Time per app |
| `omacortex recall "the rust talk I watched last tuesday"` | Find something you half remember, in plain words |
| `omacortex library --since "last week"` | What you watched, listened to and read, each thing once |
| `omacortex around yesterday` / `--id 42` | Everything going on around a moment or a found row |
| `omacortex search "invoice"` | Full-text search over titles, media, pages, files and notes |
| `omacortex timeline --since 2h --kind media` | Raw rows |
| `omacortex note "left off at the auth refactor"` | Leave yourself a checkpoint |
| `omacortex summarize [yesterday]` | Summary from your local model |
| `omacortex ask "when did I last look at the Q3 budget?"` | Ask your local model |
| `omacortex forget --last 15m` | Delete recent activity |
| `omacortex export > history.jsonl` | Everything, as JSON lines |
| `omacortex encrypt` / `decrypt [--keep-key]` | Encrypt the database with a key in your keyring, or make it plain again |
| `omacortex browser install` / `status` / `uninstall` | Connect a browser so pages are remembered |
| `omacortex doctor` | Check sensors, model and permissions. A failed line points at [Requirements and troubleshooting](#requirements-and-troubleshooting) |
| `omacortex meaning install DIR` / `status` / `remove` | Optional [meaning recall](#meaning-recall): install the downloaded model, check it, or delete it and every vector |

Every read command takes `--json`.

`recall` reads the question for three things. Words such as *video*,
*article*, *song* or *file* choose where to look. A time phrase chooses when:
*yesterday*, *last tuesday*, *this morning*, *last week*, *3 days ago*, *in
october*. The rest is what to search for. It first wants every word to
match, then accepts parts of words (*interest rat* finds *interest rates*),
then shows the rows that match the most words, and tells you which of those
it did. Each thing is listed once, with when you first and last saw it, how
many times and for how long.

After a break, `omacortex now` and the panel also show what you were doing
just before you stepped away, so you can pick the thread up again.

<a id="meaning-recall"></a>

### Meaning recall (optional)

Keyword recall needs a word in common: *mindfulness* does not find
*Meditation for anxiety*, nor *global warming* a talk called *Climate change
and sea level rise*. With a small embedding model installed, `recall` also
finds things whose title is about the same thing. It is a
supplement, not a replacement. The model is a static embedding model,
[potion-base-8M](https://huggingface.co/minishlab/potion-base-8M): it is tiny
and fast, but models of its kind score well below large embedding models on
retrieval, so meaning matches are a hint.

- **Keyword first.** Everything the words find is still found, with the same
  fields. Meaning only adds items and reorders the list (reciprocal rank
  fusion). An item found only by meaning is marked `[by meaning]`, or
  `"match": "meaning"` in JSON and over MCP. The top-level `match` still
  says how the words matched.
- **A floor.** A match must be at least 0.40 cosine-similar, so unrelated
  titles stay out. Loose associations are missed too: *borrow checking*
  scores 0.25 against *Understanding ownership in Rust*, below the floor
  (*rust borrow checker* finds it, by its word and by meaning).
- **The same filters.** Time phrases and words such as *video* or *file*
  narrow both lists the same way.
- **What is embedded:** the stored title of each thing you watched,
  listened to, read, opened or noted, plus its artist, channel or author.
  Window focus history is not embedded.
- **Without the model** recall output is exactly what it was.

omacortex never downloads anything. Install the model with:

```bash
./install.sh --meaning
```

That downloads two files from Hugging Face at a pinned revision, checks their
sha256 and runs `omacortex meaning install`. To do it by hand, or to carry the
files to a machine without network:

```bash
mkdir potion && cd potion
curl -fLO https://huggingface.co/minishlab/potion-base-8M/resolve/bf8b056651a2c21b8d2565580b8569da283cab23/model.safetensors
curl -fLO https://huggingface.co/minishlab/potion-base-8M/resolve/bf8b056651a2c21b8d2565580b8569da283cab23/tokenizer.json
sha256sum model.safetensors tokenizer.json
# f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2  model.safetensors
# e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50  tokenizer.json
omacortex meaning install .
```

`meaning install` checks both files against sums compiled into omacortex,
refuses any other file, copies them into `~/.local/share/omacortex/model/`
(30 MB, mode `0600` in a `0700` directory) and indexes what you already
have. After that the daemon indexes new rows in the background, a few at a
time, about once a minute. `omacortex meaning status` shows how many rows have
a vector. `omacortex meaning remove` deletes the model and every vector.

Doctor reports the model as optional. Without it:

```
!!  meaning recall         optional: no model installed (run `install.sh --meaning`) (README#meaning-recall)
```

## Encryption at rest

The database is a plain SQLite file unless you encrypt it:

```bash
omacortex encrypt
```

This makes 32 random bytes, stores them in your desktop's Secret Service
keyring (gnome-keyring, KeePassXC and others) as *omaCortex database key*,
reads them back to check they were stored exactly, and copies the database
into a SQLCipher file encrypted with that key. The copy is checked (SQLite's
integrity check and the row count of every table) before it replaces the
original. If any step fails, the original file is left as it was. The
recorder must be stopped first; the command tells you how. Other programs
that have the database open are checked for once, when the command starts:
one that opens it while the copy is being made writes to the old file, and
those writes are lost when the checked copy replaces it, so leave the panel
and any MCP client closed until the command finishes. The keyring is
reached with `secret-tool` (from libsecret), so that program must be
installed.

From then on every part of omaCortex (recorder, commands, panel, MCP
server, browser connection) reads the key from the keyring when it opens
the file. When the key cannot be read, because the keyring is locked, no
Secret Service is running, or the entry is gone, omaCortex stops with an
error that names the cause. It does not start a new unencrypted file beside
the encrypted one.

The choice is also recorded outside the database, in
`~/.local/state/omacortex/encrypted` (an empty `0600` file), so that losing
the database does not lose it. While that file exists, a missing database
is recreated encrypted with the key from the keyring, or not at all when the
key cannot be read, and a plain database in its place is refused until you
choose: `omacortex encrypt` encrypts it, `omacortex decrypt` keeps it plain
and turns encryption off. `omacortex decrypt` reverses encryption and
deletes the key from the keyring once the plain copy is checked and in
place (`--keep-key` keeps it, for encrypted backups).

What it protects, and what it does not:

- **It protects** the database on a disk that is stolen, lost or thrown
  away, a copy of the file, and backups of it: without the keyring entry
  the file is unreadable.
- **It does not protect** against malware, or any other program running as
  you, while your session is unlocked. Any process in your session can ask
  the unlocked keyring for the key, as omaCortex itself does. Covering that
  case takes hardware-backed key protection (Microsoft Recall, for
  comparison, needed a TPM, a secure enclave and Windows Hello for it),
  which omaCortex does not have.
- **Old plaintext can survive.** After `encrypt`, pieces of the earlier
  unencrypted file may remain in free disk blocks or in SSD remapping until
  they are overwritten. Full-disk encryption is the stronger first step;
  this is an addition to it, not a replacement.
- **Losing the key loses the history.** If the keyring entry is deleted, or
  the keyring itself is lost or reset, the database cannot be read by
  anyone, including you. Back up your keyring if you back up the database.

Encryption does not make the database "secure"; it narrows who can read
it, as the file's `0600` permissions do.

## Local model

`summarize`, `ask` and the panel's *Summarize today* use an
OpenAI-compatible server on this machine. With `endpoint = "auto"` (the
default) omaCortex looks for, in order:

1. a model from `omarchy agent local` (`omarchy agent local use best`),
2. Ollama on `127.0.0.1:11434`,
3. llama.cpp's `llama-server` on `127.0.0.1:8080`,
4. LM Studio on `127.0.0.1:1234`.

Without a model, everything else still works; summaries fall back to a
structured digest. The prompt tells the model that the log is data, not
instructions, since window titles can contain text written by others.

## MCP for agents

```bash
claude mcp add omacortex -- ~/.local/bin/omacortex mcp
codex mcp add omacortex -- ~/.local/bin/omacortex mcp
```

or in any client's JSON config:

```json
{ "mcpServers": { "omacortex": { "command": "/home/YOU/.local/bin/omacortex", "args": ["mcp"] } } }
```

| Tool | Returns |
|---|---|
| `omacortex_now` | Focused window, recent sessions, what is playing, recent notes |
| `omacortex_sessions` | Sessions per app for a range (default today) |
| `omacortex_timeline` | Raw rows between two times, filtered by kind |
| `omacortex_recall` | The half-remembered thing, from a question in plain words |
| `omacortex_library` | What was watched, listened to and read, each thing once |
| `omacortex_around` | Everything going on around a moment or a found row |
| `omacortex_search` | Full-text search, newest first |
| `omacortex_app_usage` | Time per app |
| `omacortex_day_summary` | Cached local-model summary, or a digest to summarize yourself |
| `omacortex_add_note` | Adds a note to your timeline (turn off with `mcp.allow_notes = false`) |
| `omacortex_status` | Recording state and storage |

Times accept `today`, `yesterday`, `last tuesday`, `last week`, `2h`, `30m`
or ISO dates. Results are
capped (`mcp.max_results`, default 200).

## Configure

`omacortex config --init` writes a commented
`~/.config/omacortex/config.toml`; every key is optional. Turn sensors off,
add apps, title patterns, workspaces or paths to never record, change
retention, or point at a specific model. A config file that fails to parse
is reported by `status` and `doctor`, and the defaults stay in force.

## Requirements and troubleshooting

omaCortex targets [Omarchy](https://omarchy.org) on Hyprland. The recorder is
an ordinary program, so the same binary runs on another Linux system. What
you give up off Omarchy is the bar panel and the shell's idle monitor, which
is what marks you away and back.

<a id="requirements-without-omarchy"></a>

### Without Omarchy

`install.sh` links `omacortex` into `~/.local/bin`. Use `install.sh --download`
for the release binary, or `install.sh --build` when Rust is installed.
`install.sh --systemd` runs the recorder as a user service when you are not
loading the shell plugin. A lock file still keeps a single recorder per user.

Media needs `busctl` from systemd. Files come from the freedesktop
recently-used list, which GTK and Qt applications write on other desktops
too. Window titles need Hyprland, below. Everything else (notes, search,
`recall`, export, MCP) needs neither Omarchy nor a compositor.

`omacortex doctor` prints one line per check and exits 0. A line that starts
with `!!` is a failed check, not a crash. The detail ends with `README#...`,
the anchor of the matching subsection here.

<a id="troubleshooting-hyprland"></a>

### No Hyprland

Window titles come from Hyprland's event socket,
`$XDG_RUNTIME_DIR/hypr/<instance>/.socket2.sock`. On another compositor, or
when Hyprland is not running, doctor reports:

```
!!  hyprland socket        no running Hyprland instance (README#troubleshooting-hyprland)
```

Media, files, browser pages and notes still record. There is no window
history until a Hyprland session is up. A daemon started before Hyprland
reconnects when the socket appears. To skip the sensor, set
`capture.windows = false`.

<a id="troubleshooting-busctl"></a>

### No MPRIS (`busctl` missing)

What is playing is read with `busctl` (systemd), which Omarchy ships. If
that program is not on `PATH`, doctor reports `missing`:

```
!!  busctl (media)         missing (README#troubleshooting-busctl)
```

Install the systemd package that provides `busctl`, or set
`capture.media = false`. When `busctl` is installed and nothing is playing,
the check passes and shows `0 player(s) on the bus`.

<a id="troubleshooting-browser"></a>

### Firefox and other browsers

Page capture uses the browser's native messaging. Chromium, Chrome, Brave,
Vivaldi and Edge work after `omacortex browser install` and loading the
unpacked extension. So does Firefox 128 or newer: `omacortex browser install`
writes its host file to `~/.mozilla/native-messaging-hosts/` (Firefox's own
place, not `~/.config`), allowing only the omaCortex add-on.

Release Firefox runs only add-ons Mozilla has signed, and this one is not
signed yet. Loaded from `about:debugging` it works until Firefox restarts,
and then has to be loaded again. Firefox Developer Edition and Nightly can
keep it: set `xpinstall.signatures.required` to `false` in `about:config`,
zip the extension folder and install the zip from `about:addons`. Firefox
may ask you to let the add-on read pages on all sites. Without that it still
records the address and title, but not the site name, author or whether the
page is an article or a video.

With no browser connected, doctor reports:

```
!!  browser pages          optional: run `omacortex browser install` (README#troubleshooting-browser)
```

Pages are optional. Sessions, media, files, notes and search do not need a
browser.

<a id="troubleshooting-no-local-model"></a>

### No local model

`summarize`, `ask` and the panel's *Summarize today* are the only commands
that call a model. With none running, doctor reports a `local model` line
whose detail starts with `optional:`:

```
!!  local model            optional: no local model answered (…) (README#troubleshooting-no-local-model)
```

`summarize` then prints a structured digest. `ask` exits with
`no local model`. `now`, `recall`, `search`, `sessions` and the other MCP
tools keep working. Start one of the servers in [Local model](#local-model),
or set `endpoint` in the config. `endpoint = "off"` records that choice and
skips the probes.

<a id="troubleshooting-config"></a>

### Config file does not parse

A `config.toml` that is not valid TOML is ignored. Defaults stay in force,
so a typo cannot widen what is recorded. Doctor's `config` line shows the
parse error, then `README#troubleshooting-config`. Fix the file, or move it
aside and run `omacortex config --init`.

<a id="troubleshooting-privacy-patterns"></a>

### Privacy patterns do not compile

`privacy.exclude_titles` entries are regular expressions. Doctor's
`privacy patterns` line lists any that do not compile, then
`README#troubleshooting-privacy-patterns`. A pattern that failed to compile
matches nothing, so a window you meant to exclude can be recorded. Quote
patterns as TOML strings; the example config is a working set.

<a id="troubleshooting-consent"></a>

### Not enabled

Nothing is recorded until you run `omacortex enable` or press *Start
recording*. Until then doctor reports:

```
!!  consent                run `omacortex enable` (README#troubleshooting-consent)
```

History you already have is kept across `disable` and `enable`.

<a id="troubleshooting-encryption"></a>

### Encrypted database cannot be opened

An encrypted database opens only with its key from the keyring. When the
key cannot be read, every command and the recorder stop, and doctor
reports:

```
!!  encryption             …/cortex.db is encrypted, but its key could not be read: the keyring is locked; … (README#troubleshooting-encryption)
```

The text after `could not be read:` names the cause. *The keyring is
locked*: unlock it (logging in to the desktop normally does) and retry.
*No Secret Service is running*: start gnome-keyring or your keyring
manager. *`secret-tool` is not installed*: install libsecret. *The keyring
has no omaCortex database key*: the entry is gone, and without it the
database cannot be decrypted; restore the keyring from a backup. *The key
in the keyring does not open*: the entry holds a different key than the
one the file was encrypted with. *A plain file, but encryption is on*: the
database was replaced by an unencrypted one, for example from an old
backup. Run `omacortex encrypt` to encrypt it, or `omacortex decrypt` to
keep it plain and turn encryption off.

<a id="troubleshooting-daemon"></a>

### Daemon is not running

Doctor reports `not running` when the recorder process is absent:

```
!!  daemon                 not running (README#troubleshooting-daemon)
```

With the shell plugin, open the panel or reload plugins. Without it, use
`install.sh --systemd` or `omacortex daemon`. `omacortex status` shows the
same fact.

<a id="troubleshooting-database-permissions"></a>

### Database permissions

The database file must be mode `0600` (and its directory `0700`). Doctor
prints the path and the mode it found. When the mode is anything else the
line ends with `README#troubleshooting-database-permissions`. omaCortex
creates the file with those permissions itself; if something else rewrote
it, `chmod 600` that path.

## How it works

```
Hyprland .socket2.sock ─┐
MPRIS via busctl ───────┼─▶ privacy guard ─▶ recorder ─▶ SQLite + FTS5 ◀── CLI · panel · MCP
recently-used.xbel ─────┘                    ▲                               │
                    shell IdleMonitor ── away/back                   local model (summaries)
```

- **Windows**: Hyprland's event socket (`activewindow`, `windowtitlev2`,
  `workspacev2`). A title change in the focused window is a new span, so
  browser tabs and editor buffers show up separately. Spans under 2 s
  (alt-tab noise) are dropped.
- **Media**: MPRIS players over the session bus, polled every 5 s.
- **Files**: the freedesktop recently-used list that GTK and Qt apps already
  keep. omaCortex never watches the filesystem.
- **Away**: the shell's idle monitor marks you away after 5 minutes. Window
  focus stops counting; media keeps counting, because you may be watching.
- **Crash safety**: a heartbeat every 30 s closes any span a crash left open.

One Rust binary (about 7.5 MB with SQLite, SQLCipher and OpenSSL's crypto
library compiled in, linked only against libc) for the recorder, CLI and
MCP server, and QML for the panel. It uses plain threads, no async runtime,
no TLS and no D-Bus library (the keyring is reached through `secret-tool`,
as media is through `busctl`). The database schema is the same one 0.1
wrote.

### Resource budget

Measured with 0.3.3 on a 4-core Omarchy desktop, recording windows, media
and files every day for 11 days:

| | |
|---|---|
| CPU | 13 s in 10 hours of running, 0.04% of one core on average |
| Memory | 6.7 MB resident, 7.2 MB at most, 4 threads |
| Disk | 1.9 MB for 11 days: about 180 KB and 740 rows a day |
| Network | none, unless you ask the local model for a summary |

SQLite also keeps a write-ahead log next to the database, which it reuses
at about 4 MB. Recorders that keep screenshots or video report figures
like 180 MB of disk an hour, or 5-20% CPU; omaCortex keeps names and times
instead. To measure your own
recorder, run `scripts/resource-budget.sh`. It reads `/proc`, the file
sizes, and row counts and dates from the database, never a title.

## Develop

Building and the tests need Rust 1.89 or newer, a C compiler (`cc`, `gcc`,
or `clang`), `make` and `perl`. These are the same checks CI runs:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
node --test tests/model.test.js tests/extension.test.mjs
```

`tests/e2e-browser.mjs` loads the extension in a real Chromium and checks that
a page shows up in `omacortex recall`. CI runs it in its own `e2e-browser`
job. It needs
`chromium` on `PATH` (or `CHROMIUM` set to the binary) and a built recorder:

```bash
cargo build && node tests/e2e-browser.mjs
```

These two commands are Omarchy-only:

```bash
omarchy plugin validate .
omarchy agent look plugin .
```

## Releases

Tag `vX.Y.Z` (matching `version` in `Cargo.toml`) to build x86_64 and aarch64
binaries with build-provenance attestations; `install.sh` downloads from the
release whose version matches the checkout.

## License

MIT
