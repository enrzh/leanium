//! What a page reads as `stack` of an error.
//!
//! Much of what is native in other browsers is script here, the prelude. Its
//! functions say that they are native, so they are not in the stack either:
//! no page can do anything with their lines, and scripts that read the stack
//! to learn who called them count on the next one being of the page.

use crate::runtime::PRELUDE_NAME;
use crate::strings::js_str;

/// V8 asks for the value of `stack` when it is first read. With this callback
/// it no longer calls `Error.prepareStackTrace`, so that is done here.
pub(crate) fn prepare<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    error: v8::Local<'s, v8::Value>,
    sites: v8::Local<'s, v8::Array>,
) -> v8::Local<'s, v8::Value> {
    v8::tc_scope!(let tc, scope);
    let value = value_of(tc, error, sites);
    if tc.has_caught() {
        // Only an interrupt is left to be caught here. V8 takes no exception from this callback,
        // and forgets the interrupt with it: so it is asked for once more.
        tc.reset();
        tc.terminate_execution();
    }
    value.unwrap_or_else(|| v8::undefined(tc).into())
}

type Caught<'a, 's, 'i, 'o> = v8::PinnedRef<'a, v8::TryCatch<'s, 'o, v8::HandleScope<'i>>>;

/// Forgets what a function of the page has thrown. `None` if the script is to end.
fn go_on(tc: &mut Caught) -> Option<()> {
    if tc.has_terminated() || tc.is_execution_terminating() {
        return None;
    }
    tc.reset();
    Some(())
}

/// `None` if the script is to end.
fn value_of<'o>(
    tc: &mut Caught<'_, '_, '_, 'o>,
    error: v8::Local<'o, v8::Value>,
    sites: v8::Local<'o, v8::Array>,
) -> Option<v8::Local<'o, v8::Value>> {
    let mut kept: Vec<v8::Local<v8::Value>> = Vec::new();
    for i in 0..sites.length() {
        let site = sites.get_index(tc, i);
        if let Some(site) = site {
            if !is_ours(tc, site).unwrap_or(false) {
                kept.push(site);
            }
        }
        go_on(tc)?;
    }
    let prepare = of_the_page(tc);
    go_on(tc)?;
    if let Some((class, prepare)) = prepare {
        let list = v8::Array::new_with_elements(tc, &kept);
        if let Some(value) = prepare.call(tc, class, &[error, list.into()]) {
            return Some(value);
        }
        go_on(tc)?;
    }
    let mut text = match (part(tc, error, "name", "Error")?, part(tc, error, "message", "")?) {
        (name, message) if message.is_empty() => name,
        (name, message) if name.is_empty() => message,
        (name, message) => format!("{name}: {message}"),
    };
    for site in kept {
        if let Some(line) = site.to_string(tc) {
            text.push_str("\n    at ");
            text.push_str(&line.to_rust_string_lossy(tc));
        }
        go_on(tc)?;
    }
    Some(js_str(tc, &text).into())
}

/// Whether a call is one of a function of the prelude.
fn is_ours(scope: &v8::PinScope, site: v8::Local<v8::Value>) -> Option<bool> {
    let site = v8::Local::<v8::Object>::try_from(site).ok()?;
    let key = js_str(scope, "getFileName");
    let asked = v8::Local::<v8::Function>::try_from(site.get(scope, key.into())?).ok()?;
    let name = asked.call(scope, site.into(), &[])?;
    Some(name.is_string() && name.to_rust_string_lossy(scope) == PRELUDE_NAME)
}

/// `Error` and its `prepareStackTrace`, if the page has put a function there.
fn of_the_page<'s>(scope: &v8::PinScope<'s, '_>) -> Option<(v8::Local<'s, v8::Value>, v8::Local<'s, v8::Function>)> {
    let key = js_str(scope, "Error");
    let class = scope.get_current_context().global(scope).get(scope, key.into())?;
    let key = js_str(scope, "prepareStackTrace");
    let prepare = v8::Local::<v8::Object>::try_from(class).ok()?.get(scope, key.into())?;
    Some((class, v8::Local::<v8::Function>::try_from(prepare).ok()?))
}

/// One half of what `Error.prototype.toString` says, whatever the page has made of that.
fn part(tc: &mut Caught, error: v8::Local<v8::Value>, key: &str, missing: &str) -> Option<String> {
    let key = js_str(tc, key);
    let value = v8::Local::<v8::Object>::try_from(error).ok().and_then(|e| e.get(tc, key.into()));
    let text = value.filter(|v| !v.is_undefined()).and_then(|v| v.to_string(tc)).map(|t| t.to_rust_string_lossy(tc));
    go_on(tc)?;
    Some(text.unwrap_or_else(|| missing.to_owned()))
}
