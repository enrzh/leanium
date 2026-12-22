//! Script failures as values.

use std::fmt;

/// The class of a [`JsError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsErrorKind {
    /// The source does not parse.
    Compile,
    /// An exception was thrown and not caught.
    Exception,
    /// Execution was stopped through an [`InterruptHandle`](crate::InterruptHandle).
    Terminated,
    /// The script hit the configured heap limit and was stopped.
    OutOfMemory,
    /// The runtime could not be set up as requested.
    Config,
}

/// An error raised by a script or by the runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsError {
    /// What went wrong.
    pub kind: JsErrorKind,
    /// The message, such as `Uncaught TypeError: x is not a function`.
    pub message: String,
    /// The script the error came from, or empty.
    pub url: String,
    /// 1-based line, 0 if unknown.
    pub line: u32,
    /// 1-based column, 0 if unknown.
    pub column: u32,
    /// The `stack` of the exception, or empty.
    pub stack: String,
}

impl JsError {
    pub(crate) fn new(kind: JsErrorKind, message: impl Into<String>) -> JsError {
        JsError {
            kind,
            message: message.into(),
            url: String::new(),
            line: 0,
            column: 0,
            stack: String::new(),
        }
    }

    /// Fills in message text, position and stack from V8.
    pub(crate) fn from_exception(
        scope: &mut v8::PinScope,
        kind: JsErrorKind,
        exception: v8::Local<v8::Value>,
        message: v8::Local<v8::Message>,
    ) -> JsError {
        let mut err = JsError::new(kind, message.get(scope).to_rust_string_lossy(scope));
        if let Some(name) = message
            .get_script_resource_name(scope)
            .filter(|n| n.is_string())
        {
            err.url = name.to_rust_string_lossy(scope);
        }
        if let Some(line) = message.get_line_number(scope) {
            err.line = line as u32;
            err.column = (message.get_start_column() as u32).wrapping_add(1);
        }
        // Reading `stack` could run a user-defined getter; only native errors
        // have the internal one.
        if exception.is_native_error() {
            if let Ok(object) = v8::Local::<v8::Object>::try_from(exception) {
                let key = crate::strings::js_str(scope, "stack");
                if let Some(stack) = object.get(scope, key.into()).filter(|s| s.is_string()) {
                    err.stack = stack.to_rust_string_lossy(scope);
                }
            }
        }
        err
    }
}

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if self.line > 0 {
            write!(f, " ({}:{}:{})", self.url, self.line, self.column)?;
        }
        Ok(())
    }
}

impl std::error::Error for JsError {}
