//! The WebSockets of a page that has no network: the browser has the
//! connections, and the page names each by a number of its own, which is what
//! every message here is about.
//!
//! ```text
//! page process                          browser
//!   Open --------------------------->
//!            <------------------------   Opened | Failed
//!   Part ... ----------------------->
//!            <------------------------   Left, when some of it has gone out
//!            <------------------------   Part ..., as long as there is room
//!   Read --------------------------->   there is room again
//!   Close -------------------------->
//!            <------------------------   Closed | Failed, the last word
//!   Drop --------------------------->   at any time, no answer
//! ```
//!
//! The page says where it wants to connect. Its origin, its cookies and what
//! its policies allow are known to the browser.

use crate::want::MAX_URL;
use crate::wire::{Fault, Reader, Writer};

/// Longest message of a socket, in all of its parts.
pub const MAX_MESSAGE: usize = 16 << 20;
/// Longest part.
pub const MAX_PART: usize = 64 << 10;
/// Bytes that the browser sends before the page has read any, more or less.
pub const WINDOW: usize = 1 << 20;
/// What each message counts on top.
pub const EACH: usize = 64;
/// Most subprotocols, and the longest name of one.
pub const MAX_PROTOCOLS: usize = 64;
/// See [`MAX_PROTOCOLS`].
pub const MAX_PROTOCOL: usize = 1024;
/// Longest reason of a closing frame, by RFC 6455.
const MAX_REASON: usize = 123;
/// Longest explanation of a failure, and list of extensions.
const MAX_TEXT: usize = 1024;

/// What a page wants of a socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SocketAct {
    /// Connect.
    Open {
        /// `ws:` or `wss:`.
        url: String,
        /// The subprotocols that are offered.
        protocols: Vec<String>,
        /// Which document of the process wants it.
        document: u32,
    },
    /// A part of a message to be sent.
    Part {
        /// Not text.
        binary: bool,
        /// The message ends here.
        last: bool,
        /// The bytes; text is cut anywhere.
        bytes: Vec<u8>,
    },
    /// Script has taken so many bytes, with [`EACH`] for every message.
    Read(u32),
    /// Begin to close.
    Close {
        /// The code, if script has named one.
        code: Option<u16>,
        /// The reason.
        reason: String,
    },
    /// Nobody wants it any more.
    Drop,
}

/// What becomes of a socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SocketNews {
    /// It is open.
    Opened {
        /// The subprotocol that the server has chosen.
        protocol: String,
        /// The extensions.
        extensions: String,
    },
    /// A part of a message.
    Part {
        /// Not text.
        binary: bool,
        /// The message ends here.
        last: bool,
        /// The bytes; text is cut anywhere.
        bytes: Vec<u8>,
    },
    /// So many bytes of all that was ever sent have left.
    Left(u64),
    /// It has failed, or was never opened.
    Failed(String),
    /// It was closed properly.
    Closed {
        /// The code of the server; 1005 without one.
        code: u16,
        /// Its reason.
        reason: String,
    },
}

fn cut(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

fn text(from: &mut Reader<'_>, max: usize) -> Result<String, Fault> {
    from.text(max, "text of a socket").map(str::to_owned)
}

fn part_out(to: &mut Writer, binary: bool, last: bool, bytes: &[u8]) {
    to.bool(binary);
    to.bool(last);
    to.bytes(bytes);
}

fn part_in(from: &mut Reader<'_>) -> Result<(bool, bool, Vec<u8>), Fault> {
    let (binary, last) = (from.bool()?, from.bool()?);
    let bytes = from.bytes(MAX_PART, "part of a message")?.to_vec();
    // Else one could go on without end.
    if bytes.is_empty() && !last {
        return Err(Fault::Value("empty part"));
    }
    Ok((binary, last, bytes))
}

impl SocketAct {
    /// Longest body.
    pub const MAX: usize = MAX_URL + MAX_PROTOCOLS * (MAX_PROTOCOL + 4) + 64;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            SocketAct::Open { url, protocols, document } => {
                to.u8(0);
                to.text(url);
                to.list(protocols, |to, p| to.text(p));
                to.u32(*document);
            }
            SocketAct::Part { binary, last, bytes } => {
                to.u8(1);
                part_out(to, *binary, *last, bytes);
            }
            SocketAct::Read(bytes) => {
                to.u8(2);
                to.u32(*bytes);
            }
            SocketAct::Close { code, reason } => {
                to.u8(3);
                to.option(*code, Writer::u16);
                to.text(cut(reason, MAX_REASON));
            }
            SocketAct::Drop => to.u8(4),
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<SocketAct, Fault> {
        Ok(match from.u8()? {
            0 => SocketAct::Open {
                url: text(from, MAX_URL)?,
                protocols: from.list(MAX_PROTOCOLS, "protocols", |from| text(from, MAX_PROTOCOL))?,
                document: from.u32()?,
            },
            1 => {
                let (binary, last, bytes) = part_in(from)?;
                SocketAct::Part { binary, last, bytes }
            }
            2 => SocketAct::Read(from.u32()?),
            3 => SocketAct::Close { code: from.option(Reader::u16)?, reason: text(from, MAX_REASON)? },
            4 => SocketAct::Drop,
            _ => return Err(Fault::Value("socket")),
        })
    }
}

impl SocketNews {
    /// Longest body.
    pub const MAX: usize = MAX_PART + 64;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            SocketNews::Opened { protocol, extensions } => {
                to.u8(0);
                to.text(cut(protocol, MAX_PROTOCOL));
                to.text(cut(extensions, MAX_TEXT));
            }
            SocketNews::Part { binary, last, bytes } => {
                to.u8(1);
                part_out(to, *binary, *last, bytes);
            }
            SocketNews::Left(bytes) => {
                to.u8(2);
                to.u64(*bytes);
            }
            SocketNews::Failed(why) => {
                to.u8(3);
                to.text(cut(why, MAX_TEXT));
            }
            SocketNews::Closed { code, reason } => {
                to.u8(4);
                to.u16(*code);
                to.text(cut(reason, MAX_REASON));
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<SocketNews, Fault> {
        Ok(match from.u8()? {
            0 => SocketNews::Opened { protocol: text(from, MAX_PROTOCOL)?, extensions: text(from, MAX_TEXT)? },
            1 => {
                let (binary, last, bytes) = part_in(from)?;
                SocketNews::Part { binary, last, bytes }
            }
            2 => SocketNews::Left(from.u64()?),
            3 => SocketNews::Failed(text(from, MAX_TEXT)?),
            4 => SocketNews::Closed { code: from.u16()?, reason: text(from, MAX_REASON)? },
            _ => return Err(Fault::Value("news of a socket")),
        })
    }
}
