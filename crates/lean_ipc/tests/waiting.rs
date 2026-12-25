//! A wait that can be given up.

use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use lean_ipc::{connect, LinkError, Role, Welcome, PROTOCOL};

#[test]
fn a_wait_ends_when_it_is_not_wanted() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (_port, mut from) = connect(ours, Duration::from_secs(5)).unwrap();
    let (other, _) = connect(theirs, Duration::from_secs(5)).unwrap();
    let welcome = Welcome {
        protocol: PROTOCOL,
        build: 1,
        role: Role::Page,
        instance: 7,
    };
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        other.send(0, &welcome).unwrap();
        other
    });
    let end = Instant::now() + Duration::from_secs(30);
    let got = from.next_while::<Welcome>(end, || true).unwrap().unwrap();
    assert_eq!(got.message.instance, 7);
    let _other = sender.join().unwrap();
    let mut looks = 0;
    let late = from.next_while::<Welcome>(end, || {
        looks += 1;
        looks < 3
    });
    assert!(matches!(late, Err(LinkError::Late)));
    assert!(Instant::now() < end);
}
