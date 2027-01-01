//! Terminal geometry of the invoking terminal.

use std::os::fd::RawFd;

use crate::session::manifest::TerminalSize;

/// Reads a terminal's current character-cell geometry.
///
/// The same function supplies the child's initial PTY size and every attach or
/// resize message. Keeping that platform query here prevents creation and
/// attachment from quietly disagreeing about what the iTerm window looks like.
pub fn terminal_size(fd: RawFd) -> TerminalSize {
    match latchd::pty::size_of(fd) {
        Ok((cols, rows)) if cols > 0 && rows > 0 => TerminalSize { cols, rows },
        _ => TerminalSize { cols: 80, rows: 24 },
    }
}
