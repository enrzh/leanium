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
        waiting: Vec<Tell>,
        until: Option<Instant>,
        armed: bool,
    }

    impl Batch {
        fn add(&mut self, tell: Tell, now: Instant) -> Option<bool> {
            if self.waiting.len() >= 256 { return None; }
            let first = self.waiting.is_empty();
            if first { self.until = Some(now + Duration::from_secs(60)); }
            self.waiting.push(tell);
            Some(first)
        }

        fn take(&mut self) -> Vec<Tell> {
            self.until = None;
            std::mem::take(&mut self.waiting)
        }

        fn expired(&self, now: Instant) -> bool {
            self.until.is_some_and(|until| until <= now)
        }
    }

    #[test]
    fn later_requests_cannot_extend_a_stalled_lookup() {
        let now = Instant::now();
        let mut batch = Batch::default();
        for i in 0..256 {
            assert_eq!(batch.add(Box::new(|_| {}), now + Duration::from_millis(i)), Some(i == 0));
        }
        assert!(batch.add(Box::new(|_| {}), now).is_none());
        let later = now + Duration::from_secs(60);
        assert!(batch.expired(later));
        assert_eq!(batch.take().len(), 256);
        assert_eq!(batch.add(Box::new(|_| {}), later), Some(true));
        assert!(!batch.expired(later));
    }

    extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_time(when: u64, delta: i64) -> u64;
        fn dispatch_after_f(when: u64, queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    }

    fn arm(batch: &mut Batch) {
        let Some(until) = batch.until.filter(|_| !batch.armed) else { return };
        batch.armed = true;
        let delay = until.saturating_duration_since(Instant::now()).as_nanos() as i64;
        // SAFETY: relative to DISPATCH_TIME_NOW, main queue, no context.
        unsafe { dispatch_after_f(dispatch_time(0, delay), &raw const _dispatch_main_q, std::ptr::null_mut(), timeout) };
    }

    extern "C" fn timeout(_: *mut c_void) {
        let expired = FINDER.with_borrow_mut(|f| {
            let f = f.as_mut()?;
            f.batch.armed = false;
            if f.batch.expired(Instant::now()) {
                return Some((f.manager.clone(), f.batch.take()));
            }
            arm(&mut f.batch);
            None
        });
        if let Some((manager, waiting)) = expired {
            // SAFETY: cancels a pending requestLocation on its own thread.
            let () = unsafe { msg_send![&*manager, stopUpdatingLocation] };
            for tell in waiting { tell(None); }
        }
    }

    /// The manager of the system with its delegate, which it does not hold itself, and who
    /// waits. It stays once it is made.
    struct Finder {
        manager: Retained<AnyObject>,
        _delegate: Retained<AnyObject>,
        batch: Batch,
    }

    thread_local! {
        static FINDER: RefCell<Option<Finder>> = const { RefCell::new(None) };
    }

    /// Gives all who wait the answer.
    fn finish(place: Option<Place>) {
        let waiting = FINDER.with_borrow_mut(|f| f.as_mut().map(|f| f.batch.take()));
        // They may ask again.
        for tell in waiting.unwrap_or_default() {
            tell(place);
        }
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
            _ => finish(None),
        }
    }

    /// `locationManagerDidChangeAuthorization:`, also called for a new manager.
    extern "C-unwind" fn decided(_: *mut AnyObject, _: Sel, manager: *mut AnyObject) {
        let waits = FINDER.with_borrow(|f| f.as_ref().is_some_and(|f| !f.batch.waiting.is_empty()));
        // SAFETY: the manager lives during the call.
        if let Some(manager) = unsafe { manager.as_ref() }.filter(|_| waits) {
            proceed(manager, false);
        }
    }

    /// `locationManager:didFailWithError:`
    extern "C-unwind" fn failed(_: *mut AnyObject, _: Sel, _: *mut AnyObject, _: *mut AnyObject) {
        finish(None);
    }

    /// `locationManager:didUpdateLocations:`
    extern "C-unwind" fn found(_: *mut AnyObject, _: Sel, _: *mut AnyObject, places: *mut AnyObject) {
        // SAFETY: an `NSArray` that lives during the call, or nothing.
        let place = unsafe { places.as_ref() }.and_then(read);
        finish(place);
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
        // SAFETY: new objects of these classes, on the main thread. The manager keeps a weak
        // reference to the delegate, which lives as long. The accuracy is a number of metres.
        unsafe {
            let delegate: Retained<AnyObject> = msg_send![class, new];
            let manager: Retained<AnyObject> = msg_send![kind, new];
            let () = msg_send![&*manager, setDesiredAccuracy: 100.0_f64];
            let () = msg_send![&*manager, setDelegate: &*delegate];
            Some(Finder { manager, _delegate: delegate, batch: Batch::default() })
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
