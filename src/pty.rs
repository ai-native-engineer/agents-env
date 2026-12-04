//! Pseudo-terminal support for `run --pty`.
//!
//! Masking needs the child's output to pass through this process, so `run`
//! normally gives the child pipes. A program that wants a terminal (a TUI, a
//! pager, anything that checks `isatty`) then falls back to a plain mode and
//! never learns the window size. With `--pty` the child instead gets the slave
//! side of a fresh pty as stdin/stdout/stderr and as its controlling terminal,
//! and this process sits on the master side:
//!
//! - output read from the master goes through the same masking stream as pipes;
//! - keyboard input is forwarded to the master while the real terminal is in
//!   raw mode (restored on drop);
//! - the real terminal's window size is polled and copied to the pty, which
//!   makes the kernel raise SIGWINCH in the child.
//!
//! The child's stderr and stdout are one stream on a terminal, so both are
//! masked together. Because the pty is the child's controlling terminal, even
//! a write to `/dev/tty` goes through the masking stream.

use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

/// How often blocking waits wake up to look at the window size, the child and
/// pending signals.
const TICK: Duration = Duration::from_millis(50);

/// True when both stdin and stdout are terminals: the only case where a pty
/// can be attached to the caller. Anything else keeps the pipe path.
pub fn caller_is_terminal() -> bool {
    unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }
}

static PENDING_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn note_signal(signal: libc::c_int) {
    PENDING_SIGNAL.store(signal, Ordering::SeqCst);
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// Put the caller's terminal in raw mode and restore it when dropped.
struct RawMode {
    saved: libc::termios,
}

impl RawMode {
    fn enter(saved: libc::termios) -> io::Result<RawMode> {
        let mut raw = saved;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) } != 0 {
            return Err(last_error());
        }
        Ok(RawMode { saved })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // TCSANOW, not TCSADRAIN: draining waits for the terminal to consume
        // all queued output, which never finishes if the terminal stopped
        // reading. Output is already processed when written, so the mode
        // change does not need to wait for it.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.saved) };
    }
}

fn window_size(fd: RawFd) -> Option<libc::winsize> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut size) } == 0).then_some(size)
}

fn same_size(a: &libc::winsize, b: &libc::winsize) -> bool {
    a.ws_row == b.ws_row
        && a.ws_col == b.ws_col
        && a.ws_xpixel == b.ws_xpixel
        && a.ws_ypixel == b.ws_ypixel
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(last_error());
    }
    Ok(())
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(last_error());
    }
    Ok(())
}

/// `select(2)` on at most one readable and one writable descriptor. `select`
/// rather than `poll`: macOS `poll` has historically rejected tty devices.
/// Returns (readable, writable); both false on timeout or interruption.
fn wait(read: Option<RawFd>, write: Option<RawFd>, timeout: Duration) -> io::Result<(bool, bool)> {
    unsafe {
        let mut read_set: libc::fd_set = std::mem::zeroed();
        let mut write_set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut read_set);
        libc::FD_ZERO(&mut write_set);
        let mut highest = -1;
        if let Some(fd) = read {
            libc::FD_SET(fd, &mut read_set);
            highest = highest.max(fd);
        }
        if let Some(fd) = write {
            libc::FD_SET(fd, &mut write_set);
            highest = highest.max(fd);
        }
        let mut limit = libc::timeval {
            tv_sec: timeout.as_secs() as _,
            tv_usec: timeout.subsec_micros() as _,
        };
        let ready = libc::select(
            highest + 1,
            &mut read_set,
            &mut write_set,
            std::ptr::null_mut(),
            &mut limit,
        );
        if ready < 0 {
            let error = last_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok((false, false))
            } else {
                Err(error)
            };
        }
        Ok((
            read.is_some_and(|fd| libc::FD_ISSET(fd, &read_set)),
            write.is_some_and(|fd| libc::FD_ISSET(fd, &write_set)),
        ))
    }
}

/// Reads a descriptor with two extra behaviours the masking stream relies on:
///
/// - after the child has exited and the descriptor is drained, it reports EOF
///   even if a grandchild still holds the other end open;
/// - when `idle` is set and no byte arrives for that long, it returns
///   `ErrorKind::TimedOut`, which `stream_mask` reads as "release the held-back
///   tail".
pub struct PollReader {
    fd: OwnedFd,
    idle: Option<Duration>,
    done: Arc<AtomicBool>,
}

impl PollReader {
    pub fn new(fd: OwnedFd, idle: Option<Duration>, done: Arc<AtomicBool>) -> PollReader {
        PollReader { fd, idle, done }
    }
}

impl Read for PollReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let raw = self.fd.as_raw_fd();
        let mut waited = Duration::ZERO;
        loop {
            let slice = match self.idle {
                Some(idle) => idle.saturating_sub(waited).min(TICK),
                None => TICK,
            };
            let (readable, _) = wait(Some(raw), None, slice.max(Duration::from_millis(1)))?;
            if readable {
                let count = unsafe { libc::read(raw, buf.as_mut_ptr().cast(), buf.len()) };
                if count >= 0 {
                    return Ok(count as usize);
                }
                let error = last_error();
                match error.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => continue,
                    // Linux reports a closed pty slave as EIO.
                    _ if error.raw_os_error() == Some(libc::EIO) => return Ok(0),
                    _ => return Err(error),
                }
            }
            if self.done.load(Ordering::Acquire) {
                return Ok(0);
            }
            waited += slice;
            if self.idle.is_some_and(|idle| waited >= idle) {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
    }
}

/// A child attached to a fresh pty, with the caller's terminal in raw mode.
pub struct Session {
    child: Child,
    master: OwnedFd,
    last_size: Option<libc::winsize>,
    done: Arc<AtomicBool>,
    // Declared last so the terminal is restored after everything else is gone.
    _raw: RawMode,
}

impl Session {
    /// Spawn `command` on a new pty sized like the caller's terminal. The
    /// caller must have checked [`caller_is_terminal`].
    pub fn start(mut command: Command) -> io::Result<Session> {
        let mut term: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut term) } != 0 {
            return Err(last_error());
        }
        let saved = term;
        let size = window_size(0);
        let mut size_for_pty = size.unwrap_or(unsafe { std::mem::zeroed() });

        let (mut master_fd, mut slave_fd) = (-1, -1);
        let opened = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                // Raw pointers: macOS declares these `*mut`, Linux `*const`.
                &raw mut term,
                &raw mut size_for_pty,
            )
        };
        if opened != 0 {
            return Err(last_error());
        }
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };
        set_cloexec(master.as_raw_fd())?;
        set_cloexec(slave.as_raw_fd())?;

        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // New session, with the pty as its controlling terminal: job control
        // and `/dev/tty` inside the child then refer to the masked pty.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(last_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(last_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        // Dropping the command closes the slave descriptors held for the child.
        drop(command);

        set_nonblocking(master.as_raw_fd())?;
        let raw = RawMode::enter(saved)?;
        Ok(Session {
            child,
            master,
            last_size: size,
            done: Arc::new(AtomicBool::new(false)),
            _raw: raw,
        })
    }

    /// A reader for the child's output (stdout and stderr merged).
    pub fn output_reader(&self, idle: Option<Duration>) -> io::Result<PollReader> {
        Ok(PollReader::new(
            self.master.try_clone()?,
            idle,
            Arc::clone(&self.done),
        ))
    }

    /// Tell the output reader to stop once the master is drained.
    pub fn finish_output(&self) {
        self.done.store(true, Ordering::Release);
    }

    fn sync_window(&mut self) {
        let Some(current) = window_size(0) else {
            return;
        };
        if self
            .last_size
            .as_ref()
            .is_some_and(|last| same_size(last, &current))
        {
            return;
        }
        self.last_size = Some(current);
        // The kernel raises SIGWINCH in the pty's foreground process group.
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &current) };
    }

    fn write_pending(&self, pending: &mut Vec<u8>) {
        let count = unsafe {
            libc::write(
                self.master.as_raw_fd(),
                pending.as_ptr().cast(),
                pending.len(),
            )
        };
        if count > 0 {
            pending.drain(..count as usize);
        }
    }

    /// Forward keyboard input and window-size changes until the child exits.
    pub fn pump(&mut self) -> io::Result<ExitStatus> {
        let handler = note_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        unsafe {
            libc::signal(libc::SIGTERM, handler);
            libc::signal(libc::SIGHUP, handler);
        }
        let mut pending: Vec<u8> = Vec::new();
        let mut stdin_open = true;
        let mut chunk = [0u8; 8192];
        let result = loop {
            self.sync_window();
            let signal = PENDING_SIGNAL.swap(0, Ordering::SeqCst);
            if signal != 0 {
                unsafe { libc::kill(self.child.id() as libc::pid_t, signal) };
            }
            match self.child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
            // Read at most one chunk ahead so a stalled child cannot make the
            // pending buffer grow without bound.
            let read_stdin = stdin_open && pending.is_empty();
            let write_master = !pending.is_empty();
            let (readable, writable) = match wait(
                read_stdin.then_some(0),
                write_master.then(|| self.master.as_raw_fd()),
                TICK,
            ) {
                Ok(ready) => ready,
                Err(error) => break Err(error),
            };
            if readable {
                let count = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
                if count > 0 {
                    pending.extend_from_slice(&chunk[..count as usize]);
                    self.write_pending(&mut pending);
                } else if count == 0 {
                    stdin_open = false;
                }
            } else if writable {
                self.write_pending(&mut pending);
            }
        };
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGHUP, libc::SIG_DFL);
        }
        result
    }
}
