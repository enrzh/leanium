//! With `stay_home` nothing leaves the machine. In a file of its own, as it counts for the whole process.

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lean_call::client::Calls;
use lean_call::words::{News, Order, State};

#[test]
fn a_way_that_leads_elsewhere_is_not_tried() {
    lean_call::names::stay_home();
    let (say, news) = channel();
    let say = Mutex::new(say);
    let calls = Calls::default();
    let call = calls.open(false, false, Arc::new(move |n: News| drop(say.lock().unwrap().send(n)))).unwrap();
    // A name would be looked up, and an address be asked.
    call.send(Order::Named(vec![["stun:stun.example.org".into(), String::new(), String::new()], ["stun:192.0.2.1".into(), String::new(), String::new()]]));
    call.send(Order::Gather);
    // With servers that do not answer this would take half a minute.
    while news.recv_timeout(Duration::from_secs(5)).expect("the end of the ways") != News::Gathered {}
    call.send(Order::Candidate("candidate:1 1 udp 1 192.0.2.1 9 typ host".into()));
    while let Ok(n) = news.recv_timeout(Duration::from_millis(500)) {
        assert_ne!(n, News::State(State::Checking));
    }
}
