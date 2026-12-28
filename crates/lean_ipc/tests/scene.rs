//! The look of a page as the browser puts it together, and what it refuses.

mod common;

use common::{change, Random};
use lean_ipc::scene::{Change, Head, Painting, Part, Pixels, PxRect, Row, View, MAX_PIECE};
use lean_ipc::{Credit, Fault, Incoming, Numbers, Table};

fn row(row: u32, look: u64) -> Row {
    Row { row, looks: vec![look, look, look], before: vec![], fresh: true }
}

fn empty(revision: u64) -> Change {
    Change { rows: vec![], gone: vec![], layers: None, moving: None, ..change(revision) }
}

#[test]
fn changes_add_up() {
    let mut view = View::default();
    view.apply(change(1)).unwrap();
    assert_eq!((view.revision(), view.layout(), view.row(1).unwrap().looks[0]), (1, 3, 4));
    view.apply(Change { rows: vec![row(1, 20)], gone: vec![0], ..empty(2) }).unwrap();
    assert!(view.row(0).is_none());
    assert_eq!(view.row(1).unwrap().looks, [20, 20, 20]);
    // Nothing new about these.
    assert_eq!((view.layers().unwrap().len(), view.moving().len()), (1, 1));
    view.apply(Change { layers: Some(vec![]), moving: Some(vec![]), ..empty(3) }).unwrap();
    assert_eq!((view.layers().unwrap().len(), view.moving().len()), (0, 0));
    // Another size: rows of the old one are gone.
    let mut other = empty(4);
    other.geometry.content.1 = 2000;
    view.apply(other).unwrap();
    assert!(view.row(1).is_none());
}

#[test]
fn a_wrong_change_changes_nothing() {
    let mut view = View::default();
    assert!(view.apply(change(2)).is_err());
    assert!(view.geometry().is_none());
    view.apply(change(1)).unwrap();
    assert!(view.apply(change(1)).is_err());
    assert!(view.apply(change(3)).is_err());
    // 1000 pixels are 4 rows, 600 are 3 columns.
    assert!(view.apply(Change { rows: vec![row(0, 9), row(4, 9)], ..empty(2) }).is_err());
    let wide = Row { looks: vec![9; 4], ..row(0, 9) };
    assert!(view.apply(Change { rows: vec![wide], ..empty(2) }).is_err());
    assert_eq!((view.revision(), view.row(0).unwrap().looks[0]), (1, 1));
    view.apply(empty(2)).unwrap();
}

#[test]
fn rows_do_not_pile_up() {
    let mut view = View::default();
    let mut long = empty(1);
    long.geometry.content = (256 * 1024, 1 << 29);
    view.apply(long.clone()).unwrap();
    let full = |n: u32| Row { looks: vec![1; 1024], ..row(n, 0) };
    let fault = (0..1000).find_map(|n| {
        view.apply(Change { revision: n + 2, rows: vec![full(n as u32)], ..long.clone() }).err()
    });
    assert_eq!(fault, Some(Fault::Long("tiles")));
    // Rows without tiles take memory as well.
    let mut view = View::default();
    let bare = |row| Row { row, looks: vec![], before: vec![], fresh: true };
    let fault = (0..128).find_map(|n| {
        let rows = (0..16_000).map(|i| bare(n as u32 * 16_000 + i)).collect();
        view.apply(Change { revision: n + 1, rows, ..long.clone() }).err()
    });
    assert_eq!(fault, Some(Fault::Long("tiles")));
}

#[test]
fn pictures_have_the_size_that_was_asked_for() {
    let mut view = View::default();
    view.apply(change(1)).unwrap();
    // The last tile of a row: 600 - 512.
    let tile = Part::Tile { look: 3, column: 2, row: 0 };
    assert_eq!(view.size(&tile), Some((88, 256)));
    assert_eq!(view.size(&Part::Tile { look: 2, column: 2, row: 0 }), None);
    assert_eq!(view.size(&Part::Layer { look: 10 }), Some((600, 80)));
    let moving = |width| Part::Moving { id: 1, look: 11, scale: 1.0, region: PxRect { width, height: 1 << 20, ..PxRect::default() } };
    assert_eq!(view.size(&moving(4)), Some((4, 1 << 20)));
    assert_eq!((view.size(&moving(0)), view.size(&moving(1 << 29))), (None, None));

    let size = (300, 300);
    let bytes = vec![7; 300 * 300 * 4];
    let head = |pixels| Head { size, pixels };
    let mut p = Painting::new(size);
    assert!(p.head(&head(Pixels::Plain)).unwrap().is_none());
    let mut pieces = bytes.chunks(MAX_PIECE).map(|b| p.piece(b).unwrap()).collect::<Vec<_>>();
    assert_eq!(pieces.pop().flatten().unwrap().bytes, bytes);
    assert!(pieces.iter().all(Option::is_none));
    assert!(p.piece(&[1]).is_err());

    let solid = Painting::new(size).head(&head(Pixels::Solid([1; 4]))).unwrap();
    assert!(solid.is_some_and(|s| s.bytes.is_empty()));
    let fails = |pixels| Painting::new(size).head(&head(pixels)).is_err();
    assert!(fails(Pixels::Lz4(0)) && fails(Pixels::Lz4(bytes.len() as u32 + 1)));
    assert!(Painting::new((300, 299)).head(&head(Pixels::Plain)).is_err());
    let mut p = Painting::new(size);
    assert!(p.piece(&[1]).is_err());
    p.head(&head(Pixels::Lz4(3))).unwrap();
    // All of what is left, or a full one.
    assert!(p.piece(&[1; 2]).is_err());
    assert!(p.head(&head(Pixels::Lz4(3))).is_err() && p.piece(&[]).is_err() && p.piece(&[1; 4]).is_err());
    assert_eq!(p.piece(&[1; 3]).unwrap().unwrap().bytes, [1; 3]);
}

#[test]
fn the_backdrop_is_a_second_plane_within_the_same_limit() {
    let head = |size| Head { size, pixels: Pixels::Layered };
    let mut row = Painting::new((2, 1));
    assert!(row.head(&head((2, 1))).unwrap().is_none());
    assert!(row.piece(&[1; 8]).is_err());
    assert_eq!(row.piece(&[1; 16]).unwrap().unwrap().bytes.len(), 16);
    let large = (2048, 2048);
    assert!(Painting::new(large).head(&head(large)).is_err());
}

#[test]
fn numbers_are_given_once() {
    let numbers = Numbers::of_browser(7);
    let base = 7 << 32;
    let mut t = Table::new(&numbers, 2);
    let (a, b) = (t.insert('a').unwrap(), t.insert('b').unwrap());
    assert_eq!((a, b, t.insert('c')), (base + 1, base + 2, Err('c')));
    assert_eq!(t.remove(a), Ok('a'));
    assert!(t.remove(a).is_err() && t.get(a).is_err() && t.get(0).is_err());
    assert_eq!((t.is_past(a), t.is_past(b), t.is_past(0), t.is_past(base + 3)), (true, false, false, false));
    assert_eq!(t.insert('c'), Ok(base + 3));
    assert_eq!(t.drain().collect::<Vec<_>>(), [(base + 2, 'b'), (base + 3, 'c')]);
    assert!(t.is_empty() && t.is_past(base + 3));
}

#[test]
fn a_number_means_one_thing() {
    let numbers = Numbers::of_browser(1);
    let (mut questions, mut streams) = (Table::new(&numbers, 8), Table::new(&numbers, 8));
    let mut other_tab = Table::new(&Numbers::of_browser(2), 8);
    let mut helper = Table::new(&Numbers::of_helper(1), 8);
    let all = [questions.insert(()), streams.insert(()), other_tab.insert(()), helper.insert(())].map(Result::unwrap);
    for (i, n) in all.into_iter().enumerate() {
        let found = [questions.get(n), streams.get(n), other_tab.get(n), helper.get(n)].map(|f| f.is_ok());
        assert_eq!(found, [i == 0, i == 1, i == 2, i == 3]);
    }
    assert!(!questions.is_past(all[2]) && !questions.is_past(all[3]) && !other_tab.is_past(all[0]));
}

#[test]
fn tiny_pieces_cost_more_than_their_bytes() {
    let mut stream = Incoming::default();
    stream.granted(1 << 20);
    let pieces = std::iter::from_fn(|| stream.data(1).ok()).count();
    assert!((1 << 13..1 << 15).contains(&pieces), "{pieces}");
}

#[test]
fn a_stream_sends_what_was_granted() {
    let (mut out, mut into, mut random) = (Credit::default(), Incoming::default(), Random(3));
    let mut sent = 0;
    while sent < 1 << 20 {
        let n = random.below(9000) as u64;
        into.granted(n);
        out.grant(n).unwrap();
        let now = out.take(random.below(9000));
        if now > 0 {
            into.data(now).unwrap();
        }
        sent += now;
    }
    let rest = out.take(usize::MAX);
    assert!(rest == 0 || into.data(rest).is_ok());
    assert!(into.data(1).is_err() && into.data(0).is_err());
    into.end().unwrap();
    into.granted(10);
    assert!(into.data(1).is_err() && into.end().is_err());
    assert!(out.grant(u64::MAX).is_err());
}
