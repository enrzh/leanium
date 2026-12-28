//! PDF files, with the real program, which cargo builds for this test.
#![cfg(target_os = "macos")]

use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lean_decode::end_idle;
use lean_decode::papers::{Paper, Refused};
use lean_ipc::media::To;
use lean_sys::papers::Cut;

/// `end_idle` is for all processes of this one.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

const FONT: &str = "/Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";

/// A file with a page of 300 x 200 points for each of these drawings.
fn pdf(pages: &[&str], trailer: &str) -> Arc<[u8]> {
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_owned(), format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len())];
    for (i, drawing) in pages.iter().enumerate() {
        // A comment at the start of a drawing has more entries for its page.
        let more = drawing.strip_prefix('%').and_then(|d| d.lines().next()).unwrap_or("");
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents {} 0 R {FONT} {more} >>", 4 + 2 * i));
        objects.push(format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()));
    }
    objects_pdf(objects, trailer)
}

fn objects_pdf(objects: Vec<String>, trailer: &str) -> Arc<[u8]> {
    let (mut out, mut places) = ("%PDF-1.4\n".to_owned(), String::new());
    for (i, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let (at, count) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {count}\n0000000000 65535 f \n{places}trailer\n<< /Size {count} /Root 1 0 R {trailer}>>\nstartxref\n{at}\n%%EOF\n");
    out.into_bytes().into()
}

const RED: &str = "1 0 0 rg 0 0 300 200 re f";
const BLUE: &str = "0 0 1 rg 0 0 300 200 re f";
const SMALL: Cut = Cut { page: (30.0, 20.0), corner: (0.0, 0.0), size: (30, 20) };

/// The colour in the middle of a page.
fn color(paper: &Paper, page: u32) -> Option<[u8; 4]> {
    let pixels = paper.draw(page, &SMALL)?;
    let at = (10 * 30 + 15) * 4;
    pixels.get(at..at + 4)?.try_into().ok()
}

fn end(process: u32) {
    assert!(Command::new("/bin/kill").args(["-9", &process.to_string()]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(200));
}

#[test]
fn pages_are_drawn_and_the_process_comes_and_goes() {
    let _alone = alone();
    let paper = Paper::open(pdf(&[RED, BLUE, ""], "")).unwrap();
    assert_eq!((paper.count(), paper.sizes()), (3, &[(300.0, 200.0); 3][..]));
    let colors = || [0, 1, 2].map(|n| color(&paper, n).unwrap());
    let good = [[255, 0, 0, 255], [0, 0, 255, 255], [255; 4]];
    assert_eq!(colors(), good);
    let first = paper.process().unwrap();
    // Without work it ends, and there is another one for the next page.
    end_idle();
    assert_eq!(paper.process(), None);
    assert_eq!(colors(), good);
    let second = paper.process().unwrap();
    assert_ne!(first, second);
    // One that is killed is not the fault of the page.
    end(second);
    assert_eq!(colors(), good);
    assert_eq!((paper.failed(), paper.is_lost()), (0, false));
    // A page that there is not, and more pixels than allowed.
    assert!(paper.draw(3, &SMALL).is_none());
    assert!(paper.draw(0, &Cut { page: (1e5, 1e5), corner: (0.0, 0.0), size: (10_000, 10_000) }).is_none());
    // A piece from the middle of a large page.
    let piece = paper.draw(1, &Cut { page: (6000.0, 4000.0), corner: (-2048.0, -1024.0), size: (1024, 1024) }).unwrap();
    assert!(piece.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 255, 255]));
}

#[test]
fn print_beyond_the_initial_sizes() {
    let _alone = alone();
    let mut pages = vec![RED; lean_ipc::media::MAX_SHEETS];
    pages.push(BLUE);
    let paper = Paper::open(pdf(&pages, "")).unwrap();
    assert_eq!(paper.sizes().len(), pages.len() - 1);
    assert_eq!(color(&paper, paper.count() - 1), Some([0, 0, 255, 255]));
    assert_eq!(color(&paper, paper.count()), None);
}

#[test]
fn files_that_are_refused() {
    let _alone = alone();
    let bytes = |c: &str| format!("<{}>", c.repeat(32));
    let locked = format!("/Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O {} /U {} >> /ID [<01> <01>] ", bytes("41"), bytes("42"));
    let why = |bytes: Arc<[u8]>| Paper::open(bytes).err();
    assert_eq!(why(pdf(&[RED], &locked)), Some(Refused::Locked));
    assert_eq!(why(Arc::from(&b"%PDF-1.4 bill"[..])), Some(Refused::Damaged));
    assert_eq!(why(Arc::from(&b""[..])), Some(Refused::Damaged));
    assert_eq!(why(vec![b' '; lean_ipc::media::MAX_PAPER + 1].into()), Some(Refused::Large));
}

/// Kills every process that there is for these files while `f` runs.
fn hunted<R>(f: impl FnOnce() -> R) -> R {
    let over = Arc::new(AtomicU32::new(0));
    let theirs = over.clone();
    let hunt = move || {
        let own = std::process::id().to_string();
        while theirs.load(Ordering::Acquire) == 0 {
            let _ = Command::new("/usr/bin/pkill").args(["-9", "-P", &own, "-f", "leanium-decode papers"]).status();
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let hunters: Vec<_> = (0..8).map(|_| std::thread::spawn(hunt.clone())).collect();
    let result = f();
    over.store(1, Ordering::Release);
    hunters.into_iter().for_each(|h| h.join().unwrap());
    result
}

#[test]
fn a_file_that_ends_its_process_again_and_again_is_given_up() {
    let _alone = alone();
    // Else a page may be drawn before anybody has found its process.
    let slow = format!("{RED}\n").repeat(20_000);
    let paper = Paper::open(pdf(&[slow.as_str(); 6], "")).unwrap();
    let rung = Arc::new(AtomicU32::new(0));
    let theirs = rung.clone();
    paper.watch(move || {
        theirs.fetch_add(1, Ordering::Relaxed);
    });
    end_idle();
    let drawn = hunted(|| (0..6).filter(|n| paper.draw(*n, &SMALL).is_some()).count());
    assert_eq!(drawn, 0);
    assert!(paper.is_lost());
    assert_eq!((paper.failed(), rung.load(Ordering::Relaxed)), (3, 3));
    // It stays so.
    assert!(color(&paper, 5).is_none());
    assert_eq!(paper.process(), None);
}

#[test]
fn text_is_read_behind_the_fence() {
    let _alone = alone();
    let text = "%/Annots [<< /Type /Annot /Subtype /Link /Rect [20 145 100 175] /A << /S /URI /URI (https://a.test/) >> >>]\nBT /F 24 Tf 20 150 Td (Hello) Tj ET";
    let paper = Paper::open(pdf(&[text, RED], "")).unwrap();
    let words = paper.words(0).unwrap();
    assert_eq!((words.text.as_str(), words.boxes.len(), words.links.len()), ("Hello", 5, 1));
    assert_eq!(words.links[0].to, To::Web("https://a.test/".into()));
    // It draws as before, and there is another process once this one has ended.
    assert_eq!(color(&paper, 1), Some([255, 0, 0, 255]));
    end_idle();
    assert_eq!(paper.process(), None);
    assert_eq!(paper.words(0), Some(words));
    assert_eq!(paper.words(1).map(|w| w.text), Some(String::new()));
    assert!(paper.words(2).is_none());
    assert_eq!((paper.failed(), paper.is_lost()), (0, false));
}

/// The browser is an app, where the system treats a program otherwise than where cargo puts it.
/// So this runs the test for the text and the one for fields again, from inside of one.
#[test]
fn an_app_reads_text_and_draws_fields_too() {
    let own = std::env::current_exe().unwrap();
    let dir = std::env::temp_dir().join(format!("leanium-decode-app-{}", std::process::id()));
    let app = dir.join("Some.app/Contents");
    for part in ["MacOS", "Helpers"] {
        std::fs::create_dir_all(app.join(part)).unwrap();
    }
    let info = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>some</string>\
        <key>CFBundleIdentifier</key><string>test.leanium.some</string><key>CFBundlePackageType</key><string>APPL</string></dict></plist>";
    std::fs::write(app.join("Info.plist"), info).unwrap();
    std::fs::copy(&own, app.join("MacOS/some")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_leanium-decode"), app.join("Helpers/leanium-decode")).unwrap();
    let names = ["text_is_read_behind_the_fence", "what_is_in_a_field_is_drawn_with_the_page"];
    let out = Command::new(app.join("MacOS/some")).arg("--exact").args(names).output();
    std::fs::remove_dir_all(&dir).unwrap();
    let out = out.unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("2 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn text_that_ends_its_process_does_not_keep_pages_from_being_drawn() {
    let _alone = alone();
    let slow = format!("BT /F 9 Tf 20 150 Td ({}) Tj ET\n", "Hello wide world ".repeat(20)).repeat(200);
    let paper = Paper::open(pdf(&[slow.as_str(); 5], "")).unwrap();
    end_idle();
    assert_eq!(hunted(|| (0..4).filter(|n| paper.words(*n).is_some()).count()), 0);
    // No text any more, of no page.
    assert!(paper.words(4).is_none());
    assert_eq!((paper.failed(), paper.is_lost()), (0, false));
    assert!(color(&paper, 4).is_some());
}

fn form_file(kids: &str) -> Arc<[u8]> {
    objects_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R 7 0 R 8 0 R] /NeedAppearances true >> >>".into(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >>".into(),
        format!("<< /T (code) /FT /Tx /Ff 16777218 /MaxLen 4 /V (AB) /Kids [{kids}] >>"),
        "<< /Subtype /Widget /Parent 4 0 R /Rect [10 150 100 180] /AA << /K << /S /JavaScript /JS (forbidden) >> >> >>".into(),
        "<< /Subtype /Widget /T (note) /FT /Tx /Ff 4097 /V (fixed) /Rect [10 100 100 140] >>".into(),
        "<< /Subtype /Widget /T (ok) /FT /Btn /V /Yes /Rect [10 70 30 90] >>".into(),
        "<< /Subtype /Widget /T (pick) /FT /Ch /Opt [(A) [(B) (Bee)]] /V (B) /Rect [10 30 100 60] >>".into(),
    ], "")
}

#[test]
fn fields_are_bounded_and_inherit_values() {
    use lean_ipc::media::fields::Kind;
    let _guard = alone();
    let paper = Paper::open(form_file("5 0 R")).unwrap();
    let fields = paper.fields();
    assert_eq!(fields.len(), 4);
    assert_eq!((&fields[0].kind, fields[0].value.as_str(), fields[0].max), (&Kind::Comb, "AB", 4));
    assert!(fields[0].required && !fields[0].painted);
    assert!(fields[1].locked && fields[1].kind == Kind::Lines);
    assert_eq!(fields[2].value, "1");
    assert_eq!(fields[3].kind, Kind::Choice(vec!["A".into(), "Bee".into()]));
    assert_eq!(fields[3].value, "1");
    assert_eq!(paper.notes(), Default::default());
    // One that goes round in a circle is left out, and the others stay.
    let round = Paper::open(form_file("4 0 R")).unwrap();
    assert_eq!(round.fields().iter().map(|f| f.value.as_str()).collect::<Vec<_>>(), ["fixed", "1", "1"]);
}

#[test]
fn incremental_form_copy_reopens_and_keeps_the_original_prefix() {
    let _guard = alone();
    let original = form_file("5 0 R");
    let paper = Paper::open(original.clone()).unwrap();
    let mut values: Vec<_> = paper.fields().iter().map(|f| f.value.clone()).collect();
    values[0] = "XX)(".into();
    values[2] = "0".into();
    values[3] = "0".into();
    let copy = paper.filled(values.clone()).unwrap();
    let suffix = String::from_utf8_lossy(copy.strip_prefix(original.as_ref()).unwrap());
    assert!(suffix.contains("/Prev ") && suffix.contains("/AP ") && suffix.ends_with("%%EOF\n"));
    let reopened = Paper::open(copy.into()).unwrap();
    assert_eq!(reopened.fields().iter().map(|f| f.value.clone()).collect::<Vec<_>>(), values);
    values[0] = "12345".into();
    assert!(paper.filled(values.clone()).is_none());
    values[0] = "ok".into();
    values[1] = "changed".into();
    assert!(paper.filled(values).is_none());
}

#[test]
fn radio_widgets_share_a_value_and_get_separate_appearance_states() {
    use lean_ipc::media::fields::Kind;
    let _guard = alone();
    let data = objects_pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".into(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [5 0 R 6 0 R] >>".into(),
        "<< /T (colour) /FT /Btn /Ff 32768 /V /Red /Kids [5 0 R 6 0 R] >>".into(),
        "<< /Subtype /Widget /Parent 4 0 R /Rect [20 90 40 110] /AS /Red /AP << /N << /Red 7 0 R /Off 7 0 R >> >> >>".into(),
        "<< /Subtype /Widget /Parent 4 0 R /Rect [60 90 80 110] /AS /Off /AP << /N << /Blue 7 0 R /Off 7 0 R >> >> >>".into(),
        "<< /Subtype /Form /BBox [0 0 20 20] /Length 0 >>\nstream\n\nendstream".into(),
    ], "");
    let paper = Paper::open(data.clone()).unwrap();
    let [red, blue] = paper.fields() else { panic!("two widgets expected") };
    assert!(red.kind == Kind::Radio && red.group == blue.group && red.painted);
    assert_eq!((red.value.as_str(), blue.value.as_str()), ("1", "0"));
    let copy = paper.filled(vec!["0".into(), "1".into()]).unwrap();
    let suffix = String::from_utf8_lossy(copy.strip_prefix(data.as_ref()).unwrap());
    assert!(suffix.contains("/V /Blue") && suffix.contains("/AS /Off") && suffix.contains("/AS /Blue"));
}

/// The same objects as a file of today: a cross-reference stream, and all but streams in an
/// object stream, both packed as programs do that.
fn modern(objects: &[String]) -> Arc<[u8]> {
    let (pack, table) = (objects.len() + 1, objects.len() + 2);
    let mut out = b"%PDF-1.5\n".to_vec();
    let (mut head, mut body, mut packed) = (String::new(), String::new(), 0u16);
    let mut rows = vec![0u8, 0, 0, 0, 0, 0xff, 0xff];
    let row = |rows: &mut Vec<u8>, kind: u8, at: usize, last: u16| {
        rows.push(kind);
        rows.extend((at as u32).to_be_bytes());
        rows.extend(last.to_be_bytes());
    };
    for (i, object) in objects.iter().enumerate() {
        if object.ends_with("endstream") {
            row(&mut rows, 1, out.len(), 0);
            out.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
        } else {
            row(&mut rows, 2, pack, packed);
            packed += 1;
            head += &format!("{} {} ", i + 1, body.len());
            body += &format!("{object}\n");
        }
    }
    row(&mut rows, 1, out.len(), 0);
    let zip = |data: &[u8]| miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
    let data = zip(format!("{head}{body}").as_bytes());
    out.extend(format!("{pack} 0 obj\n<< /Type /ObjStm /N {packed} /First {} /Filter /FlateDecode /Length {} >>\nstream\n", head.len(), data.len()).bytes());
    out.extend(data);
    out.extend(b"\nendstream\nendobj\n");
    let at = out.len();
    row(&mut rows, 1, at, 0);
    // Each row as the difference to the one above.
    let mut above = [0u8; 7];
    let mut lines = Vec::new();
    for row in rows.chunks_exact(7) {
        lines.push(2);
        lines.extend(row.iter().zip(above).map(|(new, old)| new.wrapping_sub(old)));
        above.copy_from_slice(row);
    }
    let data = zip(&lines);
    let more = format!("/Info 2 0 R /ID [<0102> <0304>] /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 7 >> /Length {}", data.len());
    out.extend(format!("{table} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Root 1 0 R {more} >>\nstream\n", table + 1).bytes());
    out.extend(data);
    out.extend(format!("\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n").bytes());
    out.into()
}

/// One page of 300 x 200 with these fields, each an object from 4 on, and more objects.
fn fields_on_a_page(form: &str, fields: &[&str], more: &[&str]) -> Vec<String> {
    let numbers: String = (0..fields.len()).map(|i| format!("{} 0 R ", 4 + i)).collect();
    let mut objects = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{numbers}] {form} >> >>"),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [{numbers}] >>"),
    ];
    objects.extend(fields.iter().map(|f| format!("<< /Type /Annot /Subtype /Widget /F 4 {f} >>")));
    objects.extend(more.iter().map(|o| o.to_string()));
    objects
}

fn values(paper: &Paper) -> Vec<String> {
    paper.fields().iter().map(|f| f.value.clone()).collect()
}

#[test]
fn a_file_with_object_streams_is_filled_in_twice() {
    let _guard = alone();
    let objects = fields_on_a_page(
        "",
        &[
            "/T (name) /FT /Tx /Rect [10 150 200 180] /DA (/Helv 12 Tf 0 g)",
            "/T (ja) /FT /Btn /V /Off /AS /Off /Rect [10 100 30 120] /AP << /N << /J#61 6 0 R /Off 6 0 R >> >>",
        ],
        &["<< /Type /XObject /Subtype /Form /BBox [0 0 20 20] /Length 0 >>\nstream\n\nendstream"],
    );
    for original in [modern(&objects), objects_pdf(objects.clone(), "/Info 2 0 R /ID [<0102> <0304>] ")] {
        let paper = Paper::open(original.clone()).unwrap();
        assert_eq!(values(&paper), ["", "0"]);
        // Nothing has changed: the file itself.
        assert_eq!(paper.filled(values(&paper)).as_deref(), Some(&original[..]));
        let first = paper.filled(vec!["Jürgen Łódź".into(), "1".into()]).unwrap();
        assert!(first.starts_with(&original));
        let revision = String::from_utf8_lossy(&first[original.len()..]).into_owned();
        assert!(["/AS /J#61", "/Info 2 0 R", "/ID [", "/Prev "].iter().all(|part| revision.contains(part)), "{revision}");
        let again = Paper::open(first.clone().into()).unwrap();
        assert_eq!(values(&again), ["Jürgen Łódź", "1"]);
        assert!(again.fields().iter().all(|f| f.painted));
        let second = again.filled(vec!["漢字".into(), "0".into()]).unwrap();
        assert!(second.starts_with(&first));
        // There is no font for that behind the fence.
        assert!(String::from_utf8_lossy(&second[first.len()..]).contains("/NeedAppearances true"));
        assert_eq!(values(&Paper::open(second.into()).unwrap()), ["漢字", "0"]);
    }
}

#[test]
fn what_is_in_a_field_is_drawn_with_the_page() {
    let _guard = alone();
    let objects = fields_on_a_page("", &["/T (a) /FT /Tx /Ff 4096 /Rect [0 0 300 200] /DA (/Helv 40 Tf 0 g)"], &[]);
    let dark = |paper: &Paper| {
        let cut = Cut { page: (300.0, 200.0), corner: (0.0, 0.0), size: (300, 200) };
        paper.draw(0, &cut).unwrap().chunks(4).filter(|p| p[0] < 100).count()
    };
    let paper = Paper::open(modern(&objects)).unwrap();
    assert_eq!(dark(&paper), 0);
    let copy = Paper::open(paper.filled(vec!["ÄÖÜ".into()]).unwrap().into()).unwrap();
    assert!(dark(&copy) > 200, "{}", dark(&copy));
}

#[test]
fn what_is_said_of_a_form() {
    let _guard = alone();
    let field = "/T (a) /FT /Tx /V (\\200\\240) /Rect [10 10 90 40]";
    let form = "/SigFlags 3 /CO [4 0 R] /XFA [(datasets) 4 0 R]";
    let paper = Paper::open(modern(&fields_on_a_page(form, &[field], &[]))).unwrap();
    assert!(paper.notes().signed && paper.notes().calculates && !paper.notes().unread);
    assert_eq!(values(&paper), ["•€"]);
    // The same form for other programs would still have the old value.
    let copy = Paper::open(paper.filled(vec!["b".into()]).unwrap().into()).unwrap();
    assert_eq!(values(&copy), ["b"]);
    // A table that leads nowhere: the pages are there, the form is not.
    let mut objects = fields_on_a_page("", &[field], &[]);
    objects[1] = "<< /Type /Pages /Count 1 /Kids [3 0 R 3 0 R] >>".into();
    let paper = Paper::open(objects_pdf(objects, "")).unwrap();
    assert!(paper.notes().unread && paper.fields().is_empty() && !paper.sizes().is_empty());
    // Without a form nothing is said.
    let paper = Paper::open(pdf(&[""], "")).unwrap();
    assert!(paper.fields().is_empty() && paper.notes() == Default::default());
}

#[test]
fn parts_of_a_field_and_groups_agree() {
    let _guard = alone();
    let mut objects = fields_on_a_page("", &["/Parent 6 0 R /Rect [10 150 90 180]", "/Parent 6 0 R /Rect [10 100 90 130]"], &["<< /T (a) /FT /Tx /V (x) /Kids [4 0 R 5 0 R] >>"]);
    objects[0] = "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] >> >>".into();
    let paper = Paper::open(modern(&objects)).unwrap();
    assert_eq!(values(&paper), ["x", "x"]);
    assert_eq!(paper.fields()[0].group, paper.fields()[1].group);
    // Only one part was changed, and the other one has it, too.
    let copy = Paper::open(paper.filled(vec!["y".into(), "x".into()]).unwrap().into()).unwrap();
    assert_eq!(values(&copy), ["y", "y"]);
    assert!(paper.filled(vec!["y".into(), "z".into()]).is_none());
}
