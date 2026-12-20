//! Terminal setup and teardown. The TUI owns the whole screen: the alternate
//! buffer, raw mode, bracketed paste and the kitty keyboard protocol are all
//! entered here and all left here, on a clean exit, an error or a panic.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ratatui::crossterm::cursor::MoveTo;
use ratatui::crossterm::event::{Event, KeyEventKind};
use ratatui::crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use tokio::sync::mpsc;

use super::keys;
use super::{BannerLine, Tui, View};
use crate::ipc::Incoming;
use crate::tui::theme::Theme;

/// How long the input thread waits for a key before checking again. A key or a resize ends the
/// wait at once; the timeout only bounds how long a hung-up terminal goes unnoticed. crossterm's
/// level-triggered reader spins through the last fraction of a millisecond of every wait (it
/// rounds what is left down to a zero-timeout `poll`), so the wait is long enough for that to
/// cost nothing an idle TUI would notice.
const KEY_POLL: Duration = Duration::from_millis(250);

/// Whether the terminal has hung up, without waiting: its pty master closed (a pane or an ssh
/// connection went away) without a `SIGHUP` reaching kelir, which is what happens when kelir is
/// not the terminal's session leader.
///
/// Two signs, because platforms differ. Linux reports `POLLHUP` on the hung-up tty, checked on
/// stdout: the TUI only starts when stdout is a terminal, while stdin may be a pipe whose writer
/// closed long ago (crossterm then reads `/dev/tty`). macOS's `poll` does not report a tty's
/// hang-up, so the other sign is the one crossterm itself just met: stdin is the terminal,
/// `select` calls it readable, and there is nothing to read, which in raw mode is end-of-file.
#[cfg(unix)]
pub(super) fn hung_up() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: 0,
        revents: 0,
    };
    // SAFETY: one valid `pollfd` on the stack and a zero timeout.
    let ready = unsafe { libc::poll(&raw mut fd, 1, 0) };
    if ready > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return true;
    }
    stdin_at_end()
}

/// stdin is the terminal crossterm reads, it is readable, and it holds no bytes.
#[cfg(unix)]
fn stdin_at_end() -> bool {
    use std::sync::OnceLock;
    static STDIN_TTY: OnceLock<bool> = OnceLock::new();
    // Decided once, while the terminal is alive: a hung-up tty can fail `isatty` itself.
    // SAFETY: `isatty` only inspects the descriptor.
    if !*STDIN_TTY.get_or_init(|| unsafe { libc::isatty(libc::STDIN_FILENO) } == 1) {
        return false;
    }
    // SAFETY: one `fd_set` on the stack holding only stdin, and a zero timeout.
    let readable = unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&raw mut set);
        libc::FD_SET(libc::STDIN_FILENO, &raw mut set);
        let mut zero = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        libc::select(
            libc::STDIN_FILENO + 1,
            &raw mut set,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut zero,
        ) > 0
    };
    if !readable {
        return false;
    }
    let mut pending: libc::c_int = 0;
    // SAFETY: `FIONREAD` writes one int. A hung-up tty may refuse the ioctl outright.
    let asked = unsafe { libc::ioctl(libc::STDIN_FILENO, libc::FIONREAD, &raw mut pending) };
    asked != 0 || pending == 0
}

#[cfg(not(unix))]
pub(super) fn hung_up() -> bool {
    false
}

/// Ask for wheel reporting only: normal tracking (`?1000`) with SGR coordinates
/// (`?1006`). Deliberately not `?1002`/`?1003` (drag and any-motion tracking):
/// those turn every hover into an event and take a pane's own drag-selection
/// away from the terminal. Written as bytes rather than as crossterm commands,
/// whose `EnableMouseCapture` asks for all five modes.
const MOUSE_ON: &[u8] = b"\x1b[?1000h\x1b[?1006h";
const MOUSE_OFF: &[u8] = b"\x1b[?1006l\x1b[?1000l";

/// Turn wheel reporting on. Best effort: a terminal that does not know the
/// modes ignores them and the keys still scroll.
fn mouse_on(stdout: &mut impl Write) {
    let _ = stdout.write_all(MOUSE_ON);
}

/// Restores the terminal on every exit path, including a panic between the
/// setup and the loop. Crossterm's teardown sequences are idempotent, so a
/// normal exit and a panic hook may both run it.
pub struct RestoreGuard;

impl RestoreGuard {
    pub fn new() -> Self {
        Self
    }
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// Set by whichever exit path restores first, so a panic hook and the Drop
/// guard never emit the teardown twice.
static RESTORED: AtomicBool = AtomicBool::new(false);

/// Put the screen back the way a person expects after a full-screen app: a
/// blank screen, one line saying how to come back.
///
/// Called after [`restore`] has left the alternate buffer, so this paints on
/// the shell's own screen. Only the visible rows are cleared: the person's
/// scrollback is theirs, and wiping it (`3J`) to tidy up after a TUI would
/// destroy history they never asked to lose.
pub fn clear_and_hint(session_id: Option<&str>) {
    let mut stdout = std::io::stdout();
    let _ = ratatui::crossterm::execute!(stdout, MoveTo(0, 0), Clear(ClearType::All));
    if let Some(id) = session_id {
        let _ = ratatui::crossterm::execute!(
            stdout,
            ratatui::crossterm::style::Print(format!("resume: kelir tui --resume {id}\r\n"))
        );
    }
    let _ = stdout.flush();
}

/// Leave the alternate screen, raw mode, paste, the mouse and kitty keyboard mode.
pub fn restore() {
    if RESTORED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(MOUSE_OFF);
    let _ = ratatui::crossterm::execute!(
        stdout,
        ratatui::crossterm::event::DisableBracketedPaste,
        ratatui::crossterm::event::PopKeyboardEnhancementFlags,
        LeaveAlternateScreen,
        ratatui::crossterm::cursor::Show,
    );
    let _ = stdout.flush();
    let _ = ratatui::crossterm::terminal::disable_raw_mode();
}

/// Install a panic hook that restores the terminal before the previous hook
/// prints the panic. Called after `try_init`, which installs ratatui's own
/// full-screen restore hook; ours adds paste and keyboard handshake cleanup.
pub fn install_panic_hook(previous: Box<dyn Fn(&std::panic::PanicHookInfo) + Send + Sync>) {
    std::panic::set_hook(Box::new(move |info| {
        restore();
        previous(info);
    }));
}

/// Take the terminal (raw mode, alternate screen, panic hook, keyboard), the
/// event stream and the banner. The caller has already checked stdout is a TTY.
pub fn start(
    events: mpsc::UnboundedReceiver<View>,
    to_tui: mpsc::UnboundedSender<View>,
    verbs: mpsc::UnboundedSender<Incoming>,
    banner: &[BannerLine],
    cap: Option<u32>,
    token: String,
    theme: Theme,
    skills: Vec<crate::tui::complete::SkillInfo>,
) -> std::io::Result<Tui> {
    let (width, height) = ratatui::crossterm::terminal::size().unwrap_or((80, 24));
    // Capture the hook from before ratatui's own one, so teardown happens
    // exactly once: ours chains to the hook that was there first, not to the
    // one `try_init_with_options` installs.
    let previous_hook = std::panic::take_hook();
    // `try_init_with_options` enables raw mode but, unlike `try_init`, does not
    // enter the alternate screen. The TUI paints every row, so without it the
    // app is drawn over the shell's scrollback — and `restore`'s
    // `LeaveAlternateScreen` then hands back a terminal the person never left.
    let mut stdout = std::io::stdout();
    ratatui::crossterm::execute!(stdout, EnterAlternateScreen)?;
    let _ = stdout.flush();
    let terminal = match ratatui::try_init_with_options(ratatui::TerminalOptions {
        viewport: ratatui::Viewport::Fullscreen,
    }) {
        Ok(terminal) => terminal,
        Err(error) => {
            // Raw mode may be on and the alternate buffer is entered: leave
            // both before the caller reports the failure.
            restore();
            return Err(error);
        }
    };
    install_panic_hook(previous_hook);
    keys::push_enhancements(&mut stdout);
    mouse_on(&mut stdout);
    let _ = ratatui::crossterm::execute!(stdout, ratatui::crossterm::event::EnableBracketedPaste);
    let _ = stdout.flush();

    let mut app = super::App::new(width as usize, height as usize, to_tui, verbs, token);
    app.theme = theme;
    app.set_skills(skills);
    for line in banner {
        if line.dim {
            app.push_dim_text(&line.text);
        } else {
            app.push_text(&line.text);
        }
    }
    app.status.limit = cap;

    let (key_tx, key_rx) = mpsc::unbounded_channel::<Event>();
    std::thread::spawn(move || {
        loop {
            match ratatui::crossterm::event::poll(KEY_POLL) {
                Ok(true) => match ratatui::crossterm::event::read() {
                    Ok(event) => {
                        let keep = match &event {
                            Event::Key(key) => key.kind != KeyEventKind::Release,
                            // The wheel only: clicks are reported because the
                            // terminal reports the wheel that way, not because
                            // the TUI wants them.
                            Event::Mouse(mouse) => keys::translate_mouse(*mouse).is_some(),
                            Event::Paste(_) | Event::Resize(_, _) => true,
                            _ => false,
                        };
                        if keep && key_tx.send(event).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                },
                // A timeout, and also all a hung-up terminal ever gives: its tty reads
                // end-of-file for ever, which crossterm's level-triggered reader (the
                // `use-dev-tty` source, see Cargo.toml) reports as no event once the wait is up.
                // Returning drops the sender, the TUI ends and the session ends the way `/quit`
                // ends it, instead of polling a dead terminal for ever.
                Ok(false) if hung_up() => return,
                Ok(false) => {}
                Err(_) => return,
            }
        }
    });

    Ok(Tui {
        app,
        terminal: Some(terminal),
        events,
        keys: key_rx,
        tick: None,
        last_paint: None,
        guard: RestoreGuard::new(),
    })
}
