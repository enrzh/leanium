//! A look for a new version: the list, the archive, and the app beside the old one, ready for the
//! next start. Every step is checked before the next one begins.

use std::path::Path;

use crate::archive;
use crate::list::{List, MAX_LIST};
use crate::part::Part;
use crate::place::{App, State};
use crate::Version;

/// Takes an answer of the network, piece by piece. An error ends the request.
pub trait Sink {
    /// The status, and the header `Content-Range`. Not called for one that leads elsewhere.
    ///
    /// # Errors
    ///
    /// If this answer is of no use.
    fn head(&mut self, status: u16, range: Option<&str>) -> Result<(), String>;
    /// The next bytes.
    ///
    /// # Errors
    ///
    /// If they are of no use.
    fn data(&mut self, data: &[u8]) -> Result<(), String>;
}

/// Asks for an address, from the byte `from` on if that is not 0, and gives the answer to the sink.
/// What is asked says nothing of the user.
pub type Net<'a> = &'a dyn Fn(&str, u64, &mut dyn Sink) -> Result<(), String>;

/// What a look needs to know.
pub struct Look<'a> {
    /// Where the list is, and the key it is signed for.
    pub address: &'a str,
    /// See `address`.
    pub key: [u8; 32],
    /// The app that runs, if this is one.
    pub app: Option<&'a App>,
    /// Its version, and that of the system.
    pub running: Version,
    /// See `running`.
    pub os: Version,
    /// The system and processor, see [`SYSTEM`](crate::SYSTEM).
    pub system: &'a str,
    /// When the newest list was made that was seen before.
    pub seen: u64,
    /// Seconds since 1970.
    pub now: u64,
    /// The network.
    pub net: Net<'a>,
    /// Checks who has signed an app, see [`signature::check`](crate::signature::check).
    pub check: &'a dyn Fn(&Path, Version) -> Result<(), String>,
}

/// What was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// There is nothing newer.
    Newest,
    /// This version comes with the next start.
    Ready(Version),
    /// There is this version, but it cannot be put in place here, for this reason.
    Blocked(Version, String),
}

/// What a look has led to.
#[derive(Debug, PartialEq, Eq)]
pub struct Seen {
    /// When the newest list was made that counts, to be kept for the next look.
    pub made: u64,
    /// What was found, or what went wrong, for the user.
    pub found: Result<Found, String>,
}

/// Keeps a short answer.
struct Short(Vec<u8>);

impl Sink for Short {
    fn head(&mut self, status: u16, _: Option<&str>) -> Result<(), String> {
        if status == 200 { Ok(()) } else { Err(format!("The server answered {status}")) }
    }

    fn data(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() > MAX_LIST - self.0.len() {
            return Err("The list of versions is too long".into());
        }
        self.0.extend_from_slice(data);
        Ok(())
    }
}

impl Sink for Part {
    fn head(&mut self, status: u16, range: Option<&str>) -> Result<(), String> {
        Part::head(self, status, range)
    }

    fn data(&mut self, data: &[u8]) -> Result<(), String> {
        self.write(data)
    }
}

impl Look<'_> {
    /// Looks once.
    pub fn run(&self) -> Seen {
        let mut made = self.seen;
        let found = self.find(&mut made);
        Seen { made, found }
    }

    /// A version that waits for the next start goes if the list does not have it any more.
    fn withdraw(&self, list: &List) {
        let Some(room) = self.app.and_then(crate::place::Room::find) else { return };
        if let Some(State::Ready(there)) = room.state() {
            if !list.apps.iter().any(|a| a.version == there && a.system == self.system) {
                room.give_up();
            }
        }
    }

    fn find(&self, made: &mut u64) -> Result<Found, String> {
        let mut text = Short(Vec::new());
        (self.net)(self.address, 0, &mut text)?;
        let list = List::read(&text.0, &self.key).map_err(|e| e.to_string())?;
        list.check(self.now, self.seen).map_err(|e| e.to_string())?;
        *made = list.made;
        self.withdraw(&list);
        let existing = self.app.and_then(crate::place::Room::find);
        let refused = |v| existing.as_ref().is_some_and(|r| r.refuses(v));
        let Some(entry) = list.newest(self.system, self.os, self.running, refused) else { return Ok(Found::Newest) };
        let to = entry.version;
        let Some(app) = self.app else { return Ok(Found::Blocked(to, "This Leanium is no app that could be changed".into())) };
        let room = match app.room() {
            Ok(room) => room,
            Err(why) => return Ok(Found::Blocked(to, why.to_string())),
        };
        let disk = |e: std::io::Error| format!("The update cannot be written: {e}");
        let _lock = match room.lock() {
            Ok(Some(lock)) => lock,
            Ok(None) => return Err("Another window is fetching the update".into()),
            Err(e) => return Ok(Found::Blocked(to, crate::place::Obstacle::from(e).to_string())),
        };
        if room.refuses(to) {
            return Ok(Found::Newest);
        }
        if let Err(why) = App::try_room(&room) {
            return Ok(Found::Blocked(to, why.to_string()));
        }
        match room.state() {
            Some(State::Ready(there)) if there == to => return Ok(Found::Ready(to)),
            // The old app is still needed.
            Some(State::Trying(_)) => return Err("The new version has yet to run for a while".into()),
            _ => {}
        }
        let mut part = Part::open(room.dir(), entry)?;
        if !part.is_full() {
            (self.net)(&entry.address, part.have(), &mut part)?;
        }
        let archive = part.finish()?;
        let new = room.clear().map_err(disk)?;
        let ready = archive::unpack(&archive, &new).map_err(|e| e.to_string()).and_then(|at| {
            (self.check)(&at, to)?;
            crate::place::cut();
            room.is_ready(to).map_err(disk)
        });
        if let Err(why) = ready {
            // If it was the disk, the archive is still good.
            let _ = room.drop_other();
            return Err(why);
        }
        let _ = std::fs::remove_file(archive);
        Ok(Found::Ready(to))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::place::tests::until_cut;
    use crate::signature::is_whole;
    use crate::testing::{app_archive, entry, make_app, version_of, Folder, Signer};
    use crate::{list::digits, SYSTEM};

    const OLD: Version = Version([0, 0, 1]);
    const NEW: Version = Version([0, 0, 2]);
    const LIST: &str = "https://a.test/list";
    const ARCHIVE: &str = "https://a.test/archive";

    /// A server, and an app that looks there.
    struct World {
        _dir: Folder,
        app: App,
        signer: Signer,
        list: RefCell<Vec<u8>>,
        archive: RefCell<Vec<u8>>,
        /// The connection breaks after so many bytes of the archive.
        breaks: RefCell<Option<usize>>,
        /// What was asked for.
        asked: RefCell<Vec<(String, u64)>>,
    }

    impl World {
        fn new(name: &str) -> World {
            let dir = Folder::new(name);
            let app = App::of(&make_app(&dir.join("Leanium.app"), OLD)).unwrap();
            let world = World {
                _dir: dir,
                app,
                signer: Signer::new(),
                list: RefCell::default(),
                archive: RefCell::new(app_archive(NEW)),
                breaks: RefCell::default(),
                asked: RefCell::default(),
            };
            world.publish(1000, 2000);
            world
        }

        fn publish(&self, made: u64, until: u64) {
            let e = entry(&self.archive.borrow(), ARCHIVE);
            let text = format!("leanium-updates 1\nmade {made}\nuntil {until}\napp {} {} {} {} {} {}\n", e.version, e.system, e.needs, e.length, digits(&e.hash), e.address);
            *self.list.borrow_mut() = self.signer.sign(&text);
        }

        fn answer(&self, url: &str, from: u64, to: &mut dyn Sink) -> Result<(), String> {
            self.asked.borrow_mut().push((url.into(), from));
            if url == LIST {
                to.head(200, None)?;
                return self.list.borrow().chunks(100).try_for_each(|c| to.data(c));
            }
            assert_eq!(url, ARCHIVE);
            let all = self.archive.borrow();
            let from = from as usize;
            match from {
                0 => to.head(200, None)?,
                _ => to.head(206, Some(&format!("bytes {from}-{}/{}", all.len() - 1, all.len())))?,
            }
            let end = self.breaks.borrow_mut().take().map_or(all.len(), |n| (from + n).min(all.len()));
            all[from..end].chunks(50).try_for_each(|c| to.data(c))?;
            if end < all.len() { Err("the connection broke".into()) } else { Ok(()) }
        }

        fn look_with(&self, seen: u64, now: u64, check: &dyn Fn(&Path, Version) -> Result<(), String>) -> Seen {
            let net = |url: &str, from: u64, to: &mut dyn Sink| self.answer(url, from, to);
            let os = Version([27, 0, 0]);
            Look { address: LIST, key: self.signer.public(), app: Some(&self.app), running: OLD, os, system: SYSTEM, seen, now, net: &net, check }.run()
        }

        fn look(&self) -> Result<Found, String> {
            self.look_with(0, 1500, &is_whole).found
        }

        fn state(&self) -> Option<State> {
            crate::place::Room::find(&self.app).and_then(|r| r.state())
        }
    }

    #[test]
    fn a_new_version_gets_ready_and_is_not_fetched_twice() {
        let world = World::new("look-good");
        assert_eq!(world.look_with(0, 1500, &is_whole), Seen { made: 1000, found: Ok(Found::Ready(NEW)) });
        let room = crate::place::Room::find(&world.app).unwrap();
        assert_eq!((room.state(), version_of(&room.other()), version_of(world.app.path())), (Some(State::Ready(NEW)), NEW, OLD));
        assert_eq!(std::fs::read_dir(room.dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("part")).count(), 0);
        assert_eq!(world.look(), Ok(Found::Ready(NEW)));
        assert_eq!(world.asked.borrow().iter().filter(|a| a.0 == ARCHIVE).count(), 1);
        // The version that did not start here is not fetched any more.
        room.refuse(NEW).unwrap();
        assert_eq!(world.look(), Ok(Found::Newest));
    }

    #[test]
    fn a_version_that_is_withdrawn_is_not_used() {
        let world = World::new("look-withdrawn");
        assert_eq!(world.look(), Ok(Found::Ready(NEW)));
        // An old list says nothing about that.
        let good = world.list.replace(world.signer.sign("leanium-updates 1\nmade 900\nuntil 2000\n"));
        assert!(world.look_with(1000, 1500, &is_whole).found.is_err());
        assert_eq!(world.state(), Some(State::Ready(NEW)));
        world.list.replace(world.signer.sign("leanium-updates 1\nmade 1001\nuntil 2000\n"));
        assert_eq!(world.look(), Ok(Found::Newest));
        let room = crate::place::Room::find(&world.app).unwrap();
        assert!(world.state().is_none() && !room.other().exists());
        world.list.replace(good);
        assert_eq!(world.look(), Ok(Found::Ready(NEW)));
    }

    #[test]
    fn it_goes_on_where_it_was_cut_off() {
        let world = World::new("look-on");
        *world.breaks.borrow_mut() = Some(200);
        assert!(world.look().is_err() && world.state().is_none());
        assert_eq!(world.look(), Ok(Found::Ready(NEW)));
        assert_eq!(world.asked.borrow()[3], (ARCHIVE.into(), 200));
    }

    #[test]
    fn what_was_changed_gets_nowhere() {
        let world = World::new("look-changed");
        // The archive, of the same length.
        let good = world.archive.borrow().clone();
        world.archive.borrow_mut()[100] ^= 1;
        assert!(world.look().is_err() && world.state().is_none());
        // Longer or shorter.
        world.archive.replace([&good[..], b"x"].concat());
        assert!(world.look().is_err() && world.state().is_none());
        world.archive.replace(good[..good.len() - 1].to_vec());
        assert!(world.look().is_err() && world.state().is_none());
        world.archive.replace(good);
        // The list: then nobody asks for the archive.
        let list = world.list.borrow().clone();
        world.list.borrow_mut()[30] ^= 1;
        world.asked.borrow_mut().clear();
        assert!(world.look().is_err() && world.asked.borrow().len() == 1);
        world.list.replace(vec![b'x'; MAX_LIST + 1]);
        assert!(world.look().is_err());
        world.list.replace(list);
        // One that is signed by nobody we know: it is unpacked, and goes again.
        let found = world.look_with(0, 1500, &|_, _| Err("not signed".into())).found;
        let room = crate::place::Room::find(&world.app).unwrap();
        assert_eq!((found, room.state(), room.other().exists()), (Err("not signed".into()), None, false));
        // It says that it is another version.
        world.archive.replace(app_archive(Version([0, 0, 9])));
        world.publish(1000, 2000);
        assert!(world.look().is_err() && world.state().is_none());
        assert_eq!(version_of(world.app.path()), OLD);
    }

    #[test]
    fn an_old_list_is_no_news() {
        let world = World::new("look-old");
        assert_eq!(world.look_with(1001, 1500, &is_whole).made, 1001);
        assert!(world.look_with(1001, 1500, &is_whole).found.is_err(), "replayed");
        assert!(world.look_with(0, 2001, &is_whole).found.is_err(), "frozen");
        assert!(world.asked.borrow().iter().all(|a| a.0 == LIST) && world.state().is_none());
    }

    #[test]
    fn it_says_why_it_cannot() {
        use std::os::unix::fs::PermissionsExt;
        let world = World::new("look-closed");
        let around = world.app.path().parent().unwrap();
        std::fs::set_permissions(around, PermissionsExt::from_mode(0o555)).unwrap();
        let found = world.look();
        std::fs::set_permissions(around, PermissionsExt::from_mode(0o755)).unwrap();
        assert!(matches!(found, Ok(Found::Blocked(NEW, _))), "{found:?}");
        assert_eq!(world.asked.borrow().len(), 1, "nothing is fetched for nothing");
    }

    #[test]
    fn two_windows_do_not_fetch_at_once() {
        let world = World::new("look-two");
        let room = world.app.room().unwrap();
        let lock = room.lock().unwrap();
        // What the other one tries out just now.
        std::fs::create_dir(room.dir().join("probe-a")).unwrap();
        assert!(lock.is_some() && world.look().is_err());
        assert!(room.dir().join("probe-a").exists());
        drop(lock);
        assert_eq!(world.look(), Ok(Found::Ready(NEW)));
    }

    #[test]
    fn a_look_that_is_cut_off_anywhere() {
        let mut at = 0;
        loop {
            let world = World::new("look-cut");
            // One of before is there already.
            world.look().unwrap();
            world.archive.replace(app_archive(NEW).into_iter().chain([]).collect());
            crate::place::Room::find(&world.app).unwrap().end_step().unwrap();
            let done = until_cut(at, || {
                world.look().unwrap();
            });
            // What is ready is whole, and the next look gets there.
            if world.state().is_some() {
                assert_eq!(version_of(&crate::place::Room::find(&world.app).unwrap().other()), NEW, "{at}");
            }
            assert_eq!(world.look(), Ok(Found::Ready(NEW)), "{at}");
            assert_eq!(version_of(world.app.path()), OLD);
            if done {
                break;
            }
            at += 1;
        }
        assert!(at >= 3, "{at}");
    }
}
