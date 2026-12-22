use std::io::{self, BufRead};

const INTERRUPT: u8 = 0x03;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Typed {
    Line(Vec<u8>),
    Interrupted,
}

fn line_from(reader: &mut impl BufRead) -> io::Result<Typed> {
    let mut line = Vec::new();
    loop {
        let buffered = reader.fill_buf()?;
        if buffered.is_empty() {
            return Ok(Typed::Line(line));
        }
        let end = buffered
            .iter()
            .position(|byte| matches!(*byte, b'\n' | INTERRUPT));
        let used = end.map_or(buffered.len(), |end| end.saturating_add(1));
        let last = buffered.iter().take(used).next_back().copied();
        line.extend(buffered.iter().take(end.unwrap_or(used)));
        reader.consume(used);
        if end.is_some() {
            return Ok(if last == Some(INTERRUPT) {
                Typed::Interrupted
            } else {
                Typed::Line(line)
            });
        }
    }
}

#[cfg(unix)]
pub(crate) const CAN_HIDE: bool = true;
#[cfg(not(unix))]
pub(crate) const CAN_HIDE: bool = false;

#[cfg(unix)]
#[derive(Debug)]
struct Unechoed {
    before: rustix::termios::Termios,
}

#[cfg(unix)]
impl Unechoed {
    // Ctrl+C arrives as a byte that ends the line, so the terminal always gets its echo back.
    fn start() -> io::Result<Self> {
        use std::ops::IndexMut;

        use rustix::termios::{
            LocalModes, OptionalActions, SpecialCodeIndex, tcgetattr, tcsetattr,
        };
        let before = tcgetattr(io::stdin())?;
        let mut hidden = before.clone();
        hidden
            .local_modes
            .remove(LocalModes::ECHO | LocalModes::ECHONL | LocalModes::ISIG);
        *hidden.special_codes.index_mut(SpecialCodeIndex::VEOL) = INTERRUPT;
        tcsetattr(io::stdin(), OptionalActions::Flush, &hidden)?;
        Ok(Self { before })
    }
}

#[cfg(unix)]
impl Drop for Unechoed {
    fn drop(&mut self) {
        let _ = rustix::termios::tcsetattr(
            io::stdin(),
            rustix::termios::OptionalActions::Now,
            &self.before,
        );
    }
}

/// Reads one line from the terminal and shows none of it.
#[cfg(unix)]
pub(crate) fn read_line() -> io::Result<Typed> {
    let _unechoed = Unechoed::start()?;
    line_from(&mut io::stdin().lock())
}

#[cfg(not(unix))]
pub(crate) fn read_line() -> io::Result<Typed> {
    line_from(&mut io::stdin().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_ends_at_enter_and_ctrl_c_ends_the_prompt() {
        let read = |typed: &[u8]| line_from(&mut io::BufReader::with_capacity(4, typed));
        assert_eq!(
            read(b"abcdefgh\nmore").expect("line"),
            Typed::Line(b"abcdefgh".to_vec())
        );
        assert_eq!(read(b"abcdef\x03").expect("stop"), Typed::Interrupted);
        assert_eq!(
            read(b"no newline").expect("line"),
            Typed::Line(b"no newline".to_vec())
        );
        assert_eq!(read(b"").expect("line"), Typed::Line(Vec::new()));
    }
}
