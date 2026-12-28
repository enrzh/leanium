//! Where this computer is, as the system knows it.

/// A place on the earth.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    /// In degrees.
    pub latitude: f64,
    /// In degrees.
    pub longitude: f64,
    /// How far from there it may be, in metres.
    pub accuracy: f64,
    /// In metres above the sea, and how wrong that may be.
    pub altitude: Option<(f64, f64)>,
    /// In degrees from north.
    pub heading: Option<f64>,
    /// In metres per second.
    pub speed: Option<f64>,
    /// When that was, in milliseconds since 1970.
    pub at: f64,
}

/// Finds out where this computer is, once. The system asks the user the first time, for this
/// program as a whole. `tell` is called later on this thread, which has to be the main one with
/// its run loop, with `None` on failure or timeout. False if unavailable or full.
pub fn locate(tell: impl FnOnce(Option<Place>) + 'static) -> bool {
    imp::locate(Box::new(tell))
}

type Tell = Box<dyn FnOnce(Option<Place>)>;

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn locate(_tell: super::Tell) -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::ffi::{c_void, CStr};
    use std::time::{Duration, Instant};

    use objc2::encode::{Encode, Encoding};
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
    use objc2::{msg_send, sel, MainThreadMarker};

    use super::{Place, Tell};

    /// `CLLocationCoordinate2D`
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Coordinate {
        latitude: f64,
        longitude: f64,
    }

    // SAFETY: the struct has this layout and this name in Objective-C.
    unsafe impl Encode for Coordinate {
        const ENCODING: Encoding = Encoding::Struct("CLLocationCoordinate2D", &[f64::ENCODING, f64::ENCODING]);
    }

    // A single outstanding timer covers the current batch, even when many
    // short requests finish before it fires.
    #[derive(Default)]
    struct Batch {
        waiting: Vec<(Instant, Tell)>,
        armed: bool,
    }

    impl Batch {
        fn add(&mut self, tell: Tell, now: Instant) -> Option<bool> {
            if self.waiting.len() >= 256 { return None; }
            let first = self.waiting.is_empty();
            self.waiting.push((now + Duration::from_secs(60), tell));
            Some(first)
        }

        fn due(&mut self, now: Instant) -> Vec<Tell> {
            let count = self.waiting.partition_point(|(until, _)| *until <= now);
            self.waiting.drain(..count).map(|(_, tell)| tell).collect()
        }
    }

    #[test]
    fn later_requests_keep_their_own_minute() {
        let now = Instant::now();
        let mut batch = Batch::default();
        assert_eq!(batch.add(Box::new(|_| {}), now), Some(true));
        for _ in 1..256 {
            assert_eq!(batch.add(Box::new(|_| {}), now + Duration::from_secs(59)), Some(false));
        }
        assert!(batch.add(Box::new(|_| {}), now + Duration::from_secs(59)).is_none());
        assert_eq!(batch.due(now + Duration::from_secs(60)).len(), 1);
        assert!(batch.due(now + Duration::from_secs(118)).is_empty());
        assert_eq!(batch.due(now + Duration::from_secs(119)).len(), 255);
    }

    extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_time(when: u64, delta: i64) -> u64;
        fn dispatch_after_f(when: u64, queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    }

    fn arm(batch: &mut Batch) {
        let Some((until, _)) = batch.waiting.first().filter(|_| !batch.armed) else { return };
        batch.armed = true;
        let delay = until.saturating_duration_since(Instant::now()).as_nanos() as i64;
        // SAFETY: relative to DISPATCH_TIME_NOW, main queue, no context.
        unsafe { dispatch_after_f(dispatch_time(0, delay), &raw const _dispatch_main_q, std::ptr::null_mut(), timeout) };
    }

    extern "C" fn timeout(_: *mut c_void) {
        expire(true);
    }

    // Replace the manager before cancellation, so even synchronous callbacks
    // from the old request cannot reach the surviving waiters.
    fn expire(timer_fired: bool) {
        let expired = FINDER.with_borrow_mut(|f| {
            let f = f.as_mut()?;
            if timer_fired { f.batch.armed = false; }
            let due = f.batch.due(Instant::now());
            arm(&mut f.batch);
            if due.is_empty() { return None; }
            let old = std::mem::replace(&mut f.manager, manager(f.kind));
            Some((old, f.manager.clone(), f.delegate.clone(), due))
        });
        if let Some((old, next, delegate, due)) = expired {
            // SAFETY: cancels a pending requestLocation on its own thread.
            let () = unsafe { msg_send![&*old, stopUpdatingLocation] };
            // Install the delegate outside the mutable borrow in case of reentry.
            // SAFETY: Finder retains the delegate for the lifetime of the manager.
            let () = unsafe { msg_send![&*next, setDelegate: &*delegate] };
            if current(&*next) { proceed(&next, true); }
            for tell in due { tell(None); }
        }
    }

    struct Finder {
        kind: &'static AnyClass,
        manager: Retained<AnyObject>,
        delegate: Retained<AnyObject>,
        batch: Batch,
    }

    thread_local! {
        static FINDER: RefCell<Option<Finder>> = const { RefCell::new(None) };
    }

    fn current(manager: *const AnyObject) -> bool {
        FINDER.with_borrow(|f| f.as_ref().is_some_and(|f|
            std::ptr::eq(Retained::as_ptr(&f.manager), manager) && !f.batch.waiting.is_empty()))
    }

    fn finish(manager: *const AnyObject, place: Option<Place>) {
        // The timer may still be queued behind this callback.
        if !current(manager) { return; }
        expire(false);
        if !current(manager) { return; }
        let waiting = FINDER.with_borrow_mut(|f| f.as_mut().map(|f| std::mem::take(&mut f.batch.waiting)));
        for (_, tell) in waiting.unwrap_or_default() { tell(place); }
    }

    #[test]
    fn retired_manager_cannot_finish_the_next_lookup() {
        let kind = AnyClass::get(c"NSObject").unwrap();
        // SAFETY: plain objects stand in for manager identities. No location service is used.
        let object = || -> Retained<AnyObject> { unsafe { msg_send![kind, new] } };
        let old = object();
        let mut batch = Batch { armed: true, ..Batch::default() };
        assert_eq!(batch.add(Box::new(|_| panic!("stale result")), Instant::now()), Some(true));
        FINDER.with_borrow_mut(|f| *f = Some(Finder { kind, manager: object(), delegate: object(), batch }));
        finish(&*old, Some(Place::default()));
        let finder = FINDER.with_borrow_mut(Option::take).unwrap();
        assert_eq!(finder.batch.waiting.len(), 1);
    }

    /// Goes on by what the user has told the system.
    fn proceed(manager: &AnyObject, asks: bool) {
        // SAFETY: a getter of an enumeration of 32 bits.
        let status: i32 = unsafe { msg_send![manager, authorizationStatus] };
        match status {
            // SAFETY: methods without arguments; the delegate has what they need.
            0 if asks => unsafe { msg_send![manager, requestWhenInUseAuthorization] },
            0 => {}
            // SAFETY: as above.
            3 | 4 => unsafe { msg_send![manager, requestLocation] },
            _ => finish(manager, None),
        }
    }

    /// `locationManagerDidChangeAuthorization:`, also called for a new manager.
    extern "C-unwind" fn decided(_: *mut AnyObject, _: Sel, manager: *mut AnyObject) {
        let waits = current(manager);
        // SAFETY: the manager lives during the call.
        if let Some(manager) = unsafe { manager.as_ref() }.filter(|_| waits) {
            proceed(manager, false);
        }
    }

    /// `locationManager:didFailWithError:`
    extern "C-unwind" fn failed(_: *mut AnyObject, _: Sel, manager: *mut AnyObject, _: *mut AnyObject) {
        finish(manager, None);
    }

    /// `locationManager:didUpdateLocations:`
    extern "C-unwind" fn found(_: *mut AnyObject, _: Sel, manager: *mut AnyObject, places: *mut AnyObject) {
        // SAFETY: an `NSArray` that lives during the call, or nothing.
        let place = unsafe { places.as_ref() }.and_then(read);
        finish(manager, place);
    }

    /// The newest of an `NSArray` of `CLLocation`.
    fn read(places: &AnyObject) -> Option<Place> {
        // SAFETY: getters that take nothing and return what is named here.
        unsafe {
            let last: Option<Retained<AnyObject>> = msg_send![places, lastObject];
            let last = &*last?;
            let at: Coordinate = msg_send![last, coordinate];
            let accuracy: f64 = msg_send![last, horizontalAccuracy];
            let (altitude, within): (f64, f64) = (msg_send![last, altitude], msg_send![last, verticalAccuracy]);
            let (heading, speed): (f64, f64) = (msg_send![last, course], msg_send![last, speed]);
            let time: Retained<AnyObject> = msg_send![last, timestamp];
            let seconds: f64 = msg_send![&*time, timeIntervalSince1970];
            // What is not known is below 0.
            let known = |v: f64| (v >= 0.0).then_some(v);
            (accuracy >= 0.0).then_some(Place {
                latitude: at.latitude,
                longitude: at.longitude,
                accuracy,
                altitude: known(within).filter(|v| *v > 0.0).map(|within| (altitude, within)),
                heading: known(heading),
                speed: known(speed),
                at: (seconds * 1000.0).round(),
            })
        }
    }

    fn make() -> Option<Finder> {
        const PATH: &CStr = c"/System/Library/Frameworks/CoreLocation.framework/CoreLocation";
        // SAFETY: the path is a C string; the framework is one of the system and is never
        // closed, so its classes stay.
        if unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) }.is_null() {
            return None;
        }
        let kind = AnyClass::get(c"CLLocationManager")?;
        let mut builder = ClassBuilder::new(c"LeaniumPlaceDelegate", AnyClass::get(c"NSObject")?)?;
        // SAFETY: the types are those that `CLLocationManagerDelegate` has for these methods:
        // one object, and two.
        let class = unsafe {
            let one: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) = decided;
            builder.add_method(sel!(locationManagerDidChangeAuthorization:), one);
            let two: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) = failed;
            builder.add_method(sel!(locationManager:didFailWithError:), two);
            let two: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) = found;
            builder.add_method(sel!(locationManager:didUpdateLocations:), two);
            builder.register()
        };
        // SAFETY: a new object of the registered class.
        let delegate: Retained<AnyObject> = unsafe { msg_send![class, new] };
        let manager = manager(kind);
        // SAFETY: Finder retains the delegate for the lifetime of the manager.
        let () = unsafe { msg_send![&*manager, setDelegate: &*delegate] };
        Some(Finder { kind, manager, delegate, batch: Batch::default() })
    }

    fn manager(kind: &AnyClass) -> Retained<AnyObject> {
        // SAFETY: a new location manager on the main thread. Finder keeps the weak delegate alive.
        unsafe {
            let manager: Retained<AnyObject> = msg_send![kind, new];
            let () = msg_send![&*manager, setDesiredAccuracy: 100.0_f64];
            manager
        }
    }

    pub fn locate(tell: Tell) -> bool {
        if MainThreadMarker::new().is_none() {
            return false;
        }
        autoreleasepool(|_| {
            if FINDER.with_borrow(Option::is_none) {
                let new = make();
                FINDER.with_borrow_mut(|f| *f = new);
            }
            expire(false);
            let manager = FINDER.with_borrow_mut(|f| {
                let f = f.as_mut()?;
                let first = f.batch.add(tell, Instant::now())?;
                arm(&mut f.batch);
                Some(first.then(|| f.manager.clone()))
            });
            let Some(manager) = manager else { return false };
            if let Some(manager) = manager {
                proceed(&manager, true);
            }
            true
        })
    }
}
