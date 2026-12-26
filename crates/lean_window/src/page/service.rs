//! Service workers, if pages have processes of their own: each one that runs gets a
//! process like that of a page, `leanium-page` behind the same fence. When it runs, for
//! whom and for how long is for `lean_shell::service` to say, and that judges what the
//! worker reports; here the process is started, served and ended.
//!
//! It may ask for no more than its databases and its channels, which go by the browser's
//! record of the worker, like those of a page: no cookies, no storage areas, no requests.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lean_ipc::control::{Control, FromBrowser, FromHelper, Sent};
use lean_ipc::still::{Down, Up};
use lean_ipc::store::Keep;
use lean_ipc::{Port, Receiver, SendError};
use lean_net::Client;
use lean_shell::far::{Caster, Keeper};
use lean_shell::{Reports, TabStorage, Workshop};

use super::remote::start_program;

/// How often a wait looks whether the worker is to end.
const LOOK: Duration = Duration::from_millis(50);

/// From now on all service workers of the client's profile run in processes of their own,
/// of this program or that next to this one.
pub(crate) fn service_workers_apart(client: &Arc<Client>, program: Option<PathBuf>) {
    lean_shell::service_workers_apart(client, Arc::new(move |workshop| run(program.as_deref(), workshop)));
}

/// Until the worker is not wanted any more. The process is killed then.
fn run(program: Option<&Path>, mut workshop: Workshop) -> Result<(), String> {
    let reports = workshop.reports().ok_or("nobody hears it")?;
    let (helper, port, from) = start_program(program, 0, || !workshop.is_over())?;
    let tells = port.clone();
    let tell = move |about, message| send(&tells, about, message, || true);
    let keeper = Keeper::new(workshop.documents().clone(), TabStorage::default(), tell.clone());
    let caster = Caster::new(workshop.documents().clone(), tell);
    let thread = std::thread::Builder::new().name("service-ipc".into()).stack_size(128 << 10);
    thread.spawn(lean_sys::same_job(move || read(from, &reports, keeper, caster))).map_err(|e| e.to_string())?;
    while workshop.next(|piece| send(&port, 0, Down::Work(piece), || !workshop.is_over())) {}
    // The thread hears of it.
    drop(helper);
    Ok(())
}

/// Sends, and waits for room as long as the message is `wanted`. `false` if it is not on
/// its way.
fn send(port: &Port, about: u64, message: Down, wanted: impl Fn() -> bool) -> bool {
    let message: FromBrowser<Down> = Sent::Own(message);
    loop {
        match port.send(about, &message) {
            Ok(()) => return true,
            // One that does not read says nothing either, and is ended for that.
            Err(SendError::Full) if wanted() => {
                port.flush(LOOK);
            }
            Err(_) => return false,
        }
    }
}

/// Hears the process until it ends, or says something that is not for it to say.
fn read(mut from: Receiver, reports: &Reports, mut keeper: Keeper, mut caster: Caster) {
    while let Ok(Some(envelope)) = from.next::<FromHelper<Up>>() {
        let done = match envelope.message {
            Sent::Own(Up::Work(piece)) => {
                if !reports.take(piece) {
                    return;
                }
                Ok(())
            }
            Sent::Own(Up::Keep(keep @ (Keep::Desk { .. } | Keep::Leave(_)))) => keeper.take(envelope.about, keep),
            Sent::Own(Up::Query(query)) => keeper.query(envelope.about, query),
            Sent::Own(Up::Cast(cast)) => caster.take(cast),
            Sent::Own(_) => Err("that is not for a service worker".to_owned()),
            Sent::Control(Control::Stop | Control::Grant(_) | Control::Cancel) => Ok(()),
        };
        if let Err(why) = done {
            eprintln!("leanium-window: the process of a service worker is not heard any more: {why}");
            return;
        }
    }
}
