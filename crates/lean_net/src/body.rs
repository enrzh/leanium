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

/// A response body in pages, shared and read-only: what [`Client::fetch_shared`](crate::Client::fetch_shared)
/// hands out. It is the buffer the decoder wrote into and the one the memory cache holds, so a
/// cache hit costs a reference count and a body read from the disk cache is the buffer the file
/// was read into. Cloning is cheap; the pages go back to the system when the last clone (and the
/// cache entry, if there is one) is gone.
///
/// It dereferences to `[u8]`. [`as_str`](Self::as_str) borrows the text without copying;
/// [`into_page_vec`](Self::into_page_vec) takes ownership (no copy when nobody else holds it).
#[derive(Clone, Default)]
pub struct SharedBody(Arc<PageVec<u8>>);

impl SharedBody {
    /// A body of no bytes. Allocates nothing.
    pub fn new() -> SharedBody {
        SharedBody::default()
    }

    /// The bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The body as text, if it is valid UTF-8. No copy.
    pub fn as_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.0)
    }

    /// The text with invalid sequences replaced; borrowed when the body is valid UTF-8.
    pub fn to_str_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.0)
    }

    /// Takes the pages: moved out when this is the only reference (the cache and other callers
    /// hold none), copied otherwise.
    pub fn into_page_vec(self) -> PageVec<u8> {
        Arc::try_unwrap(self.0).unwrap_or_else(|shared| (*shared).clone())
    }

    /// Copies the body into a `Vec` (for APIs that need one).
    pub fn to_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }

    /// Whether both are the same buffer (a cache hit and the fetch that filled the cache).
    pub fn ptr_eq(&self, other: &SharedBody) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Bytes of memory the pages hold (`PageVec::bytes`).
    pub fn bytes_held(&self) -> usize {
        self.0.bytes()
    }

    pub(crate) fn from_arc(a: Arc<PageVec<u8>>) -> SharedBody {
        SharedBody(a)
    }
}

impl std::ops::Deref for SharedBody {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for SharedBody {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<PageVec<u8>> for SharedBody {
    fn from(v: PageVec<u8>) -> SharedBody {
        SharedBody(Arc::new(v))
    }
}

impl From<&[u8]> for SharedBody {
    fn from(v: &[u8]) -> SharedBody {
        SharedBody(Arc::new(PageVec::from(v)))
    }
}

impl PartialEq for SharedBody {
    fn eq(&self, other: &SharedBody) -> bool {
        self.0[..] == other.0[..]
    }
}

impl Eq for SharedBody {}

impl std::fmt::Debug for SharedBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SharedBody({} bytes)", self.0.len())
    }
}

/// A fetched response with its body shared; see [`Client::fetch_shared`](crate::Client::fetch_shared).
/// Dereferences to the [`Fetched`](crate::Fetched) (`response.body` of that is empty).
#[derive(Debug, Clone)]
pub struct SharedFetched {
    /// Head, timing and cache outcome, as [`Client::fetch_detailed`](crate::Client::fetch_detailed) reports them.
    pub fetched: crate::Fetched,
    /// The decoded body.
    pub body: SharedBody,
}

impl SharedFetched {
    /// The response of [`Client::fetch`](crate::Client::fetch): the body copied into `response.body`
    /// (one copy; keep the [`SharedBody`] instead where the `Vec` is not needed).
    pub fn into_detailed(self) -> crate::Fetched {
        let mut f = self.fetched;
        f.response.body = self.body.to_vec();
        f
    }
}

impl std::ops::Deref for SharedFetched {
    type Target = crate::Fetched;
    fn deref(&self) -> &crate::Fetched {
        &self.fetched
    }
}
