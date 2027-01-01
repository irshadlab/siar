//! §59–§60: paginated queries with opaque, bounded, versioned cursors.
//!
//! A query never returns a whole table: it returns one page and, if there is more, a
//! [`QueryCursor`]. The cursor is **opaque** to clients (they hand it back unchanged), **bounded**
//! (at most [`MAX_CURSOR_BYTES`], checked before any work is done on it), **versioned** (so the
//! layout can change without old cursors being misread), and **authenticated**: it carries a keyed
//! MAC over its kind, its version, the position and a *binding* (for example the conversation id).
//! Without that, a client could forge a position to read around the page boundaries, or replay a
//! cursor from one conversation against another.
//!
//! The key lives only in memory, so cursors do not survive a daemon restart. That is intended: a
//! cursor is a short-lived bookmark, and a restart simply makes the client re-query.

use serde::{Deserialize, Serialize};

/// Cursor layout version. Bump when the byte layout changes; old versions are refused.
pub const CURSOR_VERSION: u8 = 1;
/// Largest cursor accepted from a client. Rejected before the MAC is even computed.
pub const MAX_CURSOR_BYTES: usize = 128;
const MAX_POSITION_BYTES: usize = 64;
const MAC_LEN: usize = 16;
const DOMAIN: &str = "siar/runtime-query-cursor/v1";

/// What is being paged. Each kind has its own page-size ceiling (§59 names these three).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum QueryKind {
    MessageHistory = 1,
    TransferHistory = 2,
    DeviceAudit = 3,
}

impl QueryKind {
    #[must_use]
    pub const fn max_page(self) -> u32 {
        match self {
            Self::MessageHistory => 200,
            Self::TransferHistory => 100,
            Self::DeviceAudit => 500,
        }
    }

    #[must_use]
    pub const fn default_page(self) -> u32 {
        match self {
            Self::MessageHistory => 50,
            Self::TransferHistory => 25,
            Self::DeviceAudit => 100,
        }
    }

    fn from_u8(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::MessageHistory),
            2 => Some(Self::TransferHistory),
            3 => Some(Self::DeviceAudit),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CursorError {
    #[error("cursor is longer than {MAX_CURSOR_BYTES} bytes")]
    TooLong,
    #[error("cursor is malformed")]
    Malformed,
    #[error("cursor version {0} is not supported")]
    UnsupportedVersion(u8),
    #[error("cursor is for a different kind of query")]
    WrongKind,
    /// A forged, altered, expired-by-restart or replayed-elsewhere cursor: one error for all of
    /// them, so a client cannot tell which part it got wrong.
    #[error("cursor is not valid for this query")]
    Invalid,
    #[error("cursor position is longer than {MAX_POSITION_BYTES} bytes")]
    PositionTooLong,
}

/// An opaque bookmark. Clients treat it as bytes and send it back unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryCursor(Vec<u8>);

impl QueryCursor {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Wrap bytes that arrived over the wire. Only the size is checked here; everything else is
    /// checked, with the MAC, when it is decoded for a particular query.
    pub fn from_wire(bytes: Vec<u8>) -> Result<Self, CursorError> {
        if bytes.len() > MAX_CURSOR_BYTES {
            return Err(CursorError::TooLong);
        }
        Ok(Self(bytes))
    }
}

/// Makes and checks cursors under one secret key.
pub struct CursorCodec {
    key: [u8; 32],
}

impl CursorCodec {
    /// `key` must be random and secret; the daemon draws a fresh one at start-up.
    #[must_use]
    pub fn new(key: [u8; 32]) -> Self {
        Self { key }
    }

    fn mac(&self, version: u8, kind: QueryKind, binding: &[u8], position: &[u8]) -> [u8; MAC_LEN] {
        let mut h = blake3::Hasher::new_keyed(&self.key);
        h.update(DOMAIN.as_bytes());
        h.update(&[version, kind as u8]);
        // Length-prefix the variable parts so (binding, position) pairs cannot be shifted.
        h.update(&(binding.len() as u32).to_le_bytes());
        h.update(binding);
        h.update(&(position.len() as u32).to_le_bytes());
        h.update(position);
        let full = h.finalize();
        let mut out = [0u8; MAC_LEN];
        out.copy_from_slice(&full.as_bytes()[..MAC_LEN]);
        out
    }

    /// `binding` ties the cursor to what it pages over (a conversation, a device, ...).
    pub fn encode(
        &self,
        kind: QueryKind,
        binding: &[u8],
        position: &[u8],
    ) -> Result<QueryCursor, CursorError> {
        if position.len() > MAX_POSITION_BYTES {
            return Err(CursorError::PositionTooLong);
        }
        let mut out = Vec::with_capacity(3 + position.len() + MAC_LEN);
        out.extend([CURSOR_VERSION, kind as u8, position.len() as u8]);
        out.extend(position);
        out.extend(self.mac(CURSOR_VERSION, kind, binding, position));
        Ok(QueryCursor(out))
    }

    /// The position inside `cursor`, if it is a valid cursor of this `kind` for this `binding`.
    pub fn decode(
        &self,
        cursor: &QueryCursor,
        kind: QueryKind,
        binding: &[u8],
    ) -> Result<Vec<u8>, CursorError> {
        let b = cursor.as_bytes();
        if b.len() > MAX_CURSOR_BYTES {
            return Err(CursorError::TooLong);
        }
        let [version, raw_kind, pos_len, rest @ ..] = b else {
            return Err(CursorError::Malformed);
        };
        if *version != CURSOR_VERSION {
            return Err(CursorError::UnsupportedVersion(*version));
        }
        let got_kind = QueryKind::from_u8(*raw_kind).ok_or(CursorError::Malformed)?;
        let pos_len = usize::from(*pos_len);
        if pos_len > MAX_POSITION_BYTES || rest.len() != pos_len + MAC_LEN {
            return Err(CursorError::Malformed);
        }
        if got_kind != kind {
            return Err(CursorError::WrongKind);
        }
        let (position, tag) = rest.split_at(pos_len);
        let expected = self.mac(*version, kind, binding, position);
        // Constant time: no early exit that leaks how many bytes matched.
        let diff = expected
            .iter()
            .zip(tag)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if diff != 0 {
            return Err(CursorError::Invalid);
        }
        Ok(position.to_vec())
    }
}

/// A position that is a `u64` (a sequence number or row id).
#[must_use]
pub fn position_u64(v: u64) -> [u8; 8] {
    v.to_le_bytes()
}

pub fn read_position_u64(position: &[u8]) -> Result<u64, CursorError> {
    <[u8; 8]>::try_from(position)
        .map(u64::from_le_bytes)
        .map_err(|_| CursorError::Malformed)
}

/// What a client sends: how many, and where it left off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    pub limit: Option<u32>,
    pub cursor: Option<QueryCursor>,
}

impl PageRequest {
    /// The page size to use (default when absent, never zero, never above the kind's ceiling) and
    /// the position to resume from (`None` for the first page).
    pub fn resolve(
        &self,
        codec: &CursorCodec,
        kind: QueryKind,
        binding: &[u8],
    ) -> Result<(u32, Option<Vec<u8>>), CursorError> {
        let limit = self
            .limit
            .unwrap_or_else(|| kind.default_page())
            .clamp(1, kind.max_page());
        let position = self
            .cursor
            .as_ref()
            .map(|c| codec.decode(c, kind, binding))
            .transpose()?;
        Ok((limit, position))
    }
}

/// One page of results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// `None` on the last page.
    pub next: Option<QueryCursor>,
}

impl<T> Page<T> {
    /// Build a page from a query that fetched **`limit + 1`** rows: if the extra row came back there
    /// is more, and the cursor resumes after the last row that is kept.
    pub fn from_fetched(
        mut fetched: Vec<T>,
        limit: u32,
        next_from_last_kept: impl FnOnce(&T) -> Result<QueryCursor, CursorError>,
    ) -> Result<Self, CursorError> {
        let limit = limit as usize;
        if fetched.len() <= limit {
            return Ok(Self {
                items: fetched,
                next: None,
            });
        }
        fetched.truncate(limit);
        let next = fetched.last().map(next_from_last_kept).transpose()?;
        Ok(Self {
            items: fetched,
            next,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codec(k: u8) -> CursorCodec {
        CursorCodec::new([k; 32])
    }

    #[test]
    fn a_cursor_round_trips_its_position() {
        let c = codec(1);
        let cur = c
            .encode(QueryKind::MessageHistory, b"conv-1", &position_u64(4242))
            .unwrap();
        let pos = c
            .decode(&cur, QueryKind::MessageHistory, b"conv-1")
            .unwrap();
        assert_eq!(read_position_u64(&pos), Ok(4242));
        assert!(cur.as_bytes().len() <= MAX_CURSOR_BYTES);
    }

    #[test]
    fn altering_any_single_byte_invalidates_the_cursor() {
        let c = codec(1);
        let good = c
            .encode(QueryKind::TransferHistory, b"x", &position_u64(7))
            .unwrap();
        for i in 0..good.as_bytes().len() {
            let mut bytes = good.as_bytes().to_vec();
            bytes[i] ^= 0x01;
            let bad = QueryCursor::from_wire(bytes).unwrap();
            assert!(
                c.decode(&bad, QueryKind::TransferHistory, b"x").is_err(),
                "flipping byte {i} must not yield a usable cursor"
            );
        }
    }

    #[test]
    fn a_cursor_cannot_be_forged_replayed_elsewhere_or_used_for_another_query() {
        let c = codec(1);
        let cur = c
            .encode(QueryKind::MessageHistory, b"conv-A", &position_u64(10))
            .unwrap();
        // Another conversation, another kind, another daemon run (a different key).
        assert_eq!(
            c.decode(&cur, QueryKind::MessageHistory, b"conv-B"),
            Err(CursorError::Invalid)
        );
        assert_eq!(
            c.decode(&cur, QueryKind::DeviceAudit, b"conv-A"),
            Err(CursorError::WrongKind)
        );
        assert_eq!(
            codec(2).decode(&cur, QueryKind::MessageHistory, b"conv-A"),
            Err(CursorError::Invalid)
        );
        // A hand-built cursor with a plausible layout but no valid MAC.
        let mut forged = vec![CURSOR_VERSION, QueryKind::MessageHistory as u8, 8];
        forged.extend(position_u64(0));
        forged.extend([0u8; MAC_LEN]);
        let forged = QueryCursor::from_wire(forged).unwrap();
        assert_eq!(
            c.decode(&forged, QueryKind::MessageHistory, b"conv-A"),
            Err(CursorError::Invalid)
        );
    }

    #[test]
    fn the_binding_and_position_cannot_be_shifted_into_each_other() {
        let c = codec(1);
        // ("ab", "c") and ("a", "bc") concatenate identically; the length prefixes must keep them apart.
        let cur = c.encode(QueryKind::DeviceAudit, b"ab", b"c").unwrap();
        assert!(c.decode(&cur, QueryKind::DeviceAudit, b"a").is_err());
        assert_eq!(c.decode(&cur, QueryKind::DeviceAudit, b"ab").unwrap(), b"c");
    }

    #[test]
    fn oversized_short_and_unknown_version_cursors_are_refused_cheaply() {
        let c = codec(1);
        assert_eq!(
            QueryCursor::from_wire(vec![0; MAX_CURSOR_BYTES + 1]),
            Err(CursorError::TooLong)
        );
        for bytes in [vec![], vec![1], vec![1, 1], vec![1, 1, 0]] {
            let cur = QueryCursor::from_wire(bytes).unwrap();
            assert_eq!(
                c.decode(&cur, QueryKind::MessageHistory, b""),
                Err(CursorError::Malformed)
            );
        }
        let good = c
            .encode(QueryKind::MessageHistory, b"", &position_u64(1))
            .unwrap();
        let mut v2 = good.as_bytes().to_vec();
        v2[0] = 2;
        assert_eq!(
            c.decode(
                &QueryCursor::from_wire(v2).unwrap(),
                QueryKind::MessageHistory,
                b""
            ),
            Err(CursorError::UnsupportedVersion(2))
        );
        let mut unknown_kind = good.as_bytes().to_vec();
        unknown_kind[1] = 99;
        assert_eq!(
            c.decode(
                &QueryCursor::from_wire(unknown_kind).unwrap(),
                QueryKind::MessageHistory,
                b""
            ),
            Err(CursorError::Malformed)
        );
        assert_eq!(
            c.encode(QueryKind::MessageHistory, b"", &[0; MAX_POSITION_BYTES + 1]),
            Err(CursorError::PositionTooLong)
        );
        // A length byte that lies about the position.
        let mut lying = good.as_bytes().to_vec();
        lying[2] = 3;
        assert_eq!(
            c.decode(
                &QueryCursor::from_wire(lying).unwrap(),
                QueryKind::MessageHistory,
                b""
            ),
            Err(CursorError::Malformed)
        );
    }

    #[test]
    fn page_size_is_defaulted_and_clamped_per_kind() {
        let c = codec(1);
        let size = |limit| {
            PageRequest {
                limit,
                cursor: None,
            }
            .resolve(&c, QueryKind::TransferHistory, b"")
            .unwrap()
            .0
        };
        assert_eq!(size(None), 25);
        assert_eq!(
            size(Some(0)),
            1,
            "never an empty page that makes no progress"
        );
        assert_eq!(size(Some(40)), 40);
        assert_eq!(size(Some(u32::MAX)), 100, "never above the kind's ceiling");
        let audit = PageRequest {
            limit: Some(10_000),
            cursor: None,
        }
        .resolve(&c, QueryKind::DeviceAudit, b"")
        .unwrap()
        .0;
        assert_eq!(audit, 500);
    }

    #[test]
    fn resolve_checks_the_cursor_against_the_query() {
        let c = codec(1);
        let cur = c
            .encode(QueryKind::MessageHistory, b"A", &position_u64(5))
            .unwrap();
        let req = PageRequest {
            limit: Some(10),
            cursor: Some(cur),
        };
        let (limit, pos) = req.resolve(&c, QueryKind::MessageHistory, b"A").unwrap();
        assert_eq!((limit, read_position_u64(&pos.unwrap())), (10, Ok(5)));
        assert!(req.resolve(&c, QueryKind::MessageHistory, b"B").is_err());
    }

    #[test]
    fn walking_every_page_visits_each_row_once_and_the_last_page_has_no_cursor() {
        let c = codec(1);
        let rows: Vec<u64> = (1..=23).collect();
        let (mut seen, mut req) = (
            Vec::<u64>::new(),
            PageRequest {
                limit: Some(5),
                cursor: None,
            },
        );
        let mut pages = 0;
        loop {
            let (limit, after) = req.resolve(&c, QueryKind::MessageHistory, b"A").unwrap();
            let after = after.map(|p| read_position_u64(&p).unwrap()).unwrap_or(0);
            // The store query: rows after the position, fetching one extra.
            let fetched: Vec<u64> = rows
                .iter()
                .copied()
                .filter(|r| *r > after)
                .take(limit as usize + 1)
                .collect();
            let page = Page::from_fetched(fetched, limit, |last| {
                c.encode(QueryKind::MessageHistory, b"A", &position_u64(*last))
            })
            .unwrap();
            seen.extend(&page.items);
            pages += 1;
            match page.next {
                Some(next) => {
                    req = PageRequest {
                        limit: Some(5),
                        cursor: Some(next),
                    }
                }
                None => break,
            }
        }
        assert_eq!(seen, rows);
        assert_eq!(pages, 5, "23 rows in pages of 5");
    }

    #[test]
    fn an_exact_multiple_of_the_page_size_does_not_produce_a_dangling_cursor() {
        let page = Page::from_fetched(vec![1u8, 2, 3], 3, |_| unreachable!()).unwrap();
        assert_eq!((page.items.len(), page.next), (3, None));
        let empty: Page<u8> = Page::from_fetched(vec![], 3, |_| unreachable!()).unwrap();
        assert_eq!((empty.items.len(), empty.next), (0, None));
    }
}
