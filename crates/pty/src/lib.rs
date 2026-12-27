// SPDX-License-Identifier: AGPL-3.0-or-later

//! PTY lifecycle for aspi-k.
//!
//! This crate owns exactly one responsibility: a child process attached to a
//! pseudo-terminal, and the four things you can do to it — write bytes, read bytes,
//! resize the window, and reap it. It knows nothing about VT emulation and nothing
//! about GPUI (see `ARCHITECTURE.md` §3 rule R1, and decisions D3 and D6).
//!
//! ```text
//! Pty::spawn ──► take_reader() ──► reader thread ──► bytes to the emulator
//!            └─► write(bytes)  ◄── keystrokes from the UI
//!            └─► resize(cols, rows)
//!            └─► try_wait() → exit status
//! ```
//!
//! # Ordering trap
//!
//! The slave side of the pty **must** be dropped after spawning, or the reader never
//! sees EOF: the slave fd being open is what keeps the master readable. `Pty::spawn`
//! does this for you — do not "fix" it.
//!
//! # Threading
//!
//! The reader is a blocking `Read`. Call [`Pty::take_reader`] once, hand it to
//! [`spawn_reader`], and consume the resulting `Receiver` from whatever thread drives
//! the terminal grid. `Pty` itself is `Send` but not `Sync`; keep it on one thread.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};

/// Default terminal width in cells, matching every terminal since the VT100.
pub const DEFAULT_COLS: u16 = 80;
/// Default terminal height in rows.
pub const DEFAULT_ROWS: u16 = 24;

/// Bytes requested per `read()` on the master side. 64 KiB is large enough to
/// amortise syscalls on `cat bigfile` without making a single chunk expensive to
/// hand to the emulator.
pub const READ_CHUNK: usize = 64 * 1024;

/// How to spawn the child process.
#[derive(Debug, Clone)]
pub struct PtyConfig {
    /// Absolute path or a name resolved via `PATH`, e.g. `/bin/zsh`.
    pub program: String,
    /// Arguments passed to `program`, *not* including argv[0].
    pub args: Vec<String>,
    /// Working directory. `None` inherits the parent's.
    pub cwd: Option<PathBuf>,
    /// Extra environment variables, applied on top of the inherited environment.
    pub env: BTreeMap<String, String>,
    /// Initial terminal width in cells.
    pub cols: u16,
    /// Initial terminal height in rows.
    pub rows: u16,
}

impl PtyConfig {
    /// A config for `program` at 80×24, with `TERM=xterm-256color` and
    /// `COLORTERM=truecolor` already set.
    pub fn new(program: impl Into<String>) -> Self {
        let mut env = BTreeMap::new();
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env,
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
        }
    }

    /// Set the terminal size in cells.
    #[must_use]
    pub fn with_size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols;
        self.rows = rows;
        self
    }

    /// Set the working directory.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Append one argument.
    #[must_use]
    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Set one environment variable.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Reuse the current process's cwd.
    #[must_use]
    pub fn with_inherited_cwd(mut self) -> Self {
        self.cwd = std::env::current_dir().ok();
        self
    }

    /// The child's arguments without argv[0], for logging.
    #[must_use]
    pub fn command_line(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }
}

/// How a child process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    /// Exit code, `0` for success. For signal deaths this is the synthesised code.
    pub code: u32,
    /// Name of the signal that killed the child, if it was killed by one.
    pub signal: Option<String>,
}

impl Exit {
    /// True when the process exited normally with code `0`.
    #[must_use]
    pub fn success(&self) -> bool {
        self.signal.is_none() && self.code == 0
    }
}

impl From<ExitStatus> for Exit {
    fn from(status: ExitStatus) -> Self {
        Self {
            code: status.exit_code(),
            signal: status.signal().map(ToOwned::to_owned),
        }
    }
}

/// A child process attached to a pseudo-terminal.
///
/// Dropping this does **not** kill the child; call [`Pty::kill`] explicitly if that
/// is what you want. A terminal emulator usually wants the child to survive a window
/// close only when the user asked for it, so the choice is left to the caller.
pub struct Pty {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    program: String,
    reader_taken: bool,
}

impl std::fmt::Debug for Pty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pty")
            .field("program", &self.program)
            .field("pid", &self.child.process_id())
            .field("reader_taken", &self.reader_taken)
            .finish_non_exhaustive()
    }
}

impl Pty {
    /// Spawn `cfg.program` on a fresh pty.
    ///
    /// # Errors
    ///
    /// Fails if the pty cannot be allocated, the program does not exist, or the
    /// master handles cannot be taken.
    pub fn spawn(cfg: &PtyConfig) -> Result<Self> {
        anyhow::ensure!(
            cfg.cols > 0 && cfg.rows > 0,
            "terminal size must be non-zero"
        );

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: cfg.rows,
                cols: cfg.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .with_context(|| format!("openpty failed for {}", cfg.program))?;

        let mut cmd = CommandBuilder::new(&cfg.program);
        cmd.args(&cfg.args);
        for (key, value) in &cfg.env {
            cmd.env(key, value);
        }
        if let Some(cwd) = &cfg.cwd {
            cmd.cwd(cwd);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to spawn {}", cfg.command_line()))?;

        // Required: an open slave keeps the master readable forever, so the reader
        // thread would never see EOF when the child exits. See the module docs.
        drop(pair.slave);

        let writer = pair
            .master
            .take_writer()
            .context("failed to take pty writer")?;

        Ok(Self {
            master: pair.master,
            writer,
            child,
            program: cfg.program.clone(),
            reader_taken: false,
        })
    }

    /// Take the blocking reader for the master side. Callable once.
    ///
    /// # Errors
    ///
    /// Fails if the reader was already taken or the pty cannot clone its handle.
    pub fn take_reader(&mut self) -> Result<Box<dyn Read + Send>> {
        anyhow::ensure!(!self.reader_taken, "pty reader already taken");
        let reader = self
            .master
            .try_clone_reader()
            .context("failed to clone pty reader")?;
        self.reader_taken = true;
        Ok(reader)
    }

    /// Take the reader and start a thread pumping it into a channel.
    ///
    /// The thread exits and the channel closes when the child closes the pty (i.e.
    /// on exit).
    ///
    /// # Errors
    ///
    /// Same as [`Pty::take_reader`].
    pub fn spawn_reader(&mut self) -> Result<Receiver<Vec<u8>>> {
        let reader = self.take_reader()?;
        Ok(spawn_reader(reader))
    }

    /// Like [`Pty::spawn_reader`], but calls `wake` whenever bytes are queued or
    /// the reader reaches EOF. The UI can use this to sleep until output arrives
    /// instead of polling a timer at full idle cadence.
    ///
    /// # Errors
    ///
    /// Same as [`Pty::take_reader`].
    pub fn spawn_reader_with_wake(
        &mut self,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Receiver<Vec<u8>>> {
        let reader = self.take_reader()?;
        Ok(spawn_reader_with_wake(reader, wake))
    }

    /// Write bytes to the child, unbuffered. Used for keystrokes and paste.
    ///
    /// # Errors
    ///
    /// Propagates `EIO`/`EPIPE` from the pty — a closed child is expected, and
    /// callers should treat the error as "the session is over".
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }

    /// Resize the pty in cells. Safe to call on every window resize; it is cheap.
    ///
    /// # Errors
    ///
    /// Fails if the kernel rejects `TIOCSWINSZ`.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        if cols == 0 || rows == 0 {
            return Ok(()); // minimised window; ignore rather than wedge the shell
        }
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("pty resize failed")
    }

    /// Non-blocking reap. `Ok(None)` means the child is still running.
    ///
    /// # Errors
    ///
    /// Fails if the process table cannot be queried.
    pub fn try_wait(&mut self) -> Result<Option<Exit>> {
        Ok(self
            .child
            .try_wait()
            .context("failed to poll child")?
            .map(Exit::from))
    }

    /// Block until the child exits. Intended for tests and for `--wait` style runs;
    /// never call this on the UI thread.
    ///
    /// # Errors
    ///
    /// Fails if the process cannot be reaped.
    pub fn wait(&mut self) -> Result<Exit> {
        Ok(self.child.wait().context("failed to wait on child")?.into())
    }

    /// Send `SIGKILL` (Unix) / terminate (Windows) to the child.
    ///
    /// # Errors
    ///
    /// Fails if the signal cannot be delivered.
    pub fn kill(&mut self) -> Result<()> {
        self.child
            .kill()
            .with_context(|| format!("failed to kill {}", self.program))
    }

    /// OS process id, if the platform exposes one.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// The program that was spawned.
    #[must_use]
    pub fn program(&self) -> &str {
        &self.program
    }
}

/// Pump a blocking reader into a channel of chunks.
///
/// Runs until EOF or a read error; both end the thread and drop the sender, which
/// closes the channel. Errors are converted to `None` on the receiving side: the
/// caller learns "the session ended" from the channel closing, which is all a
/// terminal needs.
pub fn spawn_reader(reader: Box<dyn Read + Send>) -> Receiver<Vec<u8>> {
    spawn_reader_with_wake(reader, || {})
}

/// Pump a blocking reader into a channel and invoke `wake` on each queued chunk
/// (and once at EOF). See [`Pty::spawn_reader_with_wake`].
pub fn spawn_reader_with_wake(
    mut reader: Box<dyn Read + Send>,
    wake: impl Fn() + Send + 'static,
) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("aspi-pty-reader".into())
        .spawn(move || pump(&mut reader, &tx, &wake))
        // A failed thread spawn is unrecoverable for a terminal, but it must not
        // panic in a library. Dropping `tx` closes the channel and the UI shows a
        // dead session instead of crashing.
        .ok();
    rx
}

fn pump(reader: &mut Box<dyn Read + Send>, tx: &Sender<Vec<u8>>, wake: &(dyn Fn() + Send)) {
    let mut buf = vec![0_u8; READ_CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break, // EOF: child closed the pty
            Ok(n) => {
                if tx.send(buf[..n].to_vec()).is_err() {
                    break; // receiver dropped: nobody cares any more
                }
                wake();
            }
            Err(kind) if kind.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    // Ensure a waiter learns that the channel closed (process exited).
    wake();
}

/// Shells installed on this machine, most specific first, deduplicated.
///
/// Reads `/etc/shells` (the system's own list of valid login shells) and adds the
/// `$SHELL` we were started with, plus the common paths worth checking when
/// `/etc/shells` is missing or minimal. Used to populate a profile picker and to
/// resolve `default_shell()`.
#[must_use]
pub fn available_shells() -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();

    #[cfg(not(windows))]
    if let Ok(contents) = std::fs::read_to_string("/etc/shells") {
        for line in contents.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            push_shell(&mut found, PathBuf::from(line));
        }
    }

    if let Ok(shell) = std::env::var("SHELL") {
        push_shell(&mut found, PathBuf::from(shell));
    }

    #[cfg(windows)]
    for candidate in windows_shell_candidates() {
        push_shell(&mut found, candidate);
    }

    #[cfg(not(windows))]
    for candidate in [
        "/bin/bash",
        "/usr/bin/bash",
        "/bin/zsh",
        "/usr/bin/zsh",
        "/usr/bin/fish",
        "/bin/sh",
    ] {
        push_shell(&mut found, PathBuf::from(candidate));
    }

    found
}

#[cfg(windows)]
fn resolve_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(windows)]
fn windows_shell_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut add = |path: PathBuf| {
        let duplicate = candidates.iter().any(|existing: &PathBuf| {
            existing == &path
                || existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
        });
        if !duplicate {
            candidates.push(path);
        }
    };
    if let Some(path) = resolve_in_path("pwsh.exe") {
        add(path);
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
        add(PathBuf::from(program_files)
            .join("PowerShell")
            .join("7")
            .join("pwsh.exe"));
    }
    if let Some(path) = resolve_in_path("powershell.exe") {
        add(path);
    }
    if let Some(system_root) = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()) {
        add(PathBuf::from(&system_root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe"));
        add(PathBuf::from(&system_root).join("System32").join("cmd.exe"));
    }
    if let Some(comspec) = std::env::var_os("COMSPEC").filter(|v| !v.is_empty()) {
        add(PathBuf::from(comspec));
    }
    if let Some(path) = resolve_in_path("cmd.exe") {
        add(path);
    }
    if let Some(path) = resolve_in_path("bash.exe") {
        add(path);
    }
    candidates
}

fn push_shell(found: &mut Vec<PathBuf>, path: PathBuf) {
    if !is_executable(&path) {
        return;
    }
    let duplicate = found.iter().any(|existing| {
        existing == &path
            || (cfg!(windows)
                && existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy()))
    });
    if !duplicate {
        found.push(path);
    }
}

/// Short display name for a shell path: `/usr/bin/fish` -> `fish`.
#[must_use]
pub fn shell_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Resolve a shell for `spawn` on this platform, honouring `$SHELL` first.
///
/// Profile support (roadmap P0) replaces this with real shell discovery; this is
/// deliberately dumb until then.
#[must_use]
pub fn default_shell() -> PathBuf {
    #[cfg(windows)]
    {
        // Prefer PowerShell (7 then Windows PowerShell) for richer shell
        // integration, falling back to cmd.exe via COMSPEC.
        if let Ok(shell) = std::env::var("SHELL") {
            let path = PathBuf::from(&shell);
            if is_executable(&path) {
                return path;
            }
        }
        if let Some(path) = resolve_in_path("pwsh.exe") {
            return path;
        }
        if let Some(program_files) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
            let path = PathBuf::from(program_files)
                .join("PowerShell")
                .join("7")
                .join("pwsh.exe");
            if is_executable(&path) {
                return path;
            }
        }
        if let Some(path) = resolve_in_path("powershell.exe") {
            return path;
        }
        if let Some(system_root) = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()) {
            let path = PathBuf::from(&system_root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            if is_executable(&path) {
                return path;
            }
        }
        if let Ok(shell) = std::env::var("COMSPEC")
            && !shell.trim().is_empty()
        {
            let path = PathBuf::from(shell);
            if path.is_absolute() {
                return path;
            }
        }
        if let Some(path) = resolve_in_path("cmd.exe") {
            return path;
        }
        if let Some(system_root) = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()) {
            return PathBuf::from(system_root).join("System32").join("cmd.exe");
        }
        PathBuf::from("cmd.exe")
    }
    #[cfg(not(windows))]
    {
        if let Ok(shell) = std::env::var("SHELL") {
            let path = PathBuf::from(&shell);
            if is_executable(&path) {
                return path;
            }
        }
        let user = std::env::var("USER").unwrap_or_default();
        let candidates = [
            PathBuf::from("/bin/bash"),
            PathBuf::from("/usr/bin/bash"),
            PathBuf::from("/bin/sh"),
            PathBuf::from("/usr/bin/sh"),
        ];
        let _ = &user;
        candidates
            .into_iter()
            .find(|p| is_executable(p))
            .unwrap_or_else(|| PathBuf::from("/bin/sh"))
    }
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::time::{Duration, Instant};

    /// Pump `rx` until `needle` appears in the accumulated output, or the channel
    /// closes, or `timeout` elapses.
    #[cfg(unix)]
    fn drain_until(
        rx: Receiver<Vec<u8>>,
        timeout: Duration,
        needle: &str,
        limit: usize,
    ) -> (Vec<u8>, Duration) {
        let start = Instant::now();
        let deadline = start + timeout;
        let mut out = Vec::new();
        while out.len() < limit {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining) {
                Ok(chunk) => {
                    out.extend_from_slice(&chunk);
                    if String::from_utf8_lossy(&out).contains(needle) {
                        break;
                    }
                }
                Err(_) => break, // closed (child exited) or timed out
            }
        }
        (out, start.elapsed())
    }

    #[cfg(unix)]
    #[test]
    fn spawns_shell_and_returns_output() {
        let cfg = PtyConfig::new("/bin/sh")
            .with_arg("-c")
            .with_arg("printf 'hello-pty'");
        let mut pty = Pty::spawn(&cfg).expect("spawn");
        let rx = pty.spawn_reader().expect("reader");
        let (out, _) = drain_until(rx, Duration::from_secs(5), "hello-pty", 4096);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("hello-pty"), "got {text:?}");
    }

    #[cfg(unix)]
    #[test]
    fn reader_channel_closes_promptly_on_child_exit() {
        let cfg = PtyConfig::new("/bin/sh").with_arg("-c").with_arg("exit 0");
        let mut pty = Pty::spawn(&cfg).expect("spawn");
        let rx = pty.spawn_reader().expect("reader");
        let (_, elapsed) = drain_until(rx, Duration::from_secs(5), "\u{0}never", 4096);
        assert!(
            elapsed < Duration::from_secs(3),
            "channel did not close on child exit ({elapsed:?}) — the slave fd is \
             probably still open somewhere"
        );
        let exit = pty.wait().expect("wait");
        assert_eq!(exit.code, 0);
        assert!(exit.success());
        assert!(exit.signal.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn wake_callback_fires_for_output() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let cfg = PtyConfig::new("/bin/sh")
            .with_arg("-c")
            .with_arg("printf 'wake-me'");
        let mut pty = Pty::spawn(&cfg).expect("spawn");
        let fired = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fired);
        let rx = pty
            .spawn_reader_with_wake(move || flag.store(true, Ordering::SeqCst))
            .expect("reader");
        let (_, _) = drain_until(rx, Duration::from_secs(5), "wake-me", 4096);
        // Bytes can be queued just before the reader thread invokes the wake
        // callback; wait briefly for the callback instead of racing it.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !fired.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(fired.load(Ordering::SeqCst));
        pty.wait().expect("wait");
    }

    #[cfg(unix)]
    #[test]
    fn writes_reach_the_child() {
        // `cat` echoes stdin back; write a line and read it from the pty.
        let cfg = PtyConfig::new("/bin/sh").with_arg("-c").with_arg("cat");
        let mut pty = Pty::spawn(&cfg).expect("spawn");
        let rx = pty.spawn_reader().expect("reader");
        pty.write(b"ping\n").expect("write");
        let (out, _) = drain_until(rx, Duration::from_secs(3), "ping", 4096);
        assert!(String::from_utf8_lossy(&out).contains("ping"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_zero_size() {
        let cfg = PtyConfig::new("/bin/sh").with_size(0, 24);
        assert!(Pty::spawn(&cfg).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resize_is_idempotent_and_ignores_zero() {
        let cfg = PtyConfig::new("/bin/sh").with_arg("-c").with_arg("sleep 5");
        let pty = Pty::spawn(&cfg).expect("spawn");
        pty.resize(120, 40).expect("resize");
        pty.resize(0, 0).expect("zero resize is a no-op");
    }

    #[cfg(unix)]
    #[test]
    fn reader_can_only_be_taken_once() {
        let cfg = PtyConfig::new("/bin/sh").with_arg("-c").with_arg("sleep 5");
        let mut pty = Pty::spawn(&cfg).expect("spawn");
        assert!(pty.take_reader().is_ok());
        assert!(pty.take_reader().is_err());
    }

    #[test]
    fn available_shells_are_executable_and_unique() {
        let shells = available_shells();
        assert!(!shells.is_empty(), "at least one shell should be found");
        let mut unique = shells.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(shells.len(), unique.len(), "duplicates in {shells:?}");
        for shell in &shells {
            assert!(is_executable(shell), "{shell:?} is not executable");
        }
    }

    #[test]
    fn shell_name_is_the_basename() {
        assert_eq!(shell_name(Path::new("/usr/bin/fish")), "fish");
        assert_eq!(shell_name(Path::new("/bin/bash")), "bash");
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_discovery_finds_cmd_and_powershell() {
        assert!(default_shell().is_absolute());
        let shells = available_shells();
        assert!(shells.iter().any(|path| {
            shell_name(path).to_ascii_lowercase().ends_with("cmd.exe")
                || shell_name(path).to_ascii_lowercase().contains("powershell")
        }));
    }

    #[test]
    fn config_builder_sets_defaults() {
        let cfg = PtyConfig::new("/bin/sh");
        assert_eq!(cfg.cols, DEFAULT_COLS);
        assert_eq!(cfg.rows, DEFAULT_ROWS);
        assert_eq!(
            cfg.env.get("TERM").map(String::as_str),
            Some("xterm-256color")
        );
        assert_eq!(cfg.command_line(), "/bin/sh");
    }

    #[test]
    fn default_shell_exists() {
        assert!(default_shell().is_absolute());
    }
}
