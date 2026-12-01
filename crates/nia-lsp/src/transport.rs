// SPDX-License-Identifier: GPL-3.0-or-later
//! Separates stdio framing from JSON-RPC payload validation.

use std::{
    io::{self, BufRead, Read, Write},
    thread::{self, JoinHandle},
};

use crossbeam_channel::{Sender, bounded};
use lsp_server::{Connection, ErrorCode, Message};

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
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid LSP message header");
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if input.take(8192).read_line(&mut line)? == 0 {
            return if length.is_none() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        let header = line.strip_suffix("\r\n").ok_or_else(invalid)?;
        if header.is_empty() {
            return length.map(Some).ok_or_else(invalid);
        }
        let (name, value) = header.split_once(':').ok_or_else(invalid)?;
        if name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err(invalid());
            }
            length = Some(value.trim().parse().map_err(|_| invalid())?);
        }
    }
}
