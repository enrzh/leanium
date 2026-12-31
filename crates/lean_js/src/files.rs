//! Files in `<input type=file>`: what the user has chosen, and what script
//! makes of that. Script learns name, size, type and time of a file, and its
//! bytes when it reads them, which only then come from the host.

use lean_dom::NodeId;

use crate::bindings::{add_native, node_arg, Args, Ret, Scope, Natives};
use crate::ffi;
use crate::strings::{js_str, to_text};

/// A file that the user has chosen, see
/// [`JsHost::chosen_files`](crate::JsHost::chosen_files).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChosenFile {
    /// The host's number for it, below 2^53. No other file of the same host
    /// ever gets it. Script never sees it.
    pub id: u64,
    /// Its name without the path, or the way to it from the folder that the user has chosen,
    /// which script learns as `webkitRelativePath`.
    pub name: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its MIME type, or empty.
    pub mime: String,
    /// When it was changed, in milliseconds since 1970.
    pub modified: f64,
}

/// A file that script has put into a control, see
/// [`JsHost::files_set`](crate::JsHost::files_set).
#[derive(Clone, Debug, PartialEq)]
pub enum InputFile {
    /// One that the user has chosen, by its number, maybe in another control.
    Chosen(u64),
    /// One that script has made.
    Made {
        /// Its name, which can be any text and must not be taken for a path.
        name: String,
        /// Its MIME type, or empty.
        mime: String,
        /// The bytes.
        bytes: Vec<u8>,
    },
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "chosenFiles", chosen_files);
    add_native(s, natives, "readFile", read_file);
    add_native(s, natives, "filesSet", files_set);
    add_native(s, natives, "postFiles", post_files);
}

/// Large numbers of files would only fill the heap.
const MAX_FILES: usize = 10_000;

/// `chosenFiles(input)`: `[id, name, size, type, modified, ...]`, or
/// `undefined` if what script has put there still holds.
fn chosen_files(scope: Scope, args: Args, mut rv: Ret) {
    let Some(input) = node_arg(scope, args.get(0)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let files = {
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.chosen_files(&state.view(), input)
    };
    let Some(files) = files else { return };
    let mut values: Vec<v8::Local<v8::Value>> = Vec::with_capacity(files.len().min(MAX_FILES) * 5);
    for f in files.iter().take(MAX_FILES) {
        values.push(v8::Number::new(scope, f.id as f64).into());
        values.push(js_str(scope, &f.name).into());
        values.push(v8::Number::new(scope, f.size as f64).into());
        values.push(js_str(scope, &f.mime).into());
        values.push(v8::Number::new(scope, f.modified).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// Read at a time, so that a large file is not in memory twice.
const PIECE: usize = 1 << 20;

/// `readFile(id, start, array)`: fills a `Uint8Array`. Returns whether that
/// worked.
fn read_file(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_bool(false);
    let number = |i| args.get(i).number_value(scope).unwrap_or(0.0) as u64;
    let (id, start) = (number(0), number(1));
    let Ok(array) = v8::Local::<v8::Uint8Array>::try_from(args.get(2)) else {
        return;
    };
    let Some(store) = array.get_backing_store() else {
        return;
    };
    let Some(target) = store.get(array.byte_offset()..array.byte_offset() + array.byte_length()) else {
        return;
    };
    let shared = ffi::shared(scope);
    let mut piece = vec![0; PIECE.min(target.len())];
    let mut at = start;
    for part in target.chunks(PIECE) {
        let piece = &mut piece[..part.len()];
        if !shared.host.borrow_mut().read_file(id, at, piece) {
            return;
        }
        part.iter().zip(&*piece).for_each(|(to, from)| to.set(*from));
        at += part.len() as u64;
    }
    rv.set_bool(true);
}

/// `filesSet(input, [id | name, type, bytes, ...])`: an id stands alone.
fn files_set(scope: Scope, args: Args, _rv: Ret) {
    let Some(input) = node_arg(scope, args.get(0)) else {
        return;
    };
    let Some(files) = read_list(scope, args.get(1), usize::MAX) else {
        return;
    };
    tell(scope, input, files);
}

fn tell(scope: Scope, input: NodeId, files: Vec<InputFile>) {
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let mut host = shared.host.borrow_mut();
    host.files_set(&state.view(), input, files);
}

/// The bridge sends file objects separately from the editable field names.
fn post_files(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_bool(false);
    let Some(files) = read_list(scope, args.get(0), 256 << 20) else { return };
    let shared = ffi::shared(scope);
    rv.set_bool(shared.host.borrow_mut().post_files(files));
}

fn read_list(scope: Scope, list: v8::Local<v8::Value>, mut remaining: usize) -> Option<Vec<InputFile>> {
    let list = v8::Local::<v8::Array>::try_from(list).ok()?;
    let mut files = Vec::new();
    let mut at = 0;
    while at < crate::bindings::list_length(list) {
        let first = list.get_index(scope, at)?;
        if first.is_number() {
            files.push(InputFile::Chosen(first.number_value(scope)? as u64));
            at += 1;
            continue;
        }
        let mime = list.get_index(scope, at + 1)?;
        let data = list.get_index(scope, at + 2)?;
        let view = v8::Local::<v8::ArrayBufferView>::try_from(data).ok()?;
        remaining = remaining.checked_sub(view.byte_length())?;
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        files.push(InputFile::Made {
            name: to_text(scope, first)?,
            mime: to_text(scope, mime)?,
            bytes,
        });
        at += 3;
    }
    Some(files)
}
