use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tracing::{info, warn};

/// Upper bound on how long `CreateProcess` may hold the spawning thread.
///
/// WP6 (2026-09-07, v0.4.24): toggling an integration whose staged binary was
/// corrupted left the card on INSTALLING for 58–283 s (until a human
/// dismissed Windows' modal "Unsupported 16-Bit Application" box) or >350 s
/// (Defender scan-on-execute, no dialog), although `toggle_integration`
/// wraps `start()` in a 60 s `tokio::time::timeout`. The spawn is
/// synchronous, so the task that timeout would cancel is parked inside
/// `CreateProcess` and can never be preempted. Keep this well under
/// `TOGGLE_STEP_TIMEOUT` so the toggle's own bound stays meaningful.
pub const SPAWN_TIMEOUT: Duration = Duration::from_secs(30);

/// B15: the error-mode bits FEM asks Windows for, for itself AND for every
/// child that does not opt out.
///
/// `SEM_FAILCRITICALERRORS` (0x0001) stops the loader's "Bad Image" /
/// "cannot find file" hard-error box; `SEM_NOOPENFILEERRORBOX` (0x8000) stops
/// the OpenFile one. A partner whose loader fails must come back as an exit
/// code FEM can show on the card, never as a system-modal dialog on the user's
/// desktop that nothing in FEM can dismiss.
///
/// A plain const so the intent is testable on any platform; whether Windows
/// then genuinely converts a code-integrity refusal into an exit code is a VM
/// question, not a unit-test one.
#[cfg_attr(not(windows), allow(dead_code))]
pub const HARD_ERROR_SUPPRESSION_MODE: u32 = 0x0001 | 0x8000;

#[cfg(windows)]
mod loader_error_mode {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadErrorMode(new_mode: u32, old_mode: *mut u32) -> i32;
        fn SetErrorMode(new_mode: u32) -> u32;
    }
    const SEM_FAILCRITICALERRORS: u32 = 0x0001;
    const SEM_NOOPENFILEERRORBOX: u32 = 0x8000;

    /// B15: set the PROCESS error mode, which children INHERIT.
    ///
    /// `suppress()` below is thread-scoped, so it only covers FEM's own
    /// `CreateProcess` call. The dialog B15 reports —
    /// "titan-edge.exe - Bad Image ... goworkerd.dll ... Error status
    /// 0xc0e90002" — is raised by the CHILD's loader resolving its own static
    /// imports, long after CreateProcess returned success to FEM. A
    /// thread-local override in FEM cannot reach that. The process error mode
    /// can, because the child inherits it unless its creator passes
    /// CREATE_DEFAULT_ERROR_MODE.
    ///
    /// Idempotent and called once at startup.
    pub fn suppress_process_hard_errors() {
        static ONCE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            // SAFETY: plain Win32 call; affects this process and anything it
            // spawns that does not opt out.
            unsafe {
                SetErrorMode(super::HARD_ERROR_SUPPRESSION_MODE);
            }
        });
    }

    /// RAII guard: while alive, the Windows loader reports a bad image to the
    /// caller as an error (`ERROR_BAD_EXE_FORMAT`) instead of raising a modal
    /// hard-error box on this thread. Restores the previous mode on drop.
    pub struct Suppressed(u32);

    pub fn suppress() -> Suppressed {
        let mut old = 0u32;
        // SAFETY: plain Win32 call with a valid out-pointer; affects only this thread.
        unsafe {
            SetThreadErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX, &mut old);
        }
        Suppressed(old)
    }

    impl Drop for Suppressed {
        fn drop(&mut self) {
            // SAFETY: restoring the mode this thread had before `suppress`.
            unsafe {
                SetThreadErrorMode(self.0, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(not(windows))]
mod loader_error_mode {
    pub struct Suppressed;
    pub fn suppress() -> Suppressed {
        Suppressed
    }
    pub fn suppress_process_hard_errors() {}
}

/// B15: suppress the Windows loader's modal hard-error boxes for FEM AND for
/// everything it spawns. Called once from `main`'s setup, before any partner
/// can be started — a loader failure in a partner must come back as an exit
/// code FEM can show on the card, not as a dialog on the user's desktop that
/// nothing dismisses.
pub fn suppress_process_hard_errors() {
    loader_error_mode::suppress_process_hard_errors();
}

#[cfg(test)]
#[path = "error_mode_tests.rs"]
mod error_mode_tests;

/// B23: that write-time scrubbing does not rewrite a partner's own paths,
/// proven end to end through a real spawn. Own file, and a child module of this
/// one so it can reach the private `child` field the same way
/// `bug9_working_dir_tests` does.
#[cfg(test)]
#[path = "partner_log_scrub_tests.rs"]
mod partner_log_scrub_tests;

#[cfg(test)]
#[path = "spawn_error_message_dd_tests.rs"]
mod spawn_error_message_dd_tests;

/// Human-readable form of a failed child start, for the card text. The raw
/// OS code / NTSTATUS (and std's "(os error N)" suffix) never appear: they mean
/// nothing to the user and are not actionable. The original error is logged.
/// Deliberately gives no advice to change security settings.
pub(crate) fn humanize_spawn_error(integration_id: &str, e: &io::Error) -> io::Error {
    warn!(integration = %integration_id, error = %e, "Child process failed to start");
    // 4551 = ERROR_CODE_INTEGRITY_BLOCK-style App Control refusal.
    let reason = if e.raw_os_error() == Some(4551) {
        "was blocked by Windows Application Control (Smart App Control)".to_string()
    } else {
        let why = match e.kind() {
            io::ErrorKind::NotFound => "its file was not found",
            io::ErrorKind::PermissionDenied => "permission was denied",
            io::ErrorKind::OutOfMemory => "the system is out of memory",
            io::ErrorKind::TimedOut => "it took too long",
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => {
                "its file could not be loaded"
            }
            _ => "the system refused to start it",
        };
        format!("could not start ({why})")
    };
    io::Error::new(
        e.kind(),
        format!("{integration_id} {reason}. Fry Edge Miner keeps running its other components."),
    )
}

/// Run `create` (the actual `Command::spawn`) on its own thread with the
/// loader's modal error boxes suppressed, and wait at most `bound` for it.
/// A creation that completes after the caller gave up is killed and logged —
/// never adopted as an untracked child.
///
/// The hand-off is a rendezvous (`sync_channel(0)`): `send` only succeeds
/// while the caller is actually receiving. With a buffered channel a child
/// created in the instant between the caller's timeout and the receiver
/// being dropped would be delivered into a buffer nobody reads, and the
/// process would keep running untracked (`Child` does not kill on drop).
fn spawn_bounded<F>(integration_id: &str, bound: Duration, create: F) -> io::Result<Child>
where
    F: FnOnce() -> io::Result<Child> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<Child>>(0);
    let id = integration_id.to_string();
    std::thread::Builder::new()
        .name(format!("spawn-{id}"))
        .spawn(move || {
            let _quiet = loader_error_mode::suppress();
            let result = create();
            if let Err(std::sync::mpsc::SendError(Ok(mut child))) = tx.send(result) {
                {
                    warn!(
                        integration = %id,
                        pid = child.id(),
                        "Process creation completed after the caller timed out — killing the untracked child"
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        })?;
    match rx.recv_timeout(bound) {
        Ok(result) => result.map_err(|e| humanize_spawn_error(integration_id, &e)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "process creation for {integration_id} did not complete within {}s \
                 (Windows loader dialog or on-access scan holding CreateProcess)",
                bound.as_secs()
            ),
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(format!(
            "process creation thread for {integration_id} ended without a result"
        ))),
    }
}

/// A managed child process with metadata
pub struct ManagedProcess {
    child: Child,
    pub integration_id: String,
    #[allow(dead_code)] // Phase 3: process metadata
    pub started_at: DateTime<Utc>,
    #[allow(dead_code)] // Phase 3: process metadata
    pub log_dir: PathBuf,
    /// B23: the two threads copying the child's stdout/stderr into the log
    /// files, scrubbing each line on the way. They end on their own when the
    /// pipe reaches EOF, which is when the child exits or is killed.
    log_pumps: Vec<std::thread::JoinHandle<()>>,
    /// D1: which start attempt this child belongs to (see `start_failure`).
    attempt: u64,
    /// D1: how long the child had lived the last time it was SEEN running. The
    /// health loop polls every ~30 s, so "now - spawn" at the moment a death is
    /// noticed would misread an instant startup failure as a long run.
    last_alive_for: Duration,
}

/// B23: copy one of the child's pipes into its log file, scrubbing each line.
///
/// The child used to write into the file descriptor directly
/// (`Stdio::from(file)`), so FEM never saw a byte and nothing could be
/// scrubbed at write time. The shipped frynode.exe prints
/// `Node address: <58-char Algorand address>` and `WG public key: <key>` on
/// startup — verified in the Go source AND in the vendored binary's string
/// table — so a wallet address landed raw in the log folder on every start.
///
/// Read byte-wise rather than with `lines()`: a partner that emits one invalid
/// UTF-8 byte must not silently truncate the rest of its log.
fn pump_scrubbed(
    reader: impl std::io::Read + Send + 'static,
    mut file: std::fs::File,
    integration_id: &str,
    stream: &'static str,
) -> Option<std::thread::JoinHandle<()>> {
    let name = format!("log-{integration_id}-{stream}");
    let spawned = std::thread::Builder::new().name(name).spawn(move || {
        use std::io::{BufRead, Write};
        let mut reader = std::io::BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf);
                    let body = text.trim_end_matches('\n').trim_end_matches('\r');
                    // `scrub_partner_line`, NOT `scrub_line`: a partner's output
                    // is full of paths FEM and its own tests read back, and the
                    // folder this file sits in already carries the username in
                    // its own absolute path. See that function's docs for the
                    // full layering argument.
                    let scrubbed = crate::logging::scrubber::scrub_partner_line(body);
                    if writeln!(file, "{scrubbed}").is_err() {
                        break;
                    }
                }
            }
        }
    });
    match spawned {
        Ok(handle) => Some(handle),
        Err(e) => {
            warn!(
                integration = integration_id,
                stream,
                error = %e,
                "Could not start the log scrubber thread — this stream will not be captured"
            );
            None
        }
    }
}

/// BUG 9: the working directory a managed partner runs in.
///
/// Partner binaries create their own state under RELATIVE paths (frynode's
/// `node-identity` is the reported case), so the inherited CWD decides where
/// that state lands. Giving each integration its own directory under the
/// partners root keeps it (a) always writable by a non-elevated user and
/// (b) namespaced, so two partners can never collide on the same relative name.
pub fn working_dir_for(integration_id: &str, partners_base: &Path) -> PathBuf {
    partners_base.join(integration_id)
}

impl ManagedProcess {
    /// Spawn a new child process with stdout/stderr redirected to log files.
    ///
    /// Preserved verbatim as the no-working-directory form so existing callers
    /// and tests keep their exact behaviour; see `spawn_in`.
    ///
    /// clippy(dead_code): this and `spawn_in` are exercised by the tests in
    /// this file; the gate runs on the bin target only and cannot see them.
    #[allow(dead_code)]
    pub fn spawn(
        integration_id: &str,
        command: &str,
        args: &[&str],
        log_dir: &Path,
    ) -> io::Result<Self> {
        Self::spawn_in(integration_id, command, args, log_dir, None)
    }

    /// Spawn with an explicit working directory (BUG 9).
    ///
    /// `cwd == None` reproduces the historic behaviour exactly: the child
    /// inherits FEM's own CWD. `Some(dir)` creates `dir` if needed and runs the
    /// child there.
    #[allow(dead_code)]
    pub fn spawn_in(
        integration_id: &str,
        command: &str,
        args: &[&str],
        log_dir: &Path,
        cwd: Option<&Path>,
    ) -> io::Result<Self> {
        Self::spawn_full(integration_id, command, args, log_dir, cwd, &[])
    }

    /// Spawn with an explicit working directory AND extra environment.
    ///
    /// BUG 6: frynode takes its node identity via `NODE_MNEMONIC`. Secrets go
    /// in the environment, never in `args` — argv is world-readable through
    /// `tasklist`/WMI, and `diiisco.rs` already established `.env(...)` as the
    /// pattern for exactly this value.
    pub fn spawn_full(
        integration_id: &str,
        command: &str,
        args: &[&str],
        log_dir: &Path,
        cwd: Option<&Path>,
        env: &[(&str, &str)],
    ) -> io::Result<Self> {
        std::fs::create_dir_all(log_dir)?;
        let stdout_path = log_dir.join(format!("{}_stdout.log", integration_id));
        let stderr_path = log_dir.join(format!("{}_stderr.log", integration_id));
        let stdout_file = std::fs::File::create(&stdout_path)?;
        let stderr_file = std::fs::File::create(&stderr_path)?;

        info!(
            integration = integration_id,
            command = command,
            "Spawning process"
        );

        // BUG 9: create the working directory before the spawn, so a partner
        // that writes a relative path on its very first tick cannot lose the
        // race. Failure to create it is NOT fatal — falling back to the
        // inherited CWD is exactly the pre-fix behaviour, which is strictly
        // better than refusing to start the integration at all.
        let cwd_owned: Option<PathBuf> = cwd.and_then(|dir| match std::fs::create_dir_all(dir) {
            Ok(()) => Some(dir.to_path_buf()),
            Err(e) => {
                warn!(
                    integration = integration_id,
                    path = ?dir,
                    error = %e,
                    "Could not create working directory — falling back to the inherited one"
                );
                None
            }
        });

        let command_owned = command.to_string();
        let args_owned: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let env_owned: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        // B23: piped, not redirected straight into the files. The file paths
        // and names are unchanged; what changes is that FEM now sees every
        // line before it reaches disk and can scrub it.
        // D1: a new attempt supersedes whatever the last one recorded.
        let attempt = super::start_failure::begin_attempt(integration_id);
        let id_owned = integration_id.to_string();
        let mut child = spawn_bounded(integration_id, SPAWN_TIMEOUT, move || {
            let mut cmd = super::platform::command(&command_owned);
            for (k, v) in &env_owned {
                cmd.env(k, v);
            }
            cmd.args(&args_owned)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                // Place each managed partner in its own Unix process group
                // (`setpgid(0, 0)`) so `SIGTERM`/`SIGKILL` stop reaches the
                // entire partner tree without touching FEM itself.
                cmd.process_group(0);
            }
            if let Some(ref dir) = cwd_owned {
                cmd.current_dir(dir);
            }
            // D1: keep the raw OS code before it is humanized away.
            cmd.spawn().inspect_err(|e| {
                super::start_failure::record_spawn_error_for_attempt(&id_owned, attempt, e)
            })
        })?;

        // Only on the child `spawn_bounded` actually RETURNED. The timeout
        // branch kills and drops its own child, whose pipe ends close with it.
        let mut log_pumps = Vec::new();
        if let Some(out) = child.stdout.take() {
            log_pumps.extend(pump_scrubbed(out, stdout_file, integration_id, "stdout"));
        }
        if let Some(err) = child.stderr.take() {
            log_pumps.extend(pump_scrubbed(err, stderr_file, integration_id, "stderr"));
        }

        // B4: the single funnel every supervisor-managed partner comes
        // through — frynode, titan, mysterium and iagon. Joining the job here
        // is what makes "TerminateProcess on FEM leaves zero partner processes"
        // true, because Rust's Drop cannot run on an abnormal exit.
        super::platform::adopt_into_partner_job(&child);

        Ok(Self {
            child,
            integration_id: integration_id.to_string(),
            started_at: Utc::now(),
            log_dir: log_dir.to_path_buf(),
            log_pumps,
            attempt,
            last_alive_for: Duration::ZERO,
        })
    }

    /// Check if the process is still running (non-blocking)
    pub fn is_running(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => {
                // D1: observed healthy, so no earlier failure may explain a later one.
                super::start_failure::clear_if_current(&self.integration_id, self.attempt);
                self.last_alive_for = (Utc::now() - self.started_at)
                    .to_std()
                    .unwrap_or(Duration::ZERO);
                true
            }
            Ok(Some(status)) => {
                super::start_failure::record_exit_code_for_attempt(
                    &self.integration_id,
                    self.attempt,
                    status.code(),
                    self.last_alive_for,
                );
                false
            }
            Err(_) => false,
        }
    }

    /// Get the process ID
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Stop the process. On Unix sends `SIGTERM` to the child's process group
    /// (`-pgid`) and escalates to `SIGKILL` only if `timeout` elapses; on
    /// Windows sends `kill()` and waits up to `timeout`.
    pub fn stop(&mut self, timeout: Duration) -> io::Result<()> {
        info!(
            integration = self.integration_id,
            pid = self.child.id(),
            "Stopping process"
        );

        #[cfg(unix)]
        {
            let pid = self.child.id() as libc::pid_t;
            // SAFETY: sending SIGTERM to the child's own process group (`-pid`,
            // created via `process_group(0)` at spawn time).
            let pg_rc = unsafe { libc::kill(-pid, libc::SIGTERM) };
            if pg_rc != 0 {
                let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            let start = std::time::Instant::now();
            loop {
                match self.child.try_wait()? {
                    Some(_status) => {
                        self.drain_logs();
                        return Ok(());
                    }
                    None if start.elapsed() >= timeout => {
                        warn!(
                            integration = self.integration_id,
                            pid = self.child.id(),
                            "Process did not exit after SIGTERM — escalating to SIGKILL"
                        );
                        let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        self.drain_logs();
                        return Ok(());
                    }
                    None => std::thread::sleep(Duration::from_millis(25)),
                }
            }
        }

        #[cfg(not(unix))]
        {
            self.child.kill()?;

            let start = std::time::Instant::now();
            loop {
                match self.child.try_wait()? {
                    Some(_status) => {
                        // B23: the child is gone, so both pipes are at EOF — this
                        // only waits for the scrubber threads to flush what it
                        // already wrote.
                        self.drain_logs();
                        return Ok(());
                    }
                    None if start.elapsed() >= timeout => {
                        warn!(
                            integration = self.integration_id,
                            "Process did not exit within timeout"
                        );
                        return Ok(());
                    }
                    None => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        }
    }
}

impl ManagedProcess {
    /// B23: wait for the log scrubber threads to finish copying what the child
    /// already wrote. Bounded by construction — each thread ends when its pipe
    /// reaches EOF, which has already happened once the child has exited.
    pub(crate) fn drain_logs(&mut self) {
        for handle in self.log_pumps.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        // A plain poll, not the recording one: a dropped process must not record or clear anything.
        if matches!(self.child.try_wait(), Ok(None)) {
            #[cfg(unix)]
            {
                let pid = self.child.id() as libc::pid_t;
                let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        // The child is gone either way, so both pipes are at EOF and these
        // joins return immediately. Draining here means the last lines a
        // partner wrote are on disk before the process object goes away.
        self.drain_logs();
    }
}

#[cfg(test)]
mod wp6_spawn_tests {
    //! WP6 live finding (2026-09-07, FEM v0.4.24): toggling an integration
    //! whose staged binary is corrupted left the card on INSTALLING for
    //! 58–283 s (until a human dismissed Windows' modal "Unsupported 16-Bit
    //! Application" box) or >350 s (Defender scan-on-execute, no dialog),
    //! although `toggle_integration` wraps `start()` in a 60 s
    //! `tokio::time::timeout`. The spawn is synchronous, so the task the
    //! timeout would cancel is parked inside `CreateProcess` and can never be
    //! preempted. These tests pin the behaviour of the choke point the
    //! supervisor-managed integrations (Fry dVPN, Iagon, Mysterium, Titan) go
    //! through: `ManagedProcess::spawn`. SpaceAcres and Olostep call
    //! `Command::spawn` directly from their own `start()` and are NOT covered
    //! by this bound.
    use super::*;

    #[cfg(windows)]
    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "fem-wp6-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|x| x.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&d).expect("temp dir");
        d
    }

    /// A 200-byte "MZ" stub is exactly WP6 trial 1/4 (a real farmer/SDK
    /// binary truncated after its DOS header). Windows refuses to run it —
    /// but pre-fix it refused *interactively*, blocking the spawning thread
    /// behind a modal loader dialog. Post-fix the spawn must come back with an
    /// `Err` on its own, promptly, with no dialog.
    /// Test-only: the hard-error dialog is governed by the PROCESS error mode,
    /// which children inherit. A test binary launched from a tool host that
    /// already suppresses dialogs (Node.js does) can never show the box, so the
    /// test first resets the process to Windows' default (dialogs enabled) —
    /// the context FEM actually runs in when started from Explorer/NSIS.
    #[cfg(windows)]
    mod error_mode {
        #[link(name = "kernel32")]
        extern "system" {
            pub fn GetErrorMode() -> u32;
            pub fn SetErrorMode(mode: u32) -> u32;
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_corrupted_mz_stub_fails_to_spawn_promptly_without_a_loader_dialog() {
        let inherited = unsafe { error_mode::GetErrorMode() };
        let previous = unsafe { error_mode::SetErrorMode(0) };
        eprintln!("process error mode inherited=0x{inherited:04x} (reset to 0 for the test, was 0x{previous:04x})");
        struct RestoreMode(u32);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                unsafe {
                    error_mode::SetErrorMode(self.0);
                }
            }
        }
        let _restore = RestoreMode(previous);
        let dir = temp_dir("stub");
        let exe = dir.join("sdk_client.exe");
        // The first 200 bytes of a REAL PE (this very test binary): a complete
        // DOS header whose e_lfanew points past EOF — byte-for-byte the shape
        // of the live trials' truncated sdk_client.exe / space-acres.exe. A
        // synthetic "MZ"+zeros stub is refused instantly with no dialog and
        // does NOT reproduce the bug (verified 2026-09-07).
        let me = std::env::current_exe().expect("current exe");
        let real_head: Vec<u8> = std::fs::read(&me)
            .expect("read self")
            .into_iter()
            .take(200)
            .collect();
        assert_eq!(real_head.len(), 200);
        assert_eq!(&real_head[..2], b"MZ");
        std::fs::write(&exe, &real_head).expect("write stub");
        let log_dir = dir.join("logs");

        let (tx, rx) = std::sync::mpsc::channel();
        let exe_s = exe.to_string_lossy().to_string();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let r = ManagedProcess::spawn("wp6-stub", &exe_s, &[], &log_dir).map(|_| ());
            let _ = tx.send((r, started.elapsed()));
        });
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok((Err(e), elapsed)) => {
                assert!(
                    elapsed < Duration::from_secs(10),
                    "spawn errored but only after {elapsed:?}"
                );
                eprintln!("spawn refused promptly in {elapsed:?}: {e}");
            }
            Ok((Ok(()), elapsed)) => panic!("a 200-byte MZ stub must not spawn successfully (took {elapsed:?})"),
            Err(_) => panic!(
                "BUG 2+3 (WP6) REPRODUCED: ManagedProcess::spawn of a corrupted MZ stub has been blocked for >10 s \
                 (modal loader dialog or on-access scan holding CreateProcess) — the 60 s toggle timeout can never fire"
            ),
        }
    }

    /// WP6 trial 3 shape: `CreateProcess` itself stalls (on-access scan) with
    /// no dialog at all. The caller must get a `TimedOut` error at the bound
    /// instead of waiting on the OS.
    #[test]
    fn a_process_creation_that_never_returns_is_bounded() {
        let started = std::time::Instant::now();
        let r = spawn_bounded("wp6-stall", Duration::from_millis(300), || {
            std::thread::sleep(Duration::from_secs(3));
            Err(io::Error::other("creation finished far too late"))
        });
        let elapsed = started.elapsed();
        assert!(
            matches!(&r, Err(e) if e.kind() == io::ErrorKind::TimedOut),
            "{r:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "spawn_bounded returned only after {elapsed:?}"
        );
    }

    /// Test-only: liveness of the late child is judged on a SYNCHRONIZE handle
    /// opened while the child is certainly alive. Windows cannot recycle a PID
    /// while a handle to the process object is open, so the probe can never
    /// mistake an unrelated newcomer for the late child (a `tasklist`-by-PID
    /// probe did exactly that on 2026-09-07: OpenConsole.exe reused the killed
    /// child's PID within 2 s on a loaded box).
    #[cfg(windows)]
    mod late_child_handle {
        #[link(name = "kernel32")]
        extern "system" {
            pub fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
            pub fn WaitForSingleObject(handle: isize, milliseconds: u32) -> u32;
            pub fn CloseHandle(handle: isize) -> i32;
        }
        pub const SYNCHRONIZE: u32 = 0x0010_0000;
        pub const WAIT_OBJECT_0: u32 = 0;
    }

    /// A child that comes into existence after the caller gave up must be
    /// killed by the spawn thread, never left running untracked.
    #[cfg(windows)]
    #[test]
    fn a_child_created_after_the_caller_gave_up_is_killed_not_adopted() {
        let late = std::sync::Arc::new(std::sync::Mutex::new(None::<(u32, isize)>));
        let slot = late.clone();
        let r = spawn_bounded("wp6-late", Duration::from_millis(200), move || {
            std::thread::sleep(Duration::from_millis(700));
            let child = super::super::platform::command("cmd.exe")
                .args(["/c", "ping -n 60 127.0.0.1 >nul"])
                .spawn()?;
            // Pin the PID before handing the child back: from here on the
            // process object outlives the kill until the test closes it.
            let handle = unsafe {
                late_child_handle::OpenProcess(late_child_handle::SYNCHRONIZE, 0, child.id())
            };
            *slot.lock().unwrap() = Some((child.id(), handle));
            Ok(child)
        });
        assert!(
            matches!(&r, Err(e) if e.kind() == io::ErrorKind::TimedOut),
            "{r:?}"
        );
        let (pid, handle) = {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(v) = *late.lock().unwrap() {
                    break v;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the late child was never created"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        assert_ne!(handle, 0, "OpenProcess failed for the late child pid {pid}");
        // 2 s bound, waited on the process object itself (the kill lands at
        // creation time, so this is observed within milliseconds).
        let wait = unsafe { late_child_handle::WaitForSingleObject(handle, 2_000) };
        let diagnostics = if wait == late_child_handle::WAIT_OBJECT_0 {
            String::new()
        } else {
            let listing = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .output()
                .expect("tasklist");
            String::from_utf8_lossy(&listing.stdout).to_string()
        };
        unsafe { late_child_handle::CloseHandle(handle) };
        assert_eq!(
            wait,
            late_child_handle::WAIT_OBJECT_0,
            "late child pid {pid} is still alive 2 s after the caller timed out (wait=0x{wait:x}):\n{diagnostics}"
        );
    }

    /// Race the deadline from both sides: creations landing just before and
    /// just after `bound`. Every child the closure created must end up either
    /// returned to the caller (who then owns and kills it) or killed by the
    /// spawn thread — never left running. Guards the rendezvous hand-off in
    /// `spawn_bounded`: with a buffered channel a creation that lands in the
    /// instant between the caller's timeout and the receiver drop is
    /// delivered to nobody and the process survives untracked.
    #[cfg(windows)]
    #[test]
    fn every_child_created_around_the_deadline_is_either_returned_or_killed() {
        let mut leaked = Vec::new();
        let mut returned = 0usize;
        let mut timed_out = 0usize;
        for i in 0..12u64 {
            let slot = std::sync::Arc::new(std::sync::Mutex::new(None::<(u32, isize)>));
            let slot_w = slot.clone();
            let delay = Duration::from_millis(30 + (i % 5) * 5); // 30..50 ms around a 40 ms bound
            let r = spawn_bounded("wp6-race", Duration::from_millis(40), move || {
                std::thread::sleep(delay);
                let child = super::super::platform::command("cmd.exe")
                    .args(["/c", "ping -n 60 127.0.0.1 >nul"])
                    .spawn()?;
                let handle = unsafe {
                    late_child_handle::OpenProcess(late_child_handle::SYNCHRONIZE, 0, child.id())
                };
                *slot_w.lock().unwrap() = Some((child.id(), handle));
                Ok(child)
            });
            match r {
                Ok(mut child) => {
                    returned += 1;
                    let _ = child.kill();
                    let _ = child.wait();
                }
                Err(e) if e.kind() == io::ErrorKind::TimedOut => timed_out += 1,
                Err(e) => panic!("unexpected spawn error: {e}"),
            }
            let (pid, handle) = {
                let deadline = std::time::Instant::now() + Duration::from_secs(3);
                loop {
                    if let Some(v) = *slot.lock().unwrap() {
                        break v;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "attempt {i}: the child was never created"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            assert_ne!(handle, 0, "attempt {i}: OpenProcess failed for pid {pid}");
            let wait = unsafe { late_child_handle::WaitForSingleObject(handle, 2_000) };
            unsafe { late_child_handle::CloseHandle(handle) };
            if wait != late_child_handle::WAIT_OBJECT_0 {
                leaked.push(pid);
            }
        }
        eprintln!(
            "deadline race: {returned} returned to the caller, {timed_out} timed out, {} leaked",
            leaked.len()
        );
        assert!(
            leaked.is_empty(),
            "children left running after spawn_bounded: {leaked:?}"
        );
    }
}

/// BUG 9 (RailgunDude): frynode reported
/// `failed to create identity: mkdir node-identity: Access is denied`.
///
/// `node-identity` is a RELATIVE path created by the partner binary itself, so
/// it lands in whatever working directory the child inherits. `ManagedProcess`
/// never set one, so every supervisor-managed partner inherited FEM's own CWD —
/// `C:\Windows\System32` when FEM is launched from its `Run` key, which a
/// non-elevated user cannot write to.
///
/// The fix gives every managed child an explicit, always-user-writable working
/// directory of its own. These tests spawn REAL children and read back the
/// directory the child actually resolved, rather than asserting on the argv we
/// intended to pass.
#[cfg(test)]
mod bug9_working_dir_tests {
    use super::*;

    /// Each integration gets its own directory under the partners root, so two
    /// partners can never race on a relative path with the same name.
    #[test]
    fn each_integration_gets_its_own_working_directory() {
        let base = Path::new(r"D:\FryEdgeMiner\partners");
        assert_eq!(working_dir_for("fryvpn", base), base.join("fryvpn"));
        assert_eq!(working_dir_for("titan", base), base.join("titan"));
        assert_ne!(
            working_dir_for("fryvpn", base),
            working_dir_for("titan", base)
        );
    }

    /// The headline regression test. Spawns a real child that prints its own
    /// working directory, then reads it back out of the stdout log the
    /// supervisor already redirects. Pre-fix this reports FEM's own CWD.
    #[cfg(target_os = "windows")]
    #[test]
    fn a_spawned_child_runs_in_the_directory_we_gave_it_not_fems_cwd() {
        let root = std::env::temp_dir().join(format!("fem-bug9-{}", std::process::id()));
        let cwd = root.join("partner-home");
        let log_dir = root.join("logs");
        std::fs::create_dir_all(&cwd).expect("test cwd");

        // Prove the fixture is meaningful: the directory we are about to hand
        // the child must NOT be where this test process is already running,
        // or the assertion below could pass by coincidence.
        let our_cwd = std::env::current_dir().expect("cwd");
        assert_ne!(
            our_cwd.canonicalize().ok(),
            cwd.canonicalize().ok(),
            "fixture is degenerate: the child's target dir is already our own CWD"
        );

        let mut proc = ManagedProcess::spawn_in(
            "bug9-probe",
            "cmd",
            &["/C", "cd"],
            &log_dir,
            Some(cwd.as_path()),
        )
        .expect("spawn should succeed");
        let _ = proc.child.wait();

        let logged = std::fs::read_to_string(log_dir.join("bug9-probe_stdout.log"))
            .expect("stdout log must exist");
        let reported = logged.trim();

        let expected = cwd.canonicalize().expect("canonicalize target");
        let actual = Path::new(reported)
            .canonicalize()
            .unwrap_or_else(|e| panic!("child reported {reported:?}, not a real path: {e}"));

        assert_eq!(
            actual, expected,
            "BUG 9: child ran in {reported:?} instead of the directory it was given"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A caller that passes no directory keeps the historic behaviour, so the
    /// four pre-existing spawn tests and any future bare-name command on PATH
    /// are unaffected.
    #[cfg(target_os = "windows")]
    #[test]
    fn passing_no_directory_leaves_the_inherited_cwd_untouched() {
        let root = std::env::temp_dir().join(format!("fem-bug9-none-{}", std::process::id()));
        let log_dir = root.join("logs");

        let mut proc = ManagedProcess::spawn_in("bug9-none", "cmd", &["/C", "cd"], &log_dir, None)
            .expect("spawn should succeed");
        let _ = proc.child.wait();

        let logged = std::fs::read_to_string(log_dir.join("bug9-none_stdout.log"))
            .expect("stdout log must exist");
        let reported = Path::new(logged.trim())
            .canonicalize()
            .expect("child reported a real path");
        let ours = std::env::current_dir()
            .expect("cwd")
            .canonicalize()
            .expect("canonicalize");

        assert_eq!(reported, ours, "no directory given must mean no change");

        let _ = std::fs::remove_dir_all(&root);
    }
}
