//! Connections by TCP or TLS that carry something else than HTTP: the servers of video calls (TURN). The same names, trust,
//! policies for addresses, proxy and limits hold as for all others.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Arc;

use rustls::pki_types::ServerName;
use rustls::ClientConnection;

use crate::address::AddressPolicy;
use crate::client::Client;
use crate::conn::{dial, ConnPermit};
use crate::NetError;

/// Bytes that wait to be sent at most.
const WAITING: usize = 512 << 10;

/// An open connection. Only [`Client::stream`] waits.
pub struct ByteStream {
    tcp: TcpStream,
    tls: Option<ClientConnection>,
    /// As it goes over the network.
    waiting: Vec<u8>,
    /// Bytes that were given before the end of the handshake.
    early: usize,
    closed: bool,
    _permit: ConnPermit,
}

impl Client {
    /// Connects to a host, which may take until the timeout of the client. A handshake of TLS goes on while the stream is
    /// read and sent to; one that fails ends it.
    pub fn stream(&self, host: &str, port: u16, tls: bool, addresses: AddressPolicy) -> Result<ByteStream, NetError> {
        let name = if host.contains(':') { format!("[{host}]") } else { host.to_owned() };
        let scheme = if tls { "https" } else { "http" };
        let uri: http::Uri = format!("{scheme}://{name}:{port}/").parse().map_err(|_| NetError::InvalidUrl(host.to_owned()))?;
        let dialed = dial(&self.net.dial_env(), &format!("stream://{name}:{port}"), &uri, addresses)?;
        let failed = |why: String| NetError::Connect(why);
        dialed.stream.set_nonblocking(true).map_err(|e| failed(e.to_string()))?;
        let tls = if tls {
            let mut config = (*self.net.tls.config().map_err(|e| failed(e.to_string()))?).clone();
            // It is not HTTP.
            config.alpn_protocols.clear();
            let name = ServerName::try_from(host.to_owned()).map_err(|_| NetError::InvalidUrl(host.to_owned()))?;
            let mut tls = ClientConnection::new(Arc::new(config), name).map_err(|e| failed(e.to_string()))?;
            // It is counted here.
            tls.set_buffer_limit(None);
            Some(tls)
        } else {
            None
        };
        let mut stream = ByteStream { tcp: dialed.stream, tls, waiting: Vec::new(), early: 0, closed: false, _permit: dialed.permit };
        stream.flush().map_err(|e| failed(e.to_string()))?;
        Ok(stream)
    }
}

impl ByteStream {
    /// What has come, empty if that is nothing. An error if it is over. Nothing that was read stays behind.
    pub fn read(&mut self) -> io::Result<Vec<u8>> {
        if self.closed { return Err(io::ErrorKind::UnexpectedEof.into()); }
        let mut buffer = [0; 16 << 10];
        let mut bytes = match self.tcp.read(&mut buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => buffer.get(..n).unwrap_or_default(),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let Some(tls) = &mut self.tls else { return Ok(bytes.to_vec()) };
        let mut all = Vec::new();
        while !bytes.is_empty() {
            let consumed = tls.read_tls(&mut bytes)?;
            let state = tls.process_new_packets().map_err(io::Error::other)?;
            let start = all.len();
            all.resize(start + state.plaintext_bytes_to_read(), 0);
            if let Some(place) = all.get_mut(start..) {
                tls.reader().read_exact(place)?;
            }
            if consumed == 0 || state.peer_has_closed() {
                self.closed = true;
                // Wake the poller even if this was the last read in its batch.
                let _ = self.tcp.shutdown(std::net::Shutdown::Read);
                return if all.is_empty() { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(all) };
            }
        }
        self.flush()?;
        // Empty after a part of the handshake as well. If the network has more, the file can still be read.
        Ok(all)
    }

    /// Sends this and what waits, as far as the network takes it. What is too much is left out as a whole.
    pub fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.closed { return Err(io::ErrorKind::BrokenPipe.into()); }
        if self.tls.as_ref().is_some_and(|tls| tls.is_handshaking()) {
            self.early = self.early.saturating_add(bytes.len());
        } else {
            self.early = 0;
        }
        if self.waiting.len().max(self.early).saturating_add(bytes.len()) <= WAITING {
            match &mut self.tls {
                Some(tls) => tls.writer().write_all(bytes)?,
                None => self.waiting.extend_from_slice(bytes),
            }
        }
        self.flush()
    }

    /// Whether something waits to be sent.
    pub fn is_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(tls) = &mut self.tls {
            while tls.wants_write() {
                tls.write_tls(&mut self.waiting)?;
            }
        }
        let mut sent = 0;
        while let Some(rest) = self.waiting.get(sent..).filter(|r| !r.is_empty()) {
            match self.tcp.write(rest) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        self.waiting.drain(..sent);
        Ok(())
    }
}

impl AsFd for ByteStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.tcp.as_fd()
    }
}
