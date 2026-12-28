//! `lean_window`: the browser window of Leanium.
//!
//! ```text
//! window or script -> Browser (UI thread) -> page threads (load, scripts, layout)
//!                      ^     |    ^                |
//!                tiles |     |    +---- events, display lists
//!                      |     v
//!                     raster threads (paint tiles)
//! ```
//!
//! * [`Browser`] has the tabs, handles input and composes frames from tiles.
//!   It does not know the window system.
//! * [`page`] runs each page, a [`lean_shell::session::PageSession`], on a
//!   thread of its own and records display lists into a [`scene`]. However busy
//!   its scripts are, scrolling goes on: [`raster`] threads paint the tiles.
//! * [`House`] is what several windows of a profile have together, and what private ones have apart.
//! * Bookmarks, settings and the tabs to open again are kept in the profile
//!   (`settings`, `bookmarks`, `visits`, `import`).
//! * [`tiles`], [`scroll`], [`history`], [`urlbar`] and [`ui`] are
//!   the parts, testable without a window.
//! * Tabs in the background give up what they hold in steps; see [`TabState`].
//! * After a crash, `leanium-watch` starts the window again with its tabs; see
//!   [`recover`].
//! * [`script`] drives a browser from a text file, with a window or without.
//!
//! The `leanium-window` binary adds the window (`winit`, `softbuffer`); it looks
//! for `leanium-watch` next to itself.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod bookmarks;
pub mod browser;
pub mod brush;
mod clipboard;
mod colors;
pub mod downloads;
pub mod ext;
pub mod far_page;
pub mod favors;
mod filters;
mod fixed;
mod generator;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod hand;
pub mod history;
mod hosts;
mod handles;
mod import;
pub mod input;
mod keep;
mod lifecycle;
mod look;
mod pull;
pub mod outbox;
pub mod pads;
mod addresses;
mod passwords;
pub mod offscreen;
pub mod moving;
pub mod page;
pub mod pages;
mod placement;
mod permissions;
pub mod raster;
pub mod recover;
pub mod repeat;
pub mod resting;
pub mod scene;
pub mod sheets;
pub mod script;
pub mod sealed;
pub mod scroll;
mod settings;
mod shelved;
pub mod stand_ins;
pub mod stats;
pub mod streams;
mod strength;
pub mod threads;
pub mod tiles;
mod transfer;
mod trouble;
pub mod ui;
pub mod updates;
pub mod urlbar;
mod visits;
mod zoom;
mod quiet;

#[cfg(target_os = "macos")]
pub use browser::{wanted, ReaderWish};
pub use browser::{Answer, Authenticator, Browser, Checker, Chooser, FolderChooser, House, Keeper, Locator, Network, Notifier, Opener, Options, Outlet, Print, Reading, Saver, Share, Stage, StageTools, Thrown, WhenChecked, Wish, NO_SEARCH};
pub use clipboard::{keep_inside, Pasteboard};
pub use keep::Recovery;
pub use passwords::FILE as PASSWORDS;
pub use shelved::FILE as SHELVED;
pub use placement::Placement;
pub use settings::PAGE_PROCESSES;
pub use lifecycle::{Return, TabState};
