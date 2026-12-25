//! Which layout an answer of a page process is about. The page may be laid out anew
//! while the browser asks for a row of the layout before; what comes then has the size
//! of the new one, or is a picture of the old one that has been overtaken. Neither is
//! of use, and neither is a fault.
//!
//! A page says `Laid` before it answers with that layout, and only once until it hears
//! `Shown`. So there is at most one newer layout, its size is known when the answer
//! comes, and everything of another size is still a fault.

use crate::tiles::TILE;

/// Most answers in a row that are of no use. After each, the rows of the newer layout
/// are asked for, and no other can come before these.
const MAX_OLD: u32 = 64;

/// The size of the picture of a row, for content of this size.
fn row_size((width, height): (u32, u32), row: u32) -> (u32, u32) {
    (width, height.saturating_sub(row.saturating_mul(TILE)).min(TILE))
}

#[derive(Default)]
pub(super) struct Order {
    /// The page has not heard `Shown` about its last layout.
    unshown: bool,
    /// The content of a layout that has come but waits to be looked at.
    next: Option<(u32, u32)>,
    /// Answers in a row that were of no use.
    old: u32,
}

impl Order {
    /// A layout is looked at now.
    pub(super) fn begin(&mut self) {
        (self.unshown, self.next) = (true, None);
    }

    /// The page hears that this is done.
    pub(super) fn shown(&mut self) {
        self.unshown = false;
    }

    /// A layout has come while a row was waited for.
    pub(super) fn comes(&mut self, content: (u32, u32)) -> Result<(), String> {
        if std::mem::replace(&mut self.unshown, true) {
            return Err("a layout before the last one was taken in".into());
        }
        self.next = Some(content);
        Ok(())
    }

    /// Whether a newer layout waits, so that no row of this one is of use.
    pub(super) fn is_old(&self) -> bool {
        self.next.is_some()
    }

    /// Whether a picture of this size is one of the newer layout.
    pub(super) fn is_of_next(&self, row: u32, size: (u32, u32)) -> bool {
        self.next.is_some_and(|content| row_size(content, row) == size)
    }

    /// A row is answered. Returns whether the answer is of use.
    pub(super) fn answered(&mut self) -> Result<bool, String> {
        self.old = if self.is_old() { self.old + 1 } else { 0 };
        if self.old > MAX_OLD {
            return Err("the page process only answers about other layouts".into());
        }
        Ok(self.old == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown() -> Order {
        let mut order = Order::default();
        order.begin();
        order.shown();
        order
    }

    #[test]
    fn a_page_that_grows_meanwhile_is_no_fault() {
        let mut order = shown();
        assert!(!order.is_old() && !order.is_of_next(0, (900, TILE)));
        order.comes((900, TILE + 10)).unwrap();
        assert!(order.is_old() && order.is_of_next(0, (900, TILE)) && order.is_of_next(1, (900, 10)));
        // Nothing else passes for it.
        assert!(!order.is_of_next(1, (900, TILE)) && !order.is_of_next(0, (901, TILE)));
        assert_eq!(order.answered(), Ok(false));
        order.begin();
        assert!(!order.is_of_next(0, (900, TILE)));
        assert_eq!(order.answered(), Ok(true));
    }

    #[test]
    fn layouts_come_one_at_a_time() {
        let mut order = shown();
        order.comes((1, 1)).unwrap();
        assert!(order.comes((2, 2)).is_err());
        let mut order = shown();
        order.begin();
        assert!(order.comes((2, 2)).is_err(), "while its rows are asked for");
    }

    #[test]
    fn answers_of_no_use_have_a_limit() {
        let mut order = shown();
        let mut round = |answers: bool| {
            order.comes((1, 1)).unwrap();
            let old = order.answered();
            order.begin();
            if answers {
                assert_eq!(order.answered(), Ok(true));
            }
            order.shown();
            old
        };
        assert!((0..MAX_OLD * 2).all(|_| round(true).is_ok()));
        assert!((0..MAX_OLD).all(|_| round(false).is_ok()));
        assert!(round(false).is_err());
    }
}
