//! The rules of style sheets from `<link>`: their text is with the host, which knows whether
//! the page may read it.

use crate::bindings::{node_arg, still, Args, Ret, Scope};
use crate::ffi;
use crate::host::LinkSheet;
use crate::strings::{js_str, to_text};

/// `linkSheet(link, stamp)`: `undefined` without a sheet, `null` if the page may not read it,
/// `true` if it is still that of the stamp, else `[stamp, text]`.
pub(crate) fn link_sheet(scope: Scope, args: Args, mut rv: Ret) {
    let known = args.get(1).uint32_value(scope).unwrap_or(0);
    let Some(node) = node_arg(scope, args.get(0)) else { return };
    let found = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.link_sheet(&state.view(), node, known)
    };
    match found {
        LinkSheet::Missing => {}
        LinkSheet::Foreign => rv.set_null(),
        LinkSheet::Same => rv.set_bool(true),
        LinkSheet::Text { stamp, text } => {
            let values = [v8::Integer::new_from_unsigned(scope, stamp).into(), js_str(scope, &text).into()];
            rv.set(v8::Array::new_with_elements(scope, &values).into());
        }
    }
}

/// `setLinkSheet(link, text)`: the sheet has this text now. Returns its stamp, 0 if the host
/// does not take it.
pub(crate) fn set_link_sheet(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_uint32(0);
    let Some(text) = to_text(scope, args.get(1)) else { return };
    let Some(node) = still(scope, args.get(0)) else { return };
    let stamp = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.set_link_sheet(&state.view(), node, text)
    };
    rv.set_uint32(stamp);
}
