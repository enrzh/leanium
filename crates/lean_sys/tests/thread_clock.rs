//! The CPU time of a thread as others see it.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use lean_sys::ThreadClock;

const WAIT: Duration = Duration::from_secs(60);

fn is_shared<T: Send + Sync + 'static>() {}

/// Spins until the calling thread has used this much more.
fn use_up(time: Duration) {
    let clock = ThreadClock::current();
    let (from, began) = (clock.time().unwrap(), Instant::now());
    while clock.time().unwrap() - from < time {
        assert!(began.elapsed() < WAIT, "the time of a busy thread does not grow");
        std::hint::spin_loop();
    }
}

#[test]
fn a_busy_thread_is_seen_from_outside() {
    is_shared::<ThreadClock>();
    let stop = AtomicBool::new(false);
    thread::scope(|s| {
        let (tell, told) = channel();
        s.spawn(|| {
            let tell = tell;
            tell.send(ThreadClock::current()).unwrap();
            while !stop.load(Ordering::Relaxed) {
                std::hint::spin_loop();
            }
        });
        let clock = told.recv().unwrap();
        let (began, mut last) = (Instant::now(), clock.time().unwrap());
        let end = last + Duration::from_millis(50);
        while last < end && began.elapsed() < WAIT {
            thread::sleep(Duration::from_millis(1));
            let now = clock.time().unwrap();
            assert!(now >= last, "it went back");
            last = now;
        }
        stop.store(true, Ordering::Relaxed);
        assert!(last >= end, "{last:?} after {:?}", began.elapsed());
    });
}

#[test]
fn a_thread_that_waits_uses_nothing() {
    let (tell, told) = channel();
    let (end, ended) = channel::<()>();
    let thread = thread::spawn(move || {
        use_up(Duration::from_millis(5));
        tell.send(ThreadClock::current()).unwrap();
        let _ = ended.recv();
    });
    let clock = told.recv().unwrap();
    // Until it waits.
    thread::sleep(Duration::from_millis(100));
    let before = clock.time().unwrap();
    assert!(before >= Duration::from_millis(5));
    use_up(Duration::from_millis(100));
    let used = clock.time().unwrap() - before;
    assert!(used < Duration::from_millis(20), "{used:?}");
    drop(end);
    thread.join().unwrap();
}

#[test]
fn a_thread_that_has_ended_has_no_time() {
    let mut clocks = Vec::new();
    for _ in 0..300 {
        let clock = thread::spawn(|| {
            let clock = ThreadClock::current();
            assert!(clock.time().is_some());
            clock
        });
        clocks.push(clock.join().unwrap());
        assert_eq!(clocks.last().unwrap().time(), None);
    }
    // Others have their numbers now.
    let (end, ended) = channel::<()>();
    let ended = std::sync::Arc::new(std::sync::Mutex::new(ended));
    let threads: Vec<_> = (0..50)
        .map(|_| {
            let ended = ended.clone();
            thread::spawn(move || ended.lock().unwrap().recv().is_err())
        })
        .collect();
    assert!(clocks.iter().all(|c| c.time().is_none()));
    drop(end);
    threads.into_iter().for_each(|t| assert!(t.join().unwrap()));
    assert!(ThreadClock::current().time().is_some());
}

#[test]
fn the_end_may_come_while_others_ask() {
    for _ in 0..200 {
        let (tell, told) = channel();
        let thread = thread::spawn(move || tell.send(std::sync::Arc::new(ThreadClock::current())).unwrap());
        let clock = told.recv().unwrap();
        let asking: Vec<_> = (0..3)
            .map(|_| {
                let clock = clock.clone();
                thread::spawn(move || {
                    let began = Instant::now();
                    while clock.time().is_some() {
                        assert!(began.elapsed() < WAIT);
                    }
                    // It does not come back.
                    assert_eq!(clock.time(), None);
                })
            })
            .collect();
        thread.join().unwrap();
        asking.into_iter().for_each(|t| t.join().unwrap());
    }
}

/// References to the port of the calling thread, and all ports of the process.
#[cfg(target_os = "macos")]
fn ports() -> (u32, u32) {
    use std::ptr::null_mut;
    const SEND: u32 = 0;
    extern "C" {
        static mach_task_self_: u32;
        fn mach_thread_self() -> u32;
        fn mach_port_get_refs(task: u32, name: u32, right: u32, refs: *mut u32) -> i32;
        fn mach_port_deallocate(task: u32, name: u32) -> i32;
        fn mach_port_names(task: u32, names: *mut *mut u32, count: *mut u32, types: *mut *mut u32, more: *mut u32) -> i32;
        fn vm_deallocate(task: u32, at: usize, size: usize) -> i32;
    }
    let (mut refs, mut names, mut types) = (0, null_mut(), null_mut());
    let (mut count, mut more) = (0, 0);
    // SAFETY: the pointers are to variables of the right types; the reference
    // and the two lists, which are ours, are given back once.
    unsafe {
        let me = mach_thread_self();
        assert_eq!(mach_port_get_refs(mach_task_self_, me, SEND, &mut refs), 0);
        mach_port_deallocate(mach_task_self_, me);
        assert_eq!(mach_port_names(mach_task_self_, &mut names, &mut count, &mut types, &mut more), 0);
        vm_deallocate(mach_task_self_, names as usize, count as usize * 4);
        vm_deallocate(mach_task_self_, types as usize, more as usize * 4);
    }
    (refs, count)
}

#[cfg(target_os = "macos")]
#[test]
fn clocks_leave_no_ports() {
    let before = ports();
    for _ in 0..10_000 {
        assert!(ThreadClock::current().time().is_some());
    }
    assert_eq!(ports().0, before.0);
    let held: Vec<_> = (0..100).map(|_| ThreadClock::current()).collect();
    assert_eq!(ports().0, before.0 + 100);
    drop(held);
    assert_eq!(ports().0, before.0);
    // Clocks of threads that have ended hold their names until they are dropped.
    let ended: Vec<_> = (0..1000).map(|_| thread::spawn(ThreadClock::current).join().unwrap()).collect();
    assert!(ports().1 >= before.1 + 900);
    drop(ended);
    // Other tests in this program have a few threads.
    assert!(ports().1 < before.1 + 200, "{} ports before, {} now", before.1, ports().1);
}
