//! `latch mcp`: the MCP server on standard input and output.
//!
//! One JSON-RPC message per line in, one per line out (MCP stdio
//! transport). Standard output carries nothing else; diagnostics go to
//! standard error. The process is trusted as the local user, but it still
//! acts as one destination record, whose grants and session filter apply.

use std::io::{BufRead, Write};

use serde_json::Value;

use super::{
    error_response, Backend, LinkBackend, Server, Session, INVALID_REQUEST, MAX_MESSAGE_BYTES,
    PARSE_ERROR,
};
use crate::session::paths::LatchHome;

/// One line read from the client.
enum Line {
    /// A complete line (without its newline).
    Message(Vec<u8>),
    /// A line longer than the limit; it was read to its end and dropped.
    TooLong,
}

/// Reads one line of at most `max` bytes, consuming an oversized line
/// without keeping it. `None` at end of input.
fn read_line(reader: &mut impl BufRead, max: usize) -> std::io::Result<Option<Line>> {
    let mut line = Vec::new();
    let mut too_long = false;
    let mut read_any = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(if !read_any {
                None
            } else if too_long {
                Some(Line::TooLong)
            } else {
                Some(Line::Message(line))
            });
        }
        read_any = true;
        let (chunk, done) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(end) => (&buffer[..end], Some(end + 1)),
            None => (buffer, None),
        };
        if !too_long {
            if line.len() + chunk.len() > max {
                too_long = true;
                line = Vec::new();
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let consumed = done.unwrap_or(buffer.len());
        reader.consume(consumed);
        if done.is_some() {
            return Ok(Some(if too_long {
                Line::TooLong
            } else {
                Line::Message(line)
            }));
        }
    }
}

fn write(out: &mut impl Write, message: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(message).expect("messages serialize");
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}

/// Serves `server` as `destination` until `input` ends.
pub fn serve<B: Backend>(
    server: &Server<B>,
    destination: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> std::io::Result<()> {
    let mut session = Session::handshake();
    while let Some(line) = read_line(input, MAX_MESSAGE_BYTES)? {
        let reply = match line {
            Line::TooLong => Some(error_response(
                Value::Null,
                INVALID_REQUEST,
                &format!("message longer than {MAX_MESSAGE_BYTES} bytes"),
                None,
            )),
            Line::Message(bytes) => {
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(message) => server.handle(destination, &mut session, message),
                    Err(_) => Some(error_response(
                        Value::Null,
                        PARSE_ERROR,
                        "parse error",
                        None,
                    )),
                }
            }
        };
        if let Some(reply) = reply {
            write(output, &reply)?;
        }
    }
    Ok(())
}

/// `latch mcp --destination <id>`: serves standard input and output until
/// the client closes its end. Returns the process exit status.
pub fn main(home: LatchHome, destination: &str) -> i32 {
    if !crate::attention::store::valid_destination_id(destination) {
        let _ = writeln!(
            std::io::stderr(),
            "latch mcp: `{destination}` is not a destination id; create one with \
             `latch attention destinations add --kind mcp --observe --all-sessions`"
        );
        return 2;
    }
    let server = Server::new(LinkBackend::new(home));
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    match serve(&server, destination, &mut stdin.lock(), &mut stdout.lock()) {
        Ok(()) => 0,
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "latch mcp: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_bounded_and_an_oversized_one_is_skipped_whole() {
        let mut input =
            std::io::Cursor::new([b"short\n".as_slice(), &[b'x'; 40], b"\nnext\nlast"].concat());
        let mut reader = std::io::BufReader::with_capacity(8, &mut input);
        let mut seen = Vec::new();
        while let Some(line) = read_line(&mut reader, 16).unwrap() {
            seen.push(match line {
                Line::Message(bytes) => String::from_utf8(bytes).unwrap(),
                Line::TooLong => "<too long>".to_owned(),
            });
        }
        assert_eq!(seen, ["short", "<too long>", "next", "last"]);
    }
}
