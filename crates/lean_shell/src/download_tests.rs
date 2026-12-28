use super::*;
use lean_net::create_unique;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;

fn stopped(name: &str, url: &str) -> Kept {
    let (path, mut file, _) = new_part(&std::env::temp_dir()).unwrap();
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
    assert!(Partial::interrupted(kept.clone())
        .reopen()
        .unwrap()
        .is_none());
    assert!(Partial::again(kept.clone()).reopen().unwrap().is_none());
    drop(partial);
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
    fs::rename(&path, &other).unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    let mut link = kept;
    // Even a link to the expected inode must fail.
    link.identity = identity(&file.metadata().unwrap());
    assert!(Partial::interrupted(link.clone())
        .reopen()
        .unwrap()
        .is_none());
    drop(Partial::again(link));
    assert!(path.is_symlink());
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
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
    let mut stale = Partial::interrupted(old);
    assert!(stale.reopen().unwrap().is_none());
    assert!(stale.resume.is_none());
    let mut recovery = Partial::interrupted(record.unwrap());
    assert!(recovery.reopen().unwrap().is_some());
    let recovered = recovery.kept().unwrap();
    recovery.leave();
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

#[test]
fn restored_entries_wait_for_resume_and_recover_length_only_after_a_crash() {
    let kept = stopped("lazy.bin", "http://127.0.0.1/");
    let part = kept.part.as_ref().unwrap();
    let away = part.with_extension("away");
    fs::rename(part, &away).unwrap();
    let mut stopped = Partial::again(kept.clone());
    let mut interrupted = Partial::interrupted(kept.clone());
    assert_eq!(stopped.kept(), Some(kept.clone()));
    assert_eq!(interrupted.kept(), Some(kept.clone()));
    assert!(interrupted.needs_recovery());
    fs::rename(away, part).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(part)
        .unwrap()
        .write_all(b"more")
        .unwrap();
    assert!(stopped.reopen().unwrap().is_some());
    assert_eq!(stopped.resume.as_ref().unwrap().received, 3);
    stopped.leave();
    assert!(interrupted.reopen().unwrap().is_some());
    assert_eq!(interrupted.resume.as_ref().unwrap().received, 7);
    assert!(!interrupted.needs_recovery());
}

#[test]
fn temporary_access_failure_keeps_the_checkpoint_for_retry() {
    use std::os::unix::fs::PermissionsExt;
    let kept = stopped("retry.bin", "http://127.0.0.1/");
    let dir = kept.part.as_ref().unwrap().parent().unwrap();
    let original = fs::metadata(dir).unwrap().permissions();
    assert_eq!(original.mode() & 0o777, 0o700);
    // Reject even for a privileged test runner.
    fs::set_permissions(dir, fs::Permissions::from_mode(0o750)).unwrap();
    let error = Partial::interrupted(kept.clone())
        .go_on(
            &Client::new(Default::default()),
            &std::env::temp_dir(),
            CancelHandle::new(),
            |_| panic!("unexpected restart"),
            |_| true,
        )
        .unwrap_err();
    fs::set_permissions(dir, original).unwrap();
    let mut retry = error.partial.unwrap();
    assert_eq!(retry.kept(), Some(kept));
    assert!(retry.needs_recovery());
    assert!(retry.reopen().unwrap().is_some());
}

#[test]
fn swapping_the_folder_cannot_redirect_publication_or_cleanup() {
    let root = std::env::temp_dir().join(crate::session::random_name());
    fs::create_dir(&root).unwrap();
    for publish in [true, false] {
        let (part, mut file, id) = new_part(&root).unwrap();
        file.write_all(b"download").unwrap();
        let (folder, _file, _) = verified(Some(&part), Some(&id)).unwrap().unwrap();
        let private = part.parent().unwrap();
        let moved = private.with_extension("moved");
        fs::rename(private, &moved).unwrap();
        fs::create_dir(private).unwrap();
        fs::write(&part, b"replacement").unwrap();
        if publish {
            fs::write(root.join("a.bin"), b"taken").unwrap();
            let saved = folder.publish(&root, "a.bin").unwrap();
            assert_eq!(saved, root.join("a (1).bin"));
            assert_eq!(fs::read(saved).unwrap(), b"download");
            assert_eq!(fs::read(root.join("a.bin")).unwrap(), b"taken");
        } else {
            folder.discard();
        }
        assert_eq!(fs::read(&part).unwrap(), b"replacement");
        assert!(!moved.join("data.part").exists());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_public_parts_are_left_alone_even_with_a_matching_identity() {
    let (path, file) = create_unique(&std::env::temp_dir(), "lean-public.part").unwrap();
    let id = identity(&file.metadata().unwrap()).unwrap();
    assert!(verified(Some(&path), Some(&id)).unwrap().is_none());
    fs::remove_file(path).unwrap();
}
