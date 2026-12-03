// SPDX-License-Identifier: GPL-3.0-or-later
//! Separates stdio framing from JSON-RPC payload validation.

use std::{
    io::{self, BufRead, Read, Write},
    thread::{self, JoinHandle},
};

use crossbeam_channel::{Sender, bounded};
use lsp_server::{Connection, ErrorCode, Message};

const MAX_HEADER_BYTES: usize = 8 * 1024;

pub(crate) struct IoThreads {
    reader: JoinHandle<io::Result<()>>,
    writer: JoinHandle<io::Result<()>>,
}

impl IoThreads {
    pub(crate) fn join(self, received_exit: bool) -> io::Result<()> {
        // After a failed session the client can still have stdin open.
        if received_exit || self.reader.is_finished() {
            self.reader
                .join()
                .map_err(|_| io::Error::other("Nia stdio reader panicked"))??;
        }
        self.writer
            .join()
            .map_err(|_| io::Error::other("Nia stdio writer panicked"))?
    }
}

pub(crate) fn stdio() -> io::Result<(Connection, IoThreads)> {
    let (incoming, receiver) = bounded(0);
    let (sender, outgoing) = bounded::<Message>(0);
    let writer = thread::Builder::new()
        .name("nia-lsp-writer".into())
        .spawn(move || {
            for message in outgoing {
                message.write(&mut io::stdout().lock())?;
            }
            Ok(())
        })?;
    let reader = thread::Builder::new()
        .name("nia-lsp-reader".into())
        .spawn(move || read_messages(&mut io::stdin().lock(), incoming))?;
    Ok((
        Connection { sender, receiver },
        IoThreads { reader, writer },
    ))
}

fn read_messages(input: &mut impl BufRead, incoming: Sender<Message>) -> io::Result<()> {
    let mut payload = Vec::new();
    while let Some(length) = content_length(input)? {
        payload.clear();
        input.take(length).read_to_end(&mut payload)?;
        if payload.len() as u64 != length {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let message = match serde_json::from_slice::<Message>(&payload) {
            Ok(message) => message,
            Err(_) => {
                let (code, message) =
                    if serde_json::from_slice::<serde::de::IgnoredAny>(&payload).is_ok() {
                        (ErrorCode::InvalidRequest, "Invalid Request")
                    } else {
                        (ErrorCode::ParseError, "Parse error")
                    };
                // lsp_server::Response requires a non-null request ID.
                let body = serde_json::json!({
                    "jsonrpc": "2.0", "id": null,
                    "error": { "code": code as i32, "message": message }
                })
                .to_string();
                let mut output = io::stdout().lock();
                write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
                output.flush()?;
                continue;
            }
        };
        let exit = matches!(&message, Message::Notification(message) if message.method == "exit");
        if incoming.send(message).is_err() || exit {
            break;
        }
    }
    Ok(())
}

fn content_length(input: &mut impl BufRead) -> io::Result<Option<u64>> {
    // An invalid header does not establish the next message boundary. The
    // caller must end the session instead of scanning payload bytes for a
    // string that merely looks like another header.
    let invalid = |reason| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid LSP message header: {reason}"),
        )
    };
    let mut length = None;
    let mut line = String::new();
    let mut consumed = 0;
    loop {
        line.clear();
        let remaining = MAX_HEADER_BYTES.saturating_sub(consumed);
        let read = input.take((remaining + 1) as u64).read_line(&mut line)?;
        if read == 0 {
            return if length.is_none() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        consumed += read;
        if consumed > MAX_HEADER_BYTES {
            return Err(invalid("header exceeds 8192 bytes"));
        }
        let header = line
            .strip_suffix("\r\n")
            .ok_or_else(|| invalid("header lines must end with CRLF"))?;
        if header.is_empty() {
            return length
                .map(Some)
                .ok_or_else(|| invalid("Content-Length is missing"));
        }
        let (name, value) = header
            .split_once(':')
            .ok_or_else(|| invalid("header line has no colon"))?;
        if name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err(invalid("Content-Length is repeated"));
            }
            length = Some(
                value
                    .trim()
                    .parse()
                    .map_err(|_| invalid("Content-Length is not an unsigned integer"))?,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn parses_content_length_among_other_headers() {
        let mut input = Cursor::new(b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 17\r\n\r\nbody");
        assert_eq!(content_length(&mut input).unwrap(), Some(17));
    }

    #[test]
    fn reports_invalid_framing_headers_without_scanning_for_a_new_message() {
        for (header, reason) in [
            ("X-Test: value\r\n\r\n", "Content-Length is missing"),
            (
                "Content-Length: 1\r\nContent-Length: 2\r\n\r\n",
                "Content-Length is repeated",
            ),
            (
                "Content-Length: nope\r\n\r\n",
                "Content-Length is not an unsigned integer",
            ),
            ("Content-Length: 1\n\n", "header lines must end with CRLF"),
        ] {
            let mut input = Cursor::new(header.as_bytes());
            let error = content_length(&mut input).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains(reason), "{error}");
        }
    }

    #[test]
    fn limits_the_complete_header_block() {
        let mut header = vec![b'X'; MAX_HEADER_BYTES];
        header.extend_from_slice(b"\r\n\r\n");
        let mut input = Cursor::new(header);
        let error = content_length(&mut input).unwrap_err();
        assert!(error.to_string().contains("header exceeds 8192 bytes"));
    }

    #[test]
    fn accepts_clean_eof_between_messages() {
        let mut input = Cursor::new(b"");
        assert_eq!(content_length(&mut input).unwrap(), None);
    }
}
