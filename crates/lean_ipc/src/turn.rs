//! How a frame of another process is scaled and turned on the page (CSS `transform`). Where
//! its top left corner is belongs to its [`Place`](crate::far_frame::Place).

/// Larger or smaller nothing gets, so that sums stay numbers.
const MOST: f32 = 1e4;

/// The matrix `[a, b, c, d]` of CSS: a step to the right in the frame is `(a, b)` on the
/// page, one down is `(c, d)`. A frame that is upright and as large as it is has none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn([f32; 4]);

impl Turn {
    /// `None` for one that changes nothing, or that no frame can have.
    pub fn new(by: [f32; 4]) -> Option<Turn> {
        let changes = by.iter().zip([1.0, 0.0, 0.0, 1.0]).any(|(v, own)| (v - own).abs() > 1e-4);
        (changes && by.iter().all(|v| v.abs() <= MOST)).then_some(Turn(by))
    }

    /// Its four numbers.
    pub fn numbers(self) -> [f32; 4] {
        self.0
    }

    /// The most that a length grows along one of the axes of the frame.
    pub fn grows(self) -> f32 {
        let [a, b, c, d] = self.0;
        a.hypot(b).max(c.hypot(d))
    }
}

/// `inner`, and then `outer`.
pub fn both(outer: Option<Turn>, inner: Option<Turn>) -> Option<Turn> {
    let (Some(Turn([a, b, c, d])), Some(Turn(by))) = (outer, inner) else { return outer.or(inner) };
    let one = |x: f32, y: f32| (a * x + c * y, b * x + d * y);
    let ((a, b), (c, d)) = (one(by[0], by[1]), one(by[2], by[3]));
    Turn::new([a, b, c, d].map(|v| v.clamp(-MOST, MOST)))
}

/// Where a step in the frame leads on the page.
pub fn led(turn: Option<Turn>, (x, y): (f32, f32)) -> (f32, f32) {
    match turn {
        Some(Turn([a, b, c, d])) => (a * x + c * y, b * x + d * y),
        None => (x, y),
    }
}

/// What leads back from the page, as [`Turn::numbers`]. `None` if the frame is seen from its
/// edge, so that nothing does.
pub fn back(turn: Option<Turn>) -> Option<[f32; 4]> {
    let Some(Turn([a, b, c, d])) = turn else { return Some([1.0, 0.0, 0.0, 1.0]) };
    let size = a * d - b * c;
    let back = [d / size, -b / size, -c / size, a / size];
    (size.abs() > 1e-8 && back.iter().all(|v| v.is_finite())).then_some(back)
}

/// The box on the page around something that is `area` before it is turned around its top
/// left corner: `[x, y, width, height]`.
pub fn around(turn: Option<Turn>, area: [f32; 4]) -> [f32; 4] {
    if turn.is_none() {
        return area;
    }
    let [x, y, width, height] = area;
    let corners = [(width, 0.0), (0.0, height), (width, height)].map(|to| led(turn, to));
    let (mut from, mut to) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
    for corner in corners {
        from = (from.0.min(corner.0), from.1.min(corner.1));
        to = (to.0.max(corner.0), to.1.max(corner.1));
    }
    [x + from.0, y + from.1, to.0 - from.0, to.1 - from.1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_leads_there_leads_back() {
        let quarter = Turn::new([0.0, 1.0, -1.0, 0.0]);
        let double = Turn::new([2.0, 0.0, 0.0, 2.0]);
        assert_eq!(led(quarter, (10.0, 3.0)), (-3.0, 10.0));
        assert_eq!(led(both(quarter, double), (10.0, 3.0)), (-6.0, 20.0));
        assert_eq!(both(None, double), double);
        assert_eq!((double.unwrap().grows(), quarter.unwrap().grows()), (2.0, 1.0));
        let [a, b, c, d] = back(both(quarter, double)).unwrap();
        assert_eq!((a * -6.0 + c * 20.0, b * -6.0 + d * 20.0), (10.0, 3.0));
        assert_eq!(around(quarter, [100.0, 50.0, 30.0, 20.0]), [80.0, 50.0, 20.0, 30.0]);
        assert_eq!(around(None, [1.0, 2.0, 3.0, 4.0]), [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn nothing_that_cannot_be_is_a_turn() {
        assert_eq!(Turn::new([1.0, 0.0, 0.0, 1.0]), None);
        for wild in [f32::NAN, f32::INFINITY, -1e30] {
            assert_eq!(Turn::new([wild, 0.0, 0.0, 1.0]), None);
        }
        // On its edge, and so small that nothing is seen.
        assert_eq!(back(Turn::new([0.0, 0.0, 0.0, 1.0])), None);
        assert_eq!(back(Turn::new([1e-6, 0.0, 0.0, 1e-6])), None);
        let most = Turn::new([MOST; 4]);
        assert!(both(most, most).unwrap().numbers().iter().all(|v| *v <= MOST));
    }
}
