//! Keyset pagination shared by every list method of every port.
//!
//! A repository returns an opaque [`PageCursor`] (its keyset position). The HTTP layer signs it
//! into the client-facing `pageToken`, so clients can never forge a position.

/// Opaque position produced by the repository that listed the page. Only that repository can
/// interpret it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PageCursor(pub String);

/// Which page to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRequest {
    /// Continue after this position; `None` for the first page.
    pub after: Option<PageCursor>,
    /// Maximum items, at least 1.
    pub limit: u16,
}

impl PageRequest {
    pub const MAX_LIMIT: u16 = 1000;

    /// The first page with `limit` items, clamped to `1..=1000`.
    pub fn first(limit: u16) -> Self {
        Self {
            after: None,
            limit: limit.clamp(1, Self::MAX_LIMIT),
        }
    }

    /// The page after `cursor`.
    pub fn after(cursor: PageCursor, limit: u16) -> Self {
        Self {
            after: Some(cursor),
            ..Self::first(limit)
        }
    }

    pub fn limit_usize(&self) -> usize {
        usize::from(self.limit)
    }
}

/// One page of results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// `None` on the last page.
    pub next: Option<PageCursor>,
}

impl<T> Page<T> {
    pub fn last(items: Vec<T>) -> Self {
        Self { items, next: None }
    }

    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Page<U> {
        Page {
            items: self.items.into_iter().map(f).collect(),
            next: self.next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_clamped() {
        assert_eq!(PageRequest::first(0).limit, 1);
        assert_eq!(PageRequest::first(5000).limit, 1000);
        assert_eq!(PageRequest::after(PageCursor("x".into()), 50).limit, 50);
    }
}
