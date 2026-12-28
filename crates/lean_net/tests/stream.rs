//! Connections that carry no HTTP, by TCP and by TLS, with servers of this machine.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use lean_net::{AddressPolicy, AddressSpace, ByteStream, Client, ClientConfig};

/// Reads until there are so many bytes. The error of a stream that has ended is `None`.
fn read(stream: &mut ByteStream, count: usize) -> Option<Vec<u8>> {
    let (mut all, end) = (Vec::new(), Instant::now() + Duration::from_secs(10));
    while all.len() < count {
        assert!(Instant::now() < end, "only {} bytes", all.len());
        let some = stream.read().ok()?;
        if some.is_empty() {
            thread::sleep(Duration::from_millis(2));
        }
        if stream.is_waiting() {
            stream.send(&[]).ok()?;
        }
        all.extend(some);
    }
    Some(all)
}

/// Sends back what it gets, in one connection.
fn echo(mut stream: impl Read + Write) {
    let mut buffer = [0; 4096];
    while let Ok(n @ 1..) = stream.read(&mut buffer) {
        if stream.write_all(&buffer[..n]).is_err() {
            return;
        }
        let _ = stream.flush();
    }
}

fn long() -> Vec<u8> {
    (0..100_000u32).map(|i| (i / 7) as u8).collect()
}

#[test]
fn bytes_go_both_ways_by_tcp() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    thread::spawn(move || echo(server.accept().unwrap().0));
    let client = Client::new(ClientConfig::default());
    let mut stream = client.stream("127.0.0.1", port, false, AddressPolicy::Any).unwrap();
    assert_eq!(stream.read().unwrap(), []);
    stream.send(b"hello").unwrap();
    assert_eq!(read(&mut stream, 5).unwrap(), b"hello");
    stream.send(&long()).unwrap();
    assert!(read(&mut stream, 100_000).unwrap() == long());
    // A page of the internet does not reach this machine.
    assert!(client.stream("127.0.0.1", port, false, AddressPolicy::AtLeast(AddressSpace::Public)).is_err());
}

#[test]
fn bytes_go_both_ways_by_tls_only_to_who_is_trusted() {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let root = made.cert.der().to_vec();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
    let config = Arc::new(config.with_no_client_auth().with_single_cert(vec![CertificateDer::from(root.clone())], key).unwrap());
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    thread::spawn(move || {
        for (i, stream) in server.incoming().take(3).enumerate() {
            let connection = rustls::ServerConnection::new(config.clone()).unwrap();
            thread::spawn(move || {
                let mut tls = rustls::StreamOwned::new(connection, stream.unwrap());
                if i != 1 { return echo(tls); }
                tls.read_exact(&mut [0]).unwrap();
                tls.conn.writer().write_all(b"last").unwrap();
                tls.conn.send_close_notify();
                let mut wire = Vec::new();
                while tls.conn.wants_write() { tls.conn.write_tls(&mut wire).unwrap(); }
                wire.extend_from_slice(b"trailing bytes");
                tls.sock.write_all(&wire).unwrap();
            });
        }
    });
    let client = Client::new(ClientConfig { test_root_certs: vec![root], ..ClientConfig::default() });
    let mut stream = client.stream("localhost", port, true, AddressPolicy::Any).unwrap();
    // Before the handshake is done.
    stream.send(b"hello").unwrap();
    assert_eq!(read(&mut stream, 5).unwrap(), b"hello");
    stream.send(&long()).unwrap();
    assert!(read(&mut stream, 100_000).unwrap() == long());
    let mut closing = client.stream("localhost", port, true, AddressPolicy::Any).unwrap();
    closing.send(b"x").unwrap();
    assert_eq!(read(&mut closing, 4).unwrap(), b"last");
    assert_eq!(read(&mut closing, 1), None);
    assert!(closing.send(b"again").is_err());
    let mut stream = Client::new(ClientConfig::default()).stream("localhost", port, true, AddressPolicy::Any).unwrap();
    let _ = stream.send(b"hello");
    assert_eq!(read(&mut stream, 5), None);
}
