//! The page owns a control handle until the final message. Only encoded
//! bytes cross into script. Bound both the number and size of queued events.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Settings for one run. A zero track number means absent.
#[derive(Clone, Copy)]
pub struct Recording {
    /// Sound track.
    pub audio: u32,
    /// Interleaved left and right channels.
    pub stereo: bool,
    /// Picture track.
    pub video: u32,
    /// Opus in WebM, otherwise fragmented MP4.
    pub webm: bool,
    /// Requested bits per second of sound.
    pub sound_rate: u32,
    /// Requested bits per second of video.
    pub picture_rate: u32,
    /// Milliseconds, u32::MAX for no periodic delivery.
    pub slice: u32,
}

/// In order with the incoming samples.
#[derive(Clone, Copy)]
pub enum RecordCommand {
    /// Exclude samples until resume.
    Pause,
    /// Continue with the same container.
    Resume,
    /// Emit the accumulated bytes.
    Flush,
    /// Finish, optionally with a DOM error.
    Stop(Option<&'static str>),
}

/// A task for the page.
pub enum RecordEvent {
    /// Recording began.
    Start,
    /// Recording paused.
    Pause,
    /// Recording resumed.
    Resume,
    /// Milliseconds and bytes since the last delivery.
    Data(f64, Vec<u8>),
    /// Final data and optional DOM error name.
    End(f64, Vec<u8>, Option<&'static str>),
}

/// Returns the undelivered event on overflow. Only End may follow.
pub type RecordEar = Box<dyn Fn(RecordEvent) -> Result<(), RecordEvent> + Send>;
/// Dropping this handle cancels the recording.
pub type Recorder = Box<dyn Fn(RecordCommand) + Send>;

pub(super) fn start(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_uint32(0);
    let options = Recording {
        audio: number(scope, &args, 0),
        stereo: args.get(6).is_true(),
        video: number(scope, &args, 1),
        webm: args.get(2).is_true(),
        sound_rate: number(scope, &args, 3),
        picture_rate: number(scope, &args, 4),
        slice: number(scope, &args, 5),
    };
    let shared = ffi::shared(scope);
    let Some(host) = host(shared) else { return };
    let id = {
        let mut players = shared.players.borrow_mut();
        let tracks = players.tracks.get_or_insert_default();
        if tracks.recorders.len() >= 4 {
            return;
        }
        let Some(id) = tracks.last.checked_add(1) else {
            return;
        };
        tracks.last = id;
        id
    };
    let mail = shared.mail.clone();
    let pending = Arc::<AtomicUsize>::default();
    let ear = move |event| {
        let size = match &event {
            RecordEvent::Data(_, bytes) => bytes.len(),
            _ => 0,
        } + 65536;
        if pending.fetch_add(size, Ordering::Relaxed) > (16 << 20)
            && !matches!(event, RecordEvent::End(..))
        {
            pending.fetch_sub(size, Ordering::Relaxed);
            return Err(event);
        }
        mail.push(Mail::Track(TrackMail::Recording(
            id,
            event,
            pending.clone(),
            size,
        )));
        Ok(())
    };
    if let Some(recorder) = host.record(options, Box::new(ear)) {
        shared
            .players
            .borrow_mut()
            .tracks
            .get_or_insert_default()
            .recorders
            .insert(id, recorder);
        rv.set_uint32(id);
    }
}

pub(super) fn control(scope: Scope, args: Args, _: Ret) {
    let id = number(scope, &args, 0);
    let command = match number(scope, &args, 1) {
        0 => RecordCommand::Stop(None),
        1 => RecordCommand::Pause,
        2 => RecordCommand::Resume,
        3 => RecordCommand::Flush,
        _ => RecordCommand::Stop(Some("InvalidModificationError")),
    };
    let players = ffi::shared(scope).players.borrow();
    if let Some(line) = players.tracks.as_ref().and_then(|t| t.recorders.get(&id)) {
        line(command);
    }
}

pub(super) fn deliver(scope: &mut v8::PinScope, id: u32, event: RecordEvent) {
    let (what, time, bytes, error) = match event {
        RecordEvent::Start => (6, 0., None, None),
        RecordEvent::Pause => (7, 0., None, None),
        RecordEvent::Resume => (8, 0., None, None),
        RecordEvent::Data(t, b) => (9, t, Some(b), None),
        RecordEvent::End(t, b, e) => {
            if let Some(t) = ffi::shared(scope).players.borrow_mut().tracks.as_mut() {
                t.recorders.remove(&id);
            }
            (10, t, Some(b), e)
        }
    };
    let what = v8::Integer::new(scope, what).into();
    let time = v8::Number::new(scope, time).into();
    let error = js_str(scope, error.unwrap_or("")).into();
    let details = v8::Array::new_with_elements(scope, &[time, error]).into();
    let data = bytes
        .and_then(|b| crate::web::byte_array(scope, b))
        .map_or_else(|| v8::undefined(scope).into(), |a| a.into());
    messages::tell(scope, Event::Track, id, &[what, details, data]);
}
