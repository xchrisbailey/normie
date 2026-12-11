use std::fmt;

use bytes::BytesMut;
use imap_proto::{RequestId, Response};
use self_cell::self_cell;

self_cell!(
    /// A raw IMAP response buffer paired with its parsed `imap_proto::Response`.
    pub struct ResponseData {
        owner: BytesMut,

        #[covariant]
        dependent: Response,
    }
);

impl std::cmp::PartialEq for ResponseData {
    fn eq(&self, other: &Self) -> bool {
        self.parsed() == other.parsed()
    }
}

impl std::cmp::Eq for ResponseData {}

impl fmt::Debug for ResponseData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponseData")
            .field("raw", &self.borrow_owner().len())
            .field("response", self.borrow_dependent())
            .finish()
    }
}

impl ResponseData {
    /// Returns the tagged request ID if this is a `DONE` response.
    pub fn request_id(&self) -> Option<&RequestId> {
        match self.borrow_dependent() {
            Response::Done { tag, .. } => Some(tag),
            _ => None,
        }
    }

    /// Returns the parsed `imap_proto::Response`.
    pub fn parsed(&self) -> &Response<'_> {
        self.borrow_dependent()
    }

    /// Returns the raw underlying IMAP response bytes.
    pub fn raw_bytes(&self) -> &[u8] {
        self.borrow_owner()
    }

    /// Returns `true` if `slice` points inside `raw_bytes()` immediately delimited by `"` quotes
    /// (i.e. parsed from an RFC 3501 quoted string rather than an IMAP literal or atom).
    pub fn is_quoted_slice(&self, slice: &[u8]) -> bool {
        let raw = self.raw_bytes();
        let raw_start = raw.as_ptr() as usize;
        let raw_end = raw_start + raw.len();
        let s_start = slice.as_ptr() as usize;
        let s_end = s_start + slice.len();
        if s_start > s_end || s_start <= raw_start || s_end >= raw_end {
            return false;
        }
        raw[s_start - raw_start - 1] == b'"' && raw[s_end - raw_start] == b'"'
    }
}
