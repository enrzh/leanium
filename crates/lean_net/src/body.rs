//! Responses as the caches hold them.

use std::sync::Arc;

use lean_mem::PageVec;

use crate::Response;

/// Bytes handed to the consumer at a time when a whole body is already there.
pub(crate) const CHUNK: usize = 64 * 1024;

/// A response with its body beside it (`head.body` is empty). The body is shared by the memory
/// cache, a waiting disk write and whoever reads it, and its pages go back to the system when the
/// last of them is done.
#[derive(Clone)]
pub(crate) struct Stored {
    pub head: Response,
    pub body: Arc<PageVec<u8>>,
}

impl From<Response> for Stored {
    fn from(mut head: Response) -> Self {
        let body = std::mem::take(&mut head.body);
        Stored { head, body: Arc::new(PageVec::from(&body[..])) }
    }
}
