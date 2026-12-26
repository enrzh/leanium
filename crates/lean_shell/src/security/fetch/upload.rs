//! In the browser: a body that a page process hands over in pieces while it is sent, as it
//! is too long for one message.

use std::io::{self, Read};
use std::sync::Arc;

use lean_net::UploadBody;

type Open = dyn Fn() -> io::Result<Box<dyn Read + Send>> + Send + Sync;

/// It can be read more than once, as redirects and service workers need that.
#[derive(Clone)]
pub struct Upload {
    length: u32,
    open: Arc<Open>,
}

impl std::fmt::Debug for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upload").field("length", &self.length).finish_non_exhaustive()
    }
}

impl Upload {
    /// `open` gives a new reader of all of it each time.
    pub fn new(length: u32, open: impl Fn() -> io::Result<Box<dyn Read + Send>> + Send + Sync + 'static) -> Upload {
        Upload { length, open: Arc::new(open) }
    }

    pub(crate) fn len(&self) -> usize {
        self.length as usize
    }

    /// For the network, which holds no more than a piece of it.
    pub(crate) fn body(&self) -> UploadBody {
        let open = self.open.clone();
        UploadBody::from_opener(Some(u64::from(self.length)), move || open())
    }

    /// All at once.
    ///
    /// # Errors
    ///
    /// If there is less than was said, or it cannot be read.
    pub fn whole(&self) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        let read = (self.open)().and_then(|from| from.take(u64::from(self.length)).read_to_end(&mut bytes));
        match read {
            Ok(read) if read == self.len() => Ok(bytes),
            Ok(_) => Err("the request body is shorter than announced".into()),
            Err(e) => Err(format!("request body: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_can_be_read_again_and_is_as_long_as_it_says() {
        let upload = |length| Upload::new(length, || Ok(Box::new(io::Cursor::new(b"abc".to_vec()))));
        let whole = upload(3);
        assert_eq!((whole.whole(), whole.whole()), (Ok(b"abc".to_vec()), Ok(b"abc".to_vec())));
        assert!(whole.body().is_replayable() && whole.body().len() == Some(3));
        assert!(upload(4).whole().is_err());
    }
}
