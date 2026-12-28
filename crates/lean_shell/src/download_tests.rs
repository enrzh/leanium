use super::*;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;

fn stopped(name: &str, url: &str) -> Kept {
    let (path, mut file) = create_unique(&std::env::temp_dir(), name).unwrap();
    file.write_all(b"old").unwrap();
    Kept {
        name: name.into(),
        part: Some(path),
        identity: identity(&file.metadata().unwrap()),
        url: url.into(),
        referrer: None,
        space: None,
        cookies: 0,
        resume: Some(ResumePoint {
            received: 3,
            validator: "\"old\"".into(),
            total: Some(8),
        }),
    }
}

#[test]
fn replacements_are_neither_resumed_nor_removed() {
    let kept = stopped("lean-replaced.part", "http://127.0.0.1/");
    let path = kept.part.clone().unwrap();
    let partial = Partial::again(kept.clone());
    let (other, mut file) = create_unique(&std::env::temp_dir(), "lean-other.part").unwrap();
    file.write_all(b"replacement").unwrap();
    fs::rename(&other, &path).unwrap();
    assert!(kept.clone().after_a_crash().part.is_none());
    assert!(Partial::again(kept.clone()).part.is_none());
    drop(partial);
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
    fs::rename(&path, &other).unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    let mut link = kept;
    // Even a link to the expected inode must fail.
    link.identity = identity(&file.metadata().unwrap());
    assert!(link.clone().after_a_crash().part.is_none());
    drop(Partial::again(link));
    assert!(path.is_symlink());
    fs::remove_file(path).unwrap();
    fs::remove_file(other).unwrap();
}

#[test]
fn crash_during_a_full_restart_uses_only_the_new_validator() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/file", listener.local_addr().unwrap());
    let old = stopped("lean-restart.part", &url);
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        assert!(String::from_utf8(head)
            .unwrap()
            .to_lowercase()
            .contains("if-range: \"old\""));
        stream.write_all(b"HTTP/1.1 200 OK\r\nETag: \"new\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnew").unwrap();
    });
    let mut record = None;
    let client = Client::new(Default::default());
    let stopped = Partial::again(old.clone())
        .go_on(
            &client,
            &std::env::temp_dir(),
            CancelHandle::new(),
            |k| record = Some(k),
            |_| true,
        )
        .unwrap_err();
    server.join().unwrap();
    assert!(old.after_a_crash().resume.is_none());
    let recovered = record.unwrap().after_a_crash();
    assert_eq!(
        recovered.resume,
        Some(ResumePoint {
            received: 3,
            validator: "\"new\"".into(),
            total: Some(8)
        })
    );
    assert_eq!(fs::read(recovered.part.unwrap()).unwrap(), b"new");
    drop(stopped);
}
