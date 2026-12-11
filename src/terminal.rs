//! Shell process lifecycle and a PTY adapter for the Ghostty-backed egui widget.
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    os::fd::FromRawFd,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

static NEXT_WIDGET_ID: AtomicU64 = AtomicU64::new(0);
static SHUTDOWNS: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

struct Shutdown;
impl Drop for Shutdown {
    fn drop(&mut self) {
        *SHUTDOWNS.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        SHUTDOWNS.1.notify_all();
    }
}

fn spawn_shutdown(work: impl FnOnce() + Send + 'static) {
    *SHUTDOWNS.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let pending = Shutdown;
    thread::spawn(move || {
        let _pending = pending;
        work();
    });
}

/// Called after the UI/event loop has ended, before the process exits and stops
/// background threads. Tab/workspace changes never wait for these workers.
pub(crate) fn finish_shutdown() {
    let pending = SHUTDOWNS.0.lock().unwrap_or_else(|e| e.into_inner());
    let (pending, _) = SHUTDOWNS
        .1
        .wait_timeout_while(pending, std::time::Duration::from_secs(2), |count| {
            *count > 0
        })
        .unwrap_or_else(|e| e.into_inner());
    if *pending > 0 {
        log::warn!(
            "{} terminal shutdown workers exceeded the exit deadline",
            *pending
        );
    }
}

pub(crate) struct Terminal {
    pub(crate) view: egui_tty::Terminal,
    pub(crate) widget_id: eframe::egui::Id,
    pub(crate) command: String,
    cwd: Option<PathBuf>,
    container_id: Option<String>,
    pty: Arc<Pty>,
    stopping: Arc<AtomicBool>,
    stop_reader: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
}

struct Input(mpsc::SyncSender<Vec<u8>>);

impl Write for Input {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .try_send(bytes.to_vec())
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "Terminal input queue is full",
                ),
                mpsc::TrySendError::Disconnected(_) => {
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Terminal input is closed")
                }
            })?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Pty {
    input: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    child: Mutex<Option<ShellChild>>,
    closing: Arc<AtomicBool>,
}

type ShellChild = Box<dyn Child + Send + Sync>;

impl egui_tty::Tty for Pty {
    fn write(&self, bytes: &[u8]) -> egui_tty::Result<()> {
        if self.closing.load(Ordering::Acquire) {
            return Err(egui_tty::Error::msg("Terminal is closing"));
        }
        let mut input = self.input.lock().map_err(egui_tty::Error::msg)?;
        input
            .write_all(bytes)
            .and_then(|_| input.flush())
            .map_err(egui_tty::Error::msg)
    }
    fn resize(&self, cols: u16, rows: u16) -> egui_tty::Result<()> {
        self.master
            .lock()
            .map_err(egui_tty::Error::msg)?
            .as_ref()
            .ok_or_else(|| egui_tty::Error::msg("Terminal is closed"))?
            .resize(PtySize {
                cols: cols.max(2),
                rows: rows.max(2),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(egui_tty::Error::msg)
    }
    fn has_exited(&self) -> bool {
        self.child.lock().is_ok_and(|mut child| {
            child
                .as_mut()
                .is_none_or(|child| child.try_wait().is_ok_and(|status| status.is_some()))
        })
    }
}

impl Terminal {
    #[cfg(test)]
    pub(crate) fn spawn(
        command: &str,
        cwd: Option<&Path>,
        ctx: eframe::egui::Context,
    ) -> Result<Self, String> {
        Self::spawn_with_runtime(command, cwd, None, ctx)
    }
    pub(crate) fn spawn_with_runtime(
        command: &str,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
        repaint_ctx: eframe::egui::Context,
    ) -> Result<Self, String> {
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| {
                log::warn!("Terminal startup operation failed");
                e.to_string()
            })?;
        let mut cmd = if let Some(runtime) = runtime {
            let mut command_builder = CommandBuilder::new("docker");
            command_builder.arg("exec");
            command_builder.arg("-it");
            // docker exec does not otherwise forward the client's terminal environment.
            command_builder.arg("-e");
            command_builder.arg("TERM=xterm-256color");
            command_builder.arg("-e");
            command_builder.arg("COLORTERM=truecolor");
            command_builder.arg("-w");
            command_builder.arg(&runtime.workspace_folder);
            if let Some(user) = &runtime.remote_user {
                command_builder.arg("-u");
                command_builder.arg(user);
            }
            command_builder.arg(&runtime.container_id);
            if command.trim().is_empty() {
                command_builder.arg("/bin/sh");
                command_builder.arg("-c");
                command_builder.arg(CONTAINER_SHELL);
            } else {
                command_builder.arg("/bin/sh");
                command_builder.arg("-l");
                command_builder.arg("-c");
                command_builder.arg(command);
            }
            command_builder
        } else if command.trim().is_empty() {
            let shell = configured_shell();
            let mut shell_cmd = CommandBuilder::new(&shell);
            shell_cmd.arg("-i");
            shell_cmd.env("SHELL", &shell);
            shell_cmd
        } else {
            let mut c = CommandBuilder::new("/bin/sh");
            c.arg("-l");
            c.arg("-c");
            c.arg(command);
            c
        };
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if runtime.is_none() {
            cmd.cwd(
                cwd.map(Path::to_path_buf).unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
                }),
            );
        }
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|error| error.to_string())?;
        drop(pair.slave);
        // Acquire the handles before handing ownership to the widget; failure must reap the child.
        let handles = (|| {
            let reader = pair
                .master
                .try_clone_reader()
                .map_err(|error| error.to_string())?;
            let fd = pair
                .master
                .as_raw_fd()
                .ok_or("PTY has no pollable descriptor")?;
            // portable-pty's writer sends newline/EOT from Drop. That write can
            // block on a full PTY during teardown (or when tests replace input).
            // We explicitly hang up/reap the child, so only close this duplicate.
            // SAFETY: fd is live; fcntl returns a new descriptor owned below.
            let writer_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
            if writer_fd < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            // SAFETY: this successful duplicate has exactly one owner.
            let writer = unsafe { std::fs::File::from_raw_fd(writer_fd) };
            // Duplicates share file status flags. Keep both directions nonblocking:
            // poll readiness is only a hint, particularly during macOS PTY hangup.
            // SAFETY: fd is the live master descriptor.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok::<_, String>((reader, writer, fd))
        })();
        let (mut reader, writer, fd) = match handles {
            Ok(handles) => handles,
            Err(error) => {
                reap_after_close(child, Some(pair.master));
                return Err(error);
            }
        };
        let (input, incoming) = mpsc::sync_channel(128);
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_reader = Arc::new(AtomicBool::new(false));
        let pty = Arc::new(Pty {
            input: Mutex::new(Box::new(Input(input))),
            master: Mutex::new(Some(pair.master)),
            child: Mutex::new(Some(child)),
            closing: stopping.clone(),
        });
        let (tx, output) = mpsc::sync_channel(128);
        let mut terminal = Self {
            widget_id: eframe::egui::Id::new((
                "terminal_session",
                NEXT_WIDGET_ID.fetch_add(1, Ordering::Relaxed),
            )),
            view: egui_tty::Terminal::with_scrollback(
                egui_tty::TtyStream {
                    output,
                    tty: pty.clone(),
                },
                10_000,
            )
            .map_err(|error| error.to_string())?
            .with_label("shell"),
            command: command.into(),
            cwd: cwd.map(Path::to_path_buf),
            container_id: runtime.map(|runtime| runtime.container_id.clone()),
            pty,
            stopping: stopping.clone(),
            stop_reader: stop_reader.clone(),
            reader: None,
            writer: None,
        };
        let writer_stopping = stopping.clone();
        terminal.writer = Some(thread::spawn(move || {
            write_input(writer, fd, incoming, writer_stopping);
        }));
        terminal.reader = Some(thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            let mut disconnected = false;
            while !stop_reader.load(Ordering::Acquire) {
                let mut descriptor = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: shutdown retains the master until this thread joins.
                let ready = unsafe { libc::poll(&mut descriptor, 1, 50) };
                if ready == 0 {
                    continue;
                }
                if ready < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if stop_reader.load(Ordering::Acquire) {
                    break;
                }
                // A hangup/error is also a poll event, but does not guarantee
                // that a blocking read can return on every PTY implementation.
                // Drain readable bytes first when POLLIN and POLLHUP coexist.
                if descriptor.revents & libc::POLLIN == 0 {
                    if descriptor.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                        break;
                    }
                    continue;
                }
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        // macOS may wait for PTY output to drain before a killed
                        // child becomes waitable. Keep reading during shutdown,
                        // bypassing the widget's full/disconnected output queue.
                        if disconnected || stopping.load(Ordering::Acquire) {
                            continue;
                        }
                        let mut bytes = buffer[..count].to_vec();
                        loop {
                            match tx.try_send(bytes) {
                                Ok(()) => {
                                    repaint_ctx.request_repaint();
                                    break;
                                }
                                Err(mpsc::TrySendError::Full(pending)) => {
                                    if stopping.load(Ordering::Acquire) {
                                        break;
                                    }
                                    bytes = pending;
                                    thread::sleep(std::time::Duration::from_millis(5));
                                }
                                Err(mpsc::TrySendError::Disconnected(_)) => {
                                    disconnected = true;
                                    break;
                                }
                            }
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            // Publish the disconnect before waking the editor to poll it.
            drop(tx);
            repaint_ctx.request_repaint();
        }));
        Ok(terminal)
    }
    pub(crate) fn matches_context(
        &self,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
    ) -> bool {
        self.cwd.as_deref() == cwd
            && self.container_id.as_deref() == runtime.map(|runtime| runtime.container_id.as_str())
    }
    pub(crate) fn poll(&mut self) {
        self.view.poll();
    }
    #[cfg(test)]
    pub(crate) fn send(&self, bytes: &[u8]) {
        if self.view.send(bytes).is_err() {
            log::warn!("Terminal input write failed");
        }
    }
    #[cfg(test)]
    pub(crate) fn capture_output(&mut self, input: Box<dyn Write + Send>) -> mpsc::Sender<Vec<u8>> {
        *self.pty.input.lock().unwrap() = input;
        let (tx, output) = mpsc::channel();
        self.view = egui_tty::Terminal::new(egui_tty::TtyStream {
            output,
            tty: self.pty.clone(),
        })
        .unwrap();
        tx
    }
    #[cfg(test)]
    pub(crate) fn process_id(&self) -> Option<u32> {
        self.pty
            .child
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|child| child.process_id())
    }
}
impl Terminal {
    fn close(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let pty = self.pty.clone();
        let stop_reader = self.stop_reader.clone();
        let reader = self.reader.take();
        let writer = self.writer.take();
        let child = pty.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if child.is_none() && reader.is_none() && writer.is_none() {
            return;
        }
        // The worker owns all resources until shutdown completes. Closing a tab
        // or switching workspaces never waits for a shell on the UI thread.
        spawn_shutdown(move || {
            if let Ok(master) = pty.master.lock() {
                if let Some(fd) = master.as_ref().and_then(|master| master.as_raw_fd()) {
                    // SAFETY: fd belongs to the live PTY. Never signal our own group.
                    let group = unsafe { libc::tcgetpgrp(fd) };
                    if group > 0 && group != unsafe { libc::getpgrp() } {
                        unsafe {
                            libc::kill(-group, libc::SIGHUP);
                        }
                    }
                }
            }
            let mut child = child;
            let reaped = child.as_mut().is_none_or(terminate_child);
            stop_reader.store(true, Ordering::Release);
            if let Some(reader) = reader {
                let _ = reader.join();
            }
            if let Some(writer) = writer {
                let _ = writer.join();
            }
            // Close the last master descriptor even if the widget still holds
            // a Pty reference. This releases Darwin's terminal-exit drain wait.
            drop(pty.master.lock().unwrap_or_else(|e| e.into_inner()).take());
            if !reaped {
                if let Some(mut child) = child {
                    if let Err(error) = child.wait() {
                        log::warn!("Terminal child reap failed: {error}");
                    }
                }
            }
        });
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.close();
    }
}

fn terminate_child(child: &mut ShellChild) -> bool {
    use std::time::{Duration, Instant};
    if child.try_wait().is_ok_and(|status| status.is_some()) {
        return true;
    }
    let started = Instant::now();
    for (signal, deadline) in [
        (libc::SIGHUP, Duration::from_millis(250)),
        (libc::SIGKILL, Duration::from_secs(1)),
    ] {
        if let Some(pid) = child.process_id().and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: this is our unreaped child; its PID cannot be reused yet.
            if unsafe { libc::kill(pid, signal) } < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    log::debug!("Terminal child signal failed: {error}");
                }
            }
        }
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) if started.elapsed() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                _ => break,
            }
        }
    }
    false
}

fn reap_after_close(mut child: ShellChild, master: Option<Box<dyn MasterPty + Send>>) {
    // Startup failed before I/O workers existed: close the PTY before waiting.
    spawn_shutdown(move || {
        drop(master);
        if !terminate_child(&mut child) {
            if let Err(error) = child.wait() {
                log::warn!("Terminal child reap failed: {error}");
            }
        }
    });
}

fn write_input(
    mut writer: std::fs::File,
    fd: std::os::fd::RawFd,
    incoming: mpsc::Receiver<Vec<u8>>,
    stopping: Arc<AtomicBool>,
) {
    use std::{io::ErrorKind, time::Duration};
    while !stopping.load(Ordering::Acquire) {
        let bytes = match incoming.recv_timeout(Duration::from_millis(50)) {
            Ok(bytes) => bytes,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let mut pending = bytes.as_slice();
        while !pending.is_empty() && !stopping.load(Ordering::Acquire) {
            match writer.write(pending) {
                Ok(0) => return,
                Ok(count) => pending = &pending[count..],
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    let mut descriptor = libc::pollfd {
                        fd,
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    // SAFETY: writer owns a duplicate of this master, retained until join.
                    let ready = unsafe { libc::poll(&mut descriptor, 1, 50) };
                    if ready < 0 && std::io::Error::last_os_error().kind() != ErrorKind::Interrupted
                        || descriptor.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                            != 0
                    {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }
}
impl Drop for Pty {
    fn drop(&mut self) {
        // Also covers widget initialization failures before Terminal exists.
        let master = self
            .master
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(child) = self
            .child
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            reap_after_close(child, master);
        }
    }
}

// Resolve in the container, never using the host user's shell path.
const CONTAINER_SHELL: &str = r#"entry=$(getent passwd "$(id -u)" 2>/dev/null)
user_home=$(printf '%s' "$entry" | cut -d: -f6)
[ -z "$user_home" ] || export HOME="$user_home"
shell=$(printf '%s' "$entry" | cut -d: -f7)
[ -n "$shell" ] && [ -x "$shell" ] || shell=${SHELL:-/bin/sh}
[ -x "$shell" ] || shell=/bin/sh
export SHELL="$shell"
exec "$shell" -i"#;

fn configured_shell() -> PathBuf {
    select_shell(
        std::env::var_os("SHELL").map(PathBuf::from),
        account_shell(),
    )
}

fn select_shell(environment: Option<PathBuf>, account: Option<PathBuf>) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    environment
        .into_iter()
        .chain(account)
        .find(|path| {
            path.is_absolute()
                && path
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

fn account_shell() -> Option<PathBuf> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt};
    let mut buffer = vec![0u8; 16384];
    loop {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: entry and buffer are writable; pointers are used only while buffer lives.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1048576 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || result.is_null() {
            return None;
        }
        // SAFETY: successful getpwuid_r initialized entry and its NUL-terminated fields.
        let entry = unsafe { entry.assume_init() };
        if entry.pw_shell.is_null() {
            return None;
        }
        let shell = unsafe { CStr::from_ptr(entry.pw_shell) };
        return Some(PathBuf::from(std::ffi::OsStr::from_bytes(shell.to_bytes())));
    }
}

#[cfg(test)]
pub(crate) fn wait_reaped(pid: u32) {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // Darwin may return EPERM for an exiting/zombie child. Only ESRCH
        // confirms that the shutdown worker finished reaping this process.
        if unsafe { libc::kill(pid as i32, 0) } < 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Terminal child {pid} was not reaped"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests;
