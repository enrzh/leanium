//! Exercise the real Browser and the same composition path as scripted windows.
//! Only inline pages and synthetic sleeping tabs, no system profile.
use super::*;
use crate::recover::{Saved, SavedTab, Wake};
use std::path::PathBuf;

fn window(private: bool) -> Browser {
    let saved = Saved::of(
        (0..32).map(|i| SavedTab {
            url: format!("about:blank#{i}"),
            title: format!("Überprüfung der Geräteeinstellungen und Berechtigungen {i}"),
            wake: Wake::Asked,
            ..Default::default()
        }),
        0,
    );
    let options = Options {
        local_only: true,
        file_opener: Some(crate::downloads::FileOpener(Arc::new(|_| panic!("unexpected open")))),
        private,
        saved,
        system_pressure: false,
        languages: vec!["de-DE".into()],
        ..Default::default()
    };
    Browser::new(options, (940, 520), 1.0, Arc::new(|| {}))
}

fn click(b: &mut Browser, zone: Zone) {
    let w = b.size.0 as f32 / b.scale;
    let r = ui::place_of(zone, w, b.ends, b.tab_row(), false);
    let (x, y) = (r.x + r.width / 2.0, r.y + r.height / 2.0);
    assert_eq!(b.zone_at(x, y), Some(zone));
    b.pointer_moved(x, y);
    let now = Instant::now();
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
}

fn wait_for(b: &mut Browser, title: &str) {
    wait_for_frame(b, title, |_| true);
}

fn wait_for_frame(b: &mut Browser, title: &str, ready: impl Fn(&[u32]) -> bool) {
    let start = Instant::now();
    let mut pixels = vec![0; (b.size.0 * b.size.1) as usize];
    loop {
        let now = Instant::now();
        b.update(now);
        if b.needs_frame() {
            b.draw(&mut pixels, now);
        }
        if b.complete()
            && b.title() == title
            && ready(&pixels)
            && b.shown()
                .is_some_and(|s| s.next.is_none() && s.info.viewport == b.viewport())
        {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "waiting for {title}, got {}",
            b.title()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn output() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = if root.ends_with("rune-probe") {
        root.parent().unwrap()
    } else {
        &root
    };
    let backend = if cfg!(feature = "rune-ui") { "rune" } else { "baseline" };
    root.join("../../target/rune-frames").join(backend)
}

#[test]
fn local_window_frames() {
    let dir = output();
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(feature = "rune-ui")]
    let mut index = String::from("png,width,height,reference,changed_bar_pixels,changed_content_pixels,archive_bar_delta,archive_page_delta,archive_layout_width\n");
    let mut measurements = String::from("width,dark,private,redraw_us,process_rss_bytes\n");
    let page = crate::pages::data_url(concat!(
        "<!doctype html><meta charset=utf-8><title>Leseliste</title>",
        "<style>body{margin:8%;font:16px/1.6 system-ui;color:#222;background:white}",
        "@media(prefers-color-scheme:dark){body{color:white;background:#202124}}</style>",
        "<h1>Leseliste</h1><p>Diese Seite ist lokal. Sie enthält keine externen Ressourcen.</p>"
    ));
    for private in [false, true] {
        let mut b = window(private);
        assert_eq!(b.is_private(), private);
        b.navigate(&page, Instant::now());
        for width in [360, 480, 940, 1280] {
            b.resize((width, 520), 1.0, Instant::now());
            for dark in [false, true] {
                b.set_dark_mode(dark);
                // DarkMode is delivered on the page thread. The previous frame
                // can still be complete until the new tiles arrive.
                let background = if dark { 0x202124 } else { 0xffffff };
                let sample = 400 * width as usize + 100;
                wait_for_frame(&mut b, "Leseliste", |pixels| pixels[sample] & 0xffffff == background);
                let mut pixels = vec![0; width as usize * 520];
                let started = Instant::now();
                b.toolbar_dirty = true;
                b.draw(&mut pixels, started);
                let elapsed = started.elapsed().as_micros();
                assert_eq!(
                    pixels[sample] & 0xffffff,
                    background,
                    "page and toolbar must share the requested theme at {width}, dark={dark}"
                );
                let rss = lean_sys::memory().resident_bytes;
                measurements.push_str(&format!("{width},{dark},{private},{elapsed},{rss}\n"));
                let path = dir.join(format!("{width}-dark-{dark}-private-{private}.png"));
                crate::screenshot::screenshot(&mut b, &path, Instant::now()).unwrap();
                assert!(path.metadata().unwrap().len() > 1000);
                #[cfg(feature = "rune-ui")]
                {
                    b.toolbar.checked_rune_overlays();
                    let strip = if private {
                        colors::pixel(colors::of(dark).private)
                    } else if dark {
                        0xff1b1b1d
                    } else {
                        0xffececec
                    };
                    assert_eq!(pixels[0], strip, "{path:?}");
                    assert_eq!(
                        pixels[39 * width as usize + 2],
                        if dark { 0xff1e1e20 } else { 0xffffffff }
                    );
                    let baseline = reference_pixels(&mut b);
                    compare(&mut index, &path, b.size, &baseline, "live", false);
                }
            }
        }
    }
    std::fs::write(dir.join("frames.csv"), measurements).unwrap();
    #[cfg(feature = "rune-ui")]
    {
        interactions(&page, &mut index);
        std::fs::write(dir.join("index.csv"), index).unwrap();
    }
}

#[test]
fn switch_close_edit_ime_escape_enter_and_traverse() {
    let mut b = window(false);
    click(&mut b, Zone::Tab(1));
    assert_eq!(b.tab_count(), (32, 1));
    click(&mut b, Zone::CloseTab(0));
    assert_eq!(b.tab_count(), (31, 0));
    b.navigate(&crate::pages::data_url("<title>First</title><p>Local"), Instant::now());
    wait_for(&mut b, "First");
    let original = b.address().to_owned();
    click(&mut b, Zone::UrlBar);
    assert!(b.focused);
    assert_eq!(b.edit.selected(), original);
    b.compose("a", Some(1), Instant::now());
    b.composed("ä", Instant::now());
    assert_eq!(b.address(), "ä");
    b.key(&Key::Escape, Mods::default(), Instant::now());
    if b.focused {
        // A suggestions popup consumes the first Escape.
        b.key(&Key::Escape, Mods::default(), Instant::now());
    }
    assert!(!b.focused);
    assert_eq!(b.address(), original);
    let (key, mods) = crate::input::parse_key("cmd+l").unwrap();
    b.key(&key, mods, Instant::now());
    assert_eq!(b.edit.selected(), original);
    let next = crate::pages::data_url("<title>Second</title><p>Local");
    b.key(&Key::Text(next), Mods::default(), Instant::now());
    b.key(&Key::Enter, Mods::default(), Instant::now());
    wait_for(&mut b, "Second");
    assert!(!b.focused);
    click(&mut b, Zone::Back);
    wait_for(&mut b, "First");
    click(&mut b, Zone::Forward);
    wait_for(&mut b, "Second");
    click(&mut b, Zone::Reload);
    assert!(b.loading());
    click(&mut b, Zone::Reload);
    assert!(!b.loading());
}

#[test]
fn the_site_button_has_the_system_readers_name_and_a_real_hit() {
    let mut b = window(false);
    b.read_aloud(true);
    b.tend_reading(Instant::now());
    let reading = b.take_reading().unwrap();
    let (_, site) = reading.find("Button", "Website-Berechtigungen").unwrap();
    let [x, y, w, h] = site.area;
    assert!(w >= 28.0 && h >= 28.0);
    assert_eq!(b.zone_at(x + w * 0.5, y + h * 0.5), Some(Zone::Site));
}

#[test]
fn saved_default_zoom_is_selected_after_opening_a_new_profile_handle() {
    use crate::settings::Store;
    let dir = output().join(format!("zoom-{}", std::process::id()));
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::create_dir(&dir).unwrap();
    {
        let profile = lean_net::Profile::open(&dir).unwrap();
        let mut store = Store::load(&profile);
        store.settings.default_zoom = Some(125);
        assert!(store.keep_settings(&profile));
        profile.flush_durable();
    }
    {
        let profile = lean_net::Profile::open(&dir).unwrap();
        let store = Store::load(&profile);
        let html = store
            .page(&lean_shell::session::Navigation::to("about:settings"), false)
            .unwrap();
        assert!(crate::pages::percent_decode(&html).contains("<option value=125 selected>125%</option>"));
        let b = Browser::new(
            Options {
                profile: Some(profile),
                ..Default::default()
            },
            (940, 520),
            1.0,
            Arc::new(|| {}),
        );
        assert_eq!(b.viewport_for("about:settings").device_pixel_ratio, 1.25);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "rune-ui")]
fn decode(path: &std::path::Path, size: (u32, u32)) -> Vec<u32> {
    use lean_paint::{Color, DisplayList, FontContext, ImageStore, Rect, Sampling};
    let images = ImageStore::new(8 << 20);
    let id = images.add(std::fs::read(path).unwrap()).unwrap();
    assert_eq!(images.size(id), Some(size));
    let (w, h) = size;
    let mut list = DisplayList::new();
    list.image(id, Rect::new(0.0, 0.0, w as f32, h as f32), None, Sampling::default());
    let pixels = lean_paint::render(&list, &images, &FontContext::new(), w, h, 1.0, Color::TRANSPARENT).unwrap();
    crate::tiles::to_argb(pixels.data()).to_vec()
}

#[cfg(feature = "rune-ui")]
fn reference_pixels(b: &mut Browser) -> Vec<u32> {
    // Explicit, in-memory comparison only. Never write these pixels as Rune.
    let rune = std::mem::take(&mut b.toolbar);
    b.toolbar.colors = rune.colors;
    let mut pixels = vec![0; (b.size.0 * b.size.1) as usize];
    b.toolbar_dirty = true;
    b.draw(&mut pixels, Instant::now());
    b.toolbar = rune;
    b.toolbar_dirty = true;
    pixels
}

#[cfg(feature = "rune-ui")]
fn compare(
    index: &mut String,
    path: &std::path::Path,
    size: (u32, u32),
    baseline: &[u32],
    source: &str,
    overlay: bool,
) {
    let actual = decode(path, size);
    let name = path.file_name().unwrap().to_str().unwrap();
    let cut = size.0 as usize * ui::HEIGHT as usize;
    let changes = |a: &[u32], b: &[u32]| a.iter().zip(b).filter(|(x, y)| x != y).count();
    let bar = changes(&actual[..cut], &baseline[..cut]);
    let page = changes(&actual[cut..], &baseline[cut..]);
    assert!(bar > 100, "{name} bar {bar}");
    if overlay {
        assert!(page > 100, "{name} overlay {page}");
    } else {
        assert_eq!(page, 0, "{name}");
    }
    let mut archive = String::from(",,");
    let reference = output().parent().unwrap().join("baseline").join(name);
    if reference.exists() {
        let old = decode(&reference, size);
        let old_bar = changes(&actual[..cut], &old[..cut]);
        let old_page = changes(&actual[cut..], &old[cut..]);
        assert!(old_bar > 100);
        let mut layout = size.0;
        if old_page != 0 {
            // The original archive captured light tiles during resize. Verify
            // every pixel against the preceding layout plus the exposed white strip.
            assert!(name.contains("-dark-false-"), "{name} {old_page}");
            layout = match size.0 {
                480 => 360,
                940 => 480,
                1280 => 940,
                _ => panic!("{name}"),
            };
            let prev = name.replacen(&size.0.to_string(), &layout.to_string(), 1);
            let earlier = decode(&output().join(prev), (layout, size.1));
            let rows = old
                .chunks_exact(size.0 as usize)
                .zip(earlier.chunks_exact(layout as usize));
            for (wide, narrow) in rows.skip(ui::HEIGHT as usize) {
                assert_eq!(&wide[..narrow.len()], narrow, "{name}");
                assert!(wide[narrow.len()..].iter().all(|&pixel| pixel == 0xffffffff), "{name}");
            }
        }
        archive = format!("{old_bar},{old_page},{layout}");
    }
    index.push_str(&format!(
        "{name},{},{},{source},{bar},{page},{archive}\n",
        size.0, size.1
    ));
}

#[cfg(feature = "rune-ui")]
fn interactions(page: &str, index: &mut String) {
    use crate::downloads::Act;
    let mut b = window(false);
    b.resize((360, 520), 1.0, Instant::now());
    b.navigate(page, Instant::now());
    wait_for_frame(&mut b, "Leseliste", |p| p[400 * 360 + 100] & 0xffffff == 0xffffff);
    let mut frame = |b: &mut Browser, name: &str, overlay: bool| {
        let path = output().join(format!("360-{name}.png"));
        let baseline = reference_pixels(b);
        let before = b.toolbar.checked_rune_overlays();
        crate::screenshot::screenshot(b, &path, Instant::now()).unwrap();
        let after = b.toolbar.checked_rune_overlays();
        assert_eq!(after > before, overlay, "{name}");
        compare(index, &path, b.size, &baseline, "live", overlay);
    };
    let press = |b: &mut Browser, x, y| {
        b.pointer_moved(x, y);
        assert!(b.pointer_pressed(Mods::default(), Instant::now()));
        b.pointer_released(false, Instant::now());
    };
    // Only the display string changes. The document remains the inline page.
    b.edit
        .set(&format!("https://{}example.org/path", "mmmmmmmmmm.".repeat(15)));
    frame(&mut b, "host", false);
    click(&mut b, Zone::UrlBar);
    assert!(b.focused);
    frame(&mut b, "focus", false);
    b.composed("Grüße 東京 e\u{301}", Instant::now());
    assert_eq!(b.address(), "Grüße 東京 e\u{301}");
    let popup = b.suggestion_rows().is_some();
    frame(&mut b, "unicode", popup);
    let unicode = decode(&output().join("360-unicode.png"), b.size);
    let glyphs = unicode
        .chunks_exact(360)
        .skip(45)
        .take(18)
        .flat_map(|line| &line[160..230])
        .filter(|&&px| (px & 255) < 180)
        .count();
    assert!(glyphs > 40, "only {glyphs} ink pixels after replacing the long address");
    assert_eq!(b.toolbar.offset_at(&b.edit, ui::URL_X + 14.0), 0);
    for _ in 0..2 {
        if b.focused {
            b.key(&Key::Escape, Mods::default(), Instant::now());
        }
    }
    assert!(!b.focused);
    b.pointer_moved(105.0, 18.0);
    b.secondary(true, Mods::default(), Instant::now());
    b.secondary(false, Mods::default(), Instant::now());
    b.key(&Key::Down, Mods::default(), Instant::now());
    let (r, marked) = b.menu_place().unwrap();
    assert_eq!(marked, Some(0));
    frame(&mut b, "menu", true);
    let pin = b
        .menu()
        .unwrap()
        .iter()
        .position(|(name, on)| *on && name == "Tab anheften")
        .unwrap();
    press(&mut b, r.x + 20.0, r.y + (pin as f32 + 0.5) * ui::ROW);
    assert_eq!(b.tab_row().pinned, 1);
    assert!(b.visible_strip().icons[0].is_none());
    assert_eq!(b.active, 1);
    b.mute_tab(1, Instant::now());
    assert_eq!(b.sounds()[1], ui::Sound::Muted);
    b.pointer_moved(116.0, 18.0);
    assert_eq!(b.zone_at(104.0, 18.0), Some(Zone::CloseTab(1)));
    assert_eq!(b.zone_at(103.9, 18.0), Some(Zone::Sound(1)));
    frame(&mut b, "pinned-muted-close", false);
    click(&mut b, Zone::Sound(1));
    assert_eq!(b.sounds()[1], ui::Sound::None);
    b.downloads.sample_transfers();
    click(&mut b, Zone::Downloads);
    assert!(b.listing);
    let (x, y) = b.list_at().unwrap();
    let rows = b.downloads.panel().1;
    let (w, h) = b.download_size(rows.len());
    assert_eq!(w, 360.0);
    assert!(y + h <= 520.0);
    for (i, row) in rows.iter().enumerate() {
        for (k, &act) in row.acts.iter().enumerate() {
            let r = ui::act_rect(i, k, &row.acts, w);
            assert!(r.x >= 0.0 && x + r.right() <= 360.0);
            b.pointer_moved(x + r.x + r.width / 2.0, y + r.y + 13.0);
            let (a, c) = b.in_list().unwrap();
            assert_eq!(ui::list_part(&b.download_clip, &rows, a, c, w), Some(ui::ListPart::Act(i, act)));
        }
    }
    frame(&mut b, "downloads", true);
    let resume = ui::act_rect(0, 0, &rows[0].acts, w);
    press(&mut b, x + resume.x + 20.0, y + resume.y + 10.0);
    assert_eq!(b.downloads.panel().1[0].acts[0], Act::Pause);
    frame(&mut b, "running", true);
    press(&mut b, x + resume.x + 20.0, y + resume.y + 10.0);
    assert_eq!(b.downloads.panel().1[0].acts[0], Act::Resume);
    let remove = ui::act_rect(1, 0, &rows[1].acts, w);
    press(&mut b, x + remove.right() - 1.0, y + remove.y + 10.0);
    assert_eq!(b.downloads.panel().1.len(), 2);
    b.downloads.sample_waiting();
    frame(&mut b, "save", true);
    let pending = b.downloads.panel().1;
    assert_eq!(pending[1].acts, [Act::Save, Act::Remove]);
    let save = ui::act_rect(1, 0, &pending[1].acts, w);
    let cancel = ui::act_rect(1, 1, &pending[1].acts, w);
    assert_eq!(
        ui::list_part(&b.download_clip, &pending, save.x + 20.0, save.y + 10.0, w),
        Some(ui::ListPart::Act(1, Act::Save))
    );
    assert_eq!(ui::list_part(&b.download_clip, &pending, 20.0, h - 12.0, w), Some(ui::ListPart::Folder));
    assert_eq!(ui::list_part(&b.download_clip, &pending, 0.0, h - 1.0, w), None);
    press(&mut b, x + cancel.x + 20.0, y + cancel.y + 10.0);
    assert_eq!(b.downloads.panel().1.len(), 2);
    click(&mut b, Zone::Downloads);
    assert!(!b.listing);
    b.open_files_menu();
    b.key(&Key::Down, Mods::default(), Instant::now());
    frame(&mut b, "download-menu", true);
    b.key(&Key::Enter, Mods::default(), Instant::now());
    assert_eq!(b.downloads.panel().1[0].acts[0], Act::Pause);
    b.regroup(
        2,
        Some(Arc::new(crate::recover::TabGroup {
            name: "Bücher".into(),
            color: 2,
            folded: false,
        })),
    );
    b.name_group(2);
    b.key(&Key::Text("Lesen".into()), Mods::default(), Instant::now());
    frame(&mut b, "notice", true);
    b.key(&Key::Escape, Mods::default(), Instant::now());
    assert!(b.name_picture().is_none());
    click(&mut b, Zone::SearchTabs);
    b.key(&Key::Down, Mods::default(), Instant::now());
    assert!(b.suggestion_rows().is_some());
    frame(&mut b, "tab-search", true);
    b.key(&Key::Escape, Mods::default(), Instant::now());
    assert!(b.suggestion_rows().is_none());
}

#[cfg(feature = "rune-ui")]
#[test]
fn name_hint_starts_inside_the_compositor_clip() {
    let mut b = window(false);
    b.regroup(
        2,
        Some(Arc::new(crate::recover::TabGroup {
            name: "Bücher".into(),
            color: 2,
            folded: false,
        })),
    );
    b.name_group(2);
    let hint = b.name_picture().unwrap();
    let clip = b.below_bars();
    assert!(hint.at.1 >= clip.y, "hint y={} clip y={}", hint.at.1, clip.y);
    assert!(hint.at.0 + hint.width as i32 <= clip.w);
}

#[test]
fn suggestion_corner_stops_page_presses() {
    check_suggestion_corner(false);
    #[cfg(feature = "rune-ui")]
    check_suggestion_corner(true);
}

fn load_counter(b: &mut Browser) {
    let page = crate::pages::data_url(concat!(
        "<title>Counter</title><script>window.downs=0;",
        "addEventListener('mousedown',()=>window.downs++)</script>"
    ));
    b.navigate(&page, Instant::now());
    wait_for(b, "Counter");
}

fn check_suggestion_corner(fallback: bool) {
    let mut b = window(false);
    load_counter(&mut b);
    if fallback {
        b.toolbar = Toolbar::new();
    }
    // The current tab is the only result, so picking it keeps the counter alive.
    b.focus_address();
    b.edit.set("@tabs Counter");
    b.suggest_local();
    let picture = b.suggestions().unwrap();
    assert_eq!(picture.pixels.len(), picture.width as usize * ui::ROW as usize);
    let covered = picture.pixels[2 * picture.width as usize + 2] >> 24 != 0;
    let rounded = cfg!(feature = "rune-ui") && !fallback;
    assert_eq!(picture.pixels[0] >> 24 == 0, rounded);
    if !rounded {
        assert!(covered);
    }
    for y in 0..ui::ROW as usize {
        for x in [0, 1, 2, 3, 5, picture.width as usize - 1] {
            b.pointer_moved(ui::URL_X + x as f32, b.top() + y as f32);
            let visible = picture.pixels[y * picture.width as usize + x] >> 24 != 0;
            assert_eq!(b.on_suggestion(), visible.then_some(0), "at {x},{y}");
        }
    }
    b.pointer_moved(ui::URL_X + 2.0, b.top() + 2.0);
    check_page_press(&mut b, covered);
}

fn check_page_press(b: &mut Browser, covered: bool) {
    let hit = b.on_suggestion();
    check_downs(b, covered);
    assert_eq!(hit, covered.then_some(0));
}

fn check_downs(b: &mut Browser, covered: bool) {
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    b.pointer_released(false, Instant::now());
    b.eval("window.downs");
    let start = Instant::now();
    loop {
        b.update(Instant::now());
        if let Some(count) = b.take_evaluated() {
            assert_eq!(count.unwrap(), if covered { "0" } else { "1" });
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn scaled_suggestion_page_presses() {
    for y in [121, 120] {
        let mut b = window(false);
        b.show_marks(false);
        b.resize((1175, 650), 1.25, Instant::now());
        load_counter(&mut b);
        b.focus_address();
        b.edit.set("@tabs Counter");
        b.suggest_local();
        let picture = b.suggestions().unwrap();
        assert_eq!(picture.at.1, 93);
        let x = picture.width as i32 / 2;
        let index = ((y - picture.at.1) * picture.width as i32 + x) as usize;
        let covered = picture.pixels.get(index).is_some_and(|p| p >> 24 != 0);
        assert_eq!(covered, y == 120);
        b.pointer_moved((picture.at.0 + x) as f32 / b.scale, y as f32 / b.scale);
        check_page_press(&mut b, covered);
    }
}

#[test]
fn scaled_suggestion_edges_and_rows() {
    for scale in [1.25, 1.3, 1.1, 1.75] {
        let mut b = window(false);
        b.resize((1175, 850), scale, Instant::now());
        b.focus_address();
        b.edit.set("@tabs ");
        b.suggest_local();
        let rows = b.suggestion_rows().unwrap().0.len();
        assert!(rows > 1);
        let picture = b.suggestions().unwrap();
        let w = picture.width as i32;
        let h = picture.pixels.len() as i32 / w;
        for y in -1..=h {
            for x in (-1..20).chain([w / 2]).chain(w - 20..=w) {
                let painted = (0..w).contains(&x) && (0..h).contains(&y)
                    && picture.pixels[(y * w + x) as usize] >> 24 != 0;
                let row = (y as f32 / (ui::ROW * scale)) as usize;
                b.pointer_moved((picture.at.0 + x) as f32 / scale, (picture.at.1 + y) as f32 / scale);
                assert_eq!(b.on_suggestion(), painted.then_some(row), "{scale} at {x},{y}");
            }
        }
    }
}

#[test]
fn download_list_scaled_page_presses() {
    for y in [196, 195] {
        let mut b = window(false);
        b.show_marks(false);
        b.resize((450, 650), 1.25, Instant::now());
        load_counter(&mut b);
        b.downloads.sample_waiting();
        b.toggle_list();
        let picture = b.prepare(Instant::now()).pop().unwrap();
        assert_eq!(picture.at, (0, 98));
        let index = ((y - picture.at.1) * picture.width as i32 + 225) as usize;
        let covered = picture.pixels.get(index).is_some_and(|p| p >> 24 != 0);
        assert_eq!(covered, y == 195);
        b.pointer_moved(225.0 / b.scale, y as f32 / b.scale);
        check_downs(&mut b, covered);
        assert_eq!(b.listing, covered);
    }
}

#[test]
fn download_list_scaled_edges() {
    for scale in [1.25, 1.3, 1.1, 1.75] {
        let mut b = window(false);
        b.show_marks(false);
        b.resize((1175, 850), scale, Instant::now());
        b.downloads.sample_waiting();
        b.toggle_list();
        let picture = b.prepare(Instant::now()).pop().unwrap();
        let w = picture.width as i32;
        let h = picture.pixels.len() as i32 / w;
        for y in -1..=h {
            for x in (-1..20).chain([w / 2]).chain(w - 20..=w) {
                let painted = (0..w).contains(&x) && (0..h).contains(&y)
                    && picture.pixels[(y * w + x) as usize] >> 24 != 0;
                b.pointer_moved((picture.at.0 + x) as f32 / scale, (picture.at.1 + y) as f32 / scale);
                assert_eq!(b.in_list().is_some(), painted, "{scale} at {x},{y}");
                assert_eq!(b.in_page(), !painted);
            }
        }
    }
}

#[test]
fn download_list_above_tab_search() {
    use crate::downloads::Act;
    let mut b = window(false);
    b.downloads.sample_transfers();
    b.search_tabs();
    let rows = b.downloads.panel().1;
    assert_eq!(rows[0].acts[0], Act::Resume);
    let r = ui::act_rect(0, 0, &rows[0].acts, b.download_size(rows.len()).0);
    let (left, top) = b.list_at().unwrap();
    let (x, y) = (left + r.x + 20.0, top + r.y + 13.0);
    b.prepare(Instant::now());
    b.pointer_moved(x, y);
    assert_eq!(b.on_suggestion(), Some(1));
    b.pointer_moved(ui::URL_X + 20.0, y - ui::ROW);
    let before = b.suggestion_rows().unwrap().1;
    let mac = cfg!(target_os = "macos");
    let mods = Mods { meta: mac, ctrl: !mac, ..Mods::default() };
    b.key(&Key::Text("j".into()), mods, Instant::now());
    assert!(b.listing);
    b.prepare(Instant::now());
    assert_eq!(b.on_suggestion(), Some(0));
    b.pointer_moved(x, y);
    assert!(b.in_list().is_some());
    let hover = b.suggestion_rows().unwrap().1;
    let hit = b.on_suggestion();
    let active = b.active;
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    b.pointer_released(false, Instant::now());
    assert_eq!(b.active, active);
    assert_eq!(b.downloads.panel().1[0].acts[0], Act::Pause);
    assert_eq!(hover, before);
    assert_eq!(hit, None);
}

impl Browser {
    fn on_suggestion(&self) -> Option<usize> {
        match self.list_hit() {
            Some(ListHit::Suggestion(row)) => Some(row),
            _ => None,
        }
    }
}

fn with_select(search: bool) -> Browser {
    let mut b = window(false);
    b.show_marks(false);
    load_counter(&mut b);
    // The page can reply after the address field has taken focus.
    if search { b.search_tabs(); }
    b.shown_mut().unwrap().live.popup = Some(Popup {
        rect: Rect::new(120.25, 16.25, 230.0, 10.0),
        fixed: true,
        options: vec![("One".into(), true), ("Two".into(), true), ("Three".into(), true)],
        selected: Some(0),
    });
    b
}

#[test]
fn overlay_select_pixels() {
    let mut b = with_select(false);
    for scale in [1.0, 1.25, 1.3, 1.1, 1.75] {
        b.resize((940, 720), scale, Instant::now());
        let pic = b.prepare(Instant::now()).pop().unwrap();
        if scale == 1.0 {
            assert_eq!(pic.at, (120, 100));
            b.pointer_moved(150.0, 122.0);
            assert_eq!(b.popup_row(), Some(1));
            assert_eq!(b.shown().unwrap().live.marked.0, 1);
        }
        check_overlay_pixels(&mut b, &pic, |b| b.popup_row());
    }
}

fn check_overlay_pixels(b: &mut Browser, pic: &Above, hit: impl Fn(&mut Browser) -> Option<usize>) {
    let w = pic.width as i32;
    let h = pic.pixels.len() as i32 / w;
    let scale = b.scale;
    let menu = b.menu();
    for y in -1..=h {
        for x in (-1..14).chain([w / 2]).chain(w - 14..=w) {
            let painted = (0..w).contains(&x) && (0..h).contains(&y)
                && pic.pixels[(y * w + x) as usize] >> 24 != 0;
            let row = (y as f32 / (ui::ROW * scale)) as usize;
            b.pointer = ((pic.at.0 + x) as f32 / scale, (pic.at.1 + y) as f32 / scale);
            if menu.is_some() {
                assert_eq!(b.menu_row(), painted.then_some(row), "{scale} at {x},{y}");
            }
            let enabled = menu.as_ref().is_none_or(|m| m.get(row).is_some_and(|e| e.1));
            assert_eq!(hit(b), (painted && enabled).then_some(row), "{scale} at {x},{y}");
        }
    }
}

#[test]
fn overlay_menu_pixels() {
    let mut b = window(false);
    b.show_marks(false);
    b.downloads.sample_waiting();
    for scale in [1.25, 1.3, 1.1, 1.75] {
        b.resize((1175, 850), scale, Instant::now());
        b.open_files_menu();
        let pic = b.menu_picture().unwrap();
        check_overlay_pixels(&mut b, &pic, |b| {
            b.pointer_moved(b.pointer.0, b.pointer.1);
            b.menu_place().and_then(|m| m.1)
        });
    }
}

#[test]
fn overlay_download_above_menu() {
    let mut b = window(false);
    b.show_marks(false);
    let now = Instant::now();
    b.resize((360, 520), 1.0, now);
    b.downloads.sample_waiting();
    b.toggle_list();
    let mac = cfg!(target_os = "macos");
    let mods = Mods { meta: mac, ctrl: !mac, alt: true, ..Mods::default() };
    b.key(&Key::Text("l".into()), mods, now);
    assert!(b.has_menu() && b.listing);
    b.prepare(now);
    b.pointer_moved(285.0, 91.0);
    let (x, y) = b.in_list().unwrap();
    let rows = b.downloads.panel().1;
    assert_eq!(ui::list_part(&b.download_clip, &rows, x, y, 360.0),
        Some(ui::ListPart::Act(0, crate::downloads::Act::Remove)));
    // Never dispatch a press while Save is targeted.
    assert!(matches!(b.list_hit(), Some(ListHit::Downloads(..))));
    assert_eq!(b.menu_place().unwrap().1, None);
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
    assert!(b.downloads.is_empty());
    assert!(!b.has_menu());
}

#[test]
fn overlay_download_press_above_menu() {
    let mut b = window(false);
    b.show_marks(false);
    let now = Instant::now();
    b.resize((360, 520), 1.0, now);
    b.downloads.sample_transfers();
    b.toggle_list();
    b.open_files_menu();
    b.prepare(now);
    b.pointer_moved(220.0, 101.0);
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
    assert_eq!(b.downloads.panel().1[0].acts[0], crate::downloads::Act::Pause);
    assert!(!b.has_menu());
}

#[test]
fn overlay_suggestion_above_select() {
    let mut b = with_select(true);
    b.prepare(Instant::now());
    b.pointer_moved(180.0, 130.0);
    assert_eq!(b.on_suggestion(), Some(2));
    assert_eq!(b.shown().unwrap().live.marked.0, 0);
    assert_eq!(b.suggestion_rows().unwrap().1, Some(2));
}

#[test]
fn overlay_scroll_above_select() {
    let mut b = with_select(true);
    b.prepare(Instant::now());
    b.pointer_moved(180.0, 110.0);
    assert!(b.on_suggestion().is_some());
    b.scroll_lines(0.0, 1.0, Instant::now());
    assert_eq!(b.shown().unwrap().live.marked.0, 0);
}

#[test]
fn overlay_other_buttons_above_select() {
    for middle in [false, true] {
        let mut b = with_select(true);
        let now = Instant::now();
        b.prepare(now);
        b.pointer_moved(180.0, 110.0);
        assert!(b.on_suggestion().is_some());
        if middle {
            b.middle_pressed(now);
            b.pointer_released(true, now);
        } else {
            b.secondary(true, Mods::default(), now);
            b.secondary(false, Mods::default(), now);
        }
        assert!(b.popup_rect().is_some());
    }
}

#[test]
fn overlay_download_above_select() {
    let mut b = with_select(false);
    let now = Instant::now();
    b.resize((360, 520), 1.0, now);
    b.downloads.sample_waiting();
    b.toggle_list();
    b.prepare(now);
    b.pointer_moved(180.0, 130.0);
    assert!(b.in_list().is_some());
    assert_eq!(b.shown().unwrap().live.marked.0, 0);
    b.scroll_pixels(0.0, 8.0, now);
    assert_eq!(b.shown().unwrap().live.marked.0, 0);
}

#[test]
fn overlay_menu_other_buttons() {
    for middle in [false, true] {
        let mut b = with_select(false);
        b.downloads.sample_waiting();
        b.resize((360, 520), 1.0, Instant::now());
        b.open_files_menu();
        let now = Instant::now();
        b.prepare(now);
        b.pointer_moved(300.0, 110.0);
        assert_eq!(b.menu_place().unwrap().1, Some(1));
        if middle {
            b.middle_pressed(now);
            b.pointer_released(true, now);
        } else {
            b.secondary(true, Mods::default(), now);
            b.secondary(false, Mods::default(), now);
        }
        assert!(b.popup_rect().is_some());
    }
}

#[test]
fn overlay_hover_leaves_toolbar_and_blocks_delayed_page_move() {
    let mut b = window(false);
    load_counter(&mut b);
    b.search_tabs();
    b.prepare(Instant::now());
    b.pointer_moved(180.0, 50.0);
    assert_eq!(b.hover, Some(Zone::UrlBar));
    b.pointer_moved(180.0, b.top() + 10.0);
    assert_eq!(b.on_suggestion(), Some(0));
    assert_eq!((b.hover, b.in_page()), (None, false));
}

#[test]
fn overlay_exposed_menu_stays_reachable() {
    let mut b = window(false);
    b.show_marks(false);
    b.resize((360, 520), 1.0, Instant::now());
    b.downloads.sample_transfers();
    b.toggle_list();
    b.open_files_menu();
    b.prepare(Instant::now());
    b.pointer_moved(240.0, 75.0);
    assert!(b.in_list().is_none());
    assert_eq!(b.menu_place().unwrap().1, Some(0));
    assert!(!b.in_page());
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    b.pointer_released(false, Instant::now());
    assert_eq!(b.downloads.panel().1[0].acts[0], crate::downloads::Act::Pause);
}

fn covered_files_menu() -> Browser {
    let mut b = window(false);
    let now = Instant::now();
    b.show_marks(false);
    b.resize((360, 520), 1.0, now);
    b.downloads.sample_waiting();
    b.toggle_list();
    let mac = cfg!(target_os = "macos");
    let mods = Mods { meta: mac, ctrl: !mac, alt: true, ..Mods::default() };
    b.key(&Key::Text("l".into()), mods, now);
    b.prepare(now);
    assert!(b.has_menu() && b.listing);
    b
}

#[test]
fn focus_arrows_reveal_remove_before_enter() {
    let mut b = covered_files_menu();
    let now = Instant::now();
    b.key(&Key::Down, Mods::default(), now);
    let first_visible = !b.listing && b.menu_place().unwrap().1 == Some(0);
    b.key(&Key::Down, Mods::default(), now);
    b.prepare(now);
    assert_eq!(b.menu_place().unwrap().1, Some(1));
    b.pointer = (285.0, 105.0);
    let visible = matches!(b.list_hit(), Some(ListHit::Menu(1)));
    b.key(&Key::Enter, Mods::default(), now);
    assert!(visible || !b.downloads.is_empty(), "hidden Remove ran");
    assert!(first_visible && visible && b.downloads.is_empty());
}

#[test]
fn focus_enter_only_reveals_a_covered_selection() {
    let mut b = covered_files_menu();
    // A transfer can bring the panel back over a previously selected row.
    b.toggle_list();
    b.key(&Key::Up, Mods::default(), Instant::now());
    assert_eq!(b.menu_place().unwrap().1, Some(1));
    b.toggle_list();
    b.prepare(Instant::now());
    b.key(&Key::Enter, Mods::default(), Instant::now());
    assert!(!b.downloads.is_empty());
    assert!(b.has_menu() && !b.listing);
    b.key_again(&Key::Enter, Mods::default(), Instant::now());
    assert!(!b.downloads.is_empty());
}

#[test]
fn focus_escape_peels_off_the_front_list_first() {
    let mut b = covered_files_menu();
    b.key(&Key::Escape, Mods::default(), Instant::now());
    assert!(!b.listing && b.has_menu());
    b.key(&Key::Escape, Mods::default(), Instant::now());
    assert!(!b.has_menu() && !b.downloads.is_empty());
}

#[test]
fn focus_downloads_above_select() {
    let mut b = with_select(false);
    b.downloads.sample_waiting();
    b.toggle_list();
    b.key(&Key::Down, Mods::default(), Instant::now());
    assert!(!b.listing);
    assert_eq!(b.shown().unwrap().live.marked.0, 1);
    b.toggle_list();
    b.key(&Key::Enter, Mods::default(), Instant::now());
    assert!(!b.listing && b.popup_rect().is_some());
}

#[test]
fn focus_downloads_above_search() {
    let mut b = window(false);
    b.search_tabs();
    b.downloads.sample_waiting();
    b.toggle_list();
    b.key(&Key::Down, Mods::default(), Instant::now());
    assert!(!b.listing && b.suggestion_rows().unwrap().1.is_some());
    b.toggle_list();
    b.key(&Key::Escape, Mods::default(), Instant::now());
    assert!(!b.listing && b.suggestion_rows().is_some());
}

#[test]
fn focus_select_starts_at_first_pixel_below_toolbar() {
    let mut b = window(false);
    b.show_marks(false);
    b.resize((940, 234), 1.3, Instant::now());
    load_counter(&mut b);
    assert_eq!(b.enlarged(), 1.0);
    let now = Instant::now();
    b.shown_mut().unwrap().live.popup = Some(Popup {
        rect: Rect::new(0.0, 66.0, 230.0, 10.0),
        fixed: true,
        options: vec![("One".into(), true), ("Two".into(), true), ("Three".into(), true)],
        selected: Some(1),
    });
    assert_eq!(b.prepare(now).pop().unwrap().at, (0, 96));
    b.pointer_moved(117.0 / b.scale, 95.0 / b.scale);
    assert_eq!(b.hover, Some(Zone::Reload));
    b.pointer_moved(117.0 / b.scale, 96.0 / b.scale);
    assert_eq!(b.popup_row(), Some(0));
    let hover = b.hover;
    assert!(!b.loading());
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
    assert!(!b.loading(), "Reload took the select's first pixel");
    assert!(b.popup_rect().is_none());
    assert_eq!(hover, None);
}

fn with_test_pane(popup: Option<PxRect>) -> Browser {
    let mut b = window(false);
    let mut panel = window(false);
    let page = crate::pages::data_url(
        "<title>Keys</title><script>addEventListener('keydown',e=>document.title=e.key)</script>",
    );
    for browser in [&mut b, &mut panel] {
        browser.navigate(&page, Instant::now());
        wait_for(browser, "Keys");
        assert!(browser.shown().unwrap().live.listens.keys);
    }
    b.attach_test_pane(panel, popup);
    b
}

fn focused_side_panel() -> Browser {
    let mut b = with_test_pane(None);
    b.pointer_moved(800.0, 300.0);
    let now = Instant::now();
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
    assert_eq!(b.panes.keys, Some(panes::Which::Beside));
    b
}

fn check_tab_key(b: &mut Browser) {
    let key = Key::Text("x".into());
    assert!(!b.in_field());
    assert!(b.key(&key, Mods::default(), Instant::now()));
    let panel = b.read_pane(panes::Which::Beside, false).unwrap();
    assert!(!panel.down.iter().any(|d| d.1 == key), "side panel received x");
    assert!(b.down.contains(&(b.shown().unwrap().page.id, key)));
}

#[test]
fn side_focus_current_tab_suggestion() {
    let mut b = focused_side_panel();
    let now = Instant::now();
    let mac = cfg!(target_os = "macos");
    let primary = Mods { meta: mac, ctrl: !mac, ..Mods::default() };
    b.key(&Key::Text("l".into()), primary, now);
    assert!(b.focused);
    b.key(&Key::Text("a".into()), Mods { shift: true, ..primary }, now);
    b.prepare(now);
    let current = b.tab().unwrap().number;
    b.pointer_moved(ui::URL_X + 20.0, b.top() + ui::ROW / 2.0);
    assert_eq!(b.on_suggestion(), Some(0));
    assert!(b.pointer_pressed(Mods::default(), now));
    assert!(b.pressed.is_none());
    assert!(b.read_pane(panes::Which::Beside, false).unwrap().pressed.is_none());
    b.pointer_released(false, now);
    assert_eq!(b.tab().unwrap().number, current);
    assert!(!b.suggesting());
    check_tab_key(&mut b);
}

#[test]
fn side_focus_downloads_over_panel() {
    let mut b = focused_side_panel();
    b.downloads.sample_transfers();
    b.toggle_list();
    let now = Instant::now();
    b.prepare(now);
    let (left, top) = b.list_at().unwrap();
    b.pointer_moved(left + 50.0, top + 15.0);
    assert!(b.in_list().is_some());
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
    check_tab_key(&mut b);
}

fn side_menu() -> Browser {
    let mut b = focused_side_panel();
    b.downloads.sample_transfers();
    b.open_files_menu();
    b.prepare(Instant::now());
    let r = b.menu_place().unwrap().0;
    b.pointer_moved(r.x + 30.0, r.y + ui::ROW / 2.0);
    assert!(matches!(b.list_hit(), Some(ListHit::Menu(0))));
    b
}

#[test]
fn side_focus_menu_action() {
    let mut b = side_menu();
    let now = Instant::now();
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
    assert_eq!(b.downloads.panel().1[0].acts[0], crate::downloads::Act::Pause);
    check_tab_key(&mut b);
}

#[test]
fn side_focus_outside_menu() {
    let mut b = side_menu();
    let now = Instant::now();
    b.pointer_moved(30.0, 250.0);
    assert!(b.list_hit().is_none());
    assert!(b.pointer_pressed(Mods::default(), now));
    b.pointer_released(false, now);
    assert!(!b.has_menu());
    check_tab_key(&mut b);
}

#[test]
fn side_focus_secondary_menu() {
    let mut b = side_menu();
    let now = Instant::now();
    b.secondary(true, Mods::default(), now);
    b.secondary(false, Mods::default(), now);
    assert!(!b.has_menu());
    check_tab_key(&mut b);
}

#[test]
fn side_focus_middle_menu() {
    let mut b = side_menu();
    let now = Instant::now();
    b.middle_pressed(now);
    b.pointer_released(true, now);
    assert!(!b.has_menu());
    check_tab_key(&mut b);
}

#[test]
fn side_focus_address_bar() {
    let mut b = focused_side_panel();
    click(&mut b, Zone::UrlBar);
    assert!(b.focused);
    assert_eq!(b.panes.keys, None);
    b.key(&Key::Text("x".into()), Mods::default(), Instant::now());
    assert_eq!(b.address(), "x");
}

#[test]
fn side_focus_tab_strip() {
    let mut b = focused_side_panel();
    let current = b.tab().unwrap().number;
    let active = b.active;
    click(&mut b, Zone::Tab(active));
    assert_eq!(b.tab().unwrap().number, current);
    check_tab_key(&mut b);
}

fn popup_download(overlap: bool) -> Browser {
    let mut b = with_test_pane(Some(PxRect::new(if overlap { 540 } else { 300 }, 76, 230, 160)));
    b.downloads.sample_transfers();
    b.toggle_list();
    b.prepare(Instant::now());
    let (left, top) = b.list_at().unwrap();
    b.pointer_moved(left + 50.0, top + 15.0);
    assert!(matches!(b.list_hit(), Some(ListHit::Downloads(..))));
    assert_eq!(b.panes.keys, Some(panes::Which::Popup));
    b
}

fn check_popup_gone(b: &mut Browser) {
    let key = Key::Text("x".into());
    assert!(b.key(&key, Mods::default(), Instant::now()));
    assert!(b.down.contains(&(b.shown().unwrap().page.id, key)), "tab did not receive x");
    assert!(b.read_pane(panes::Which::Popup, false).is_none());
    assert_eq!(b.panes.keys, None);
}

fn primary_list_click(b: &mut Browser) {
    let now = Instant::now();
    assert!(b.pointer_pressed(Mods::default(), now));
    assert!(b.pressed.is_none());
    if let Some(p) = b.read_pane(panes::Which::Popup, false) {
        assert!(p.pressed.is_none());
    }
    b.pointer_released(false, now);
}

#[test]
fn popup_focus_download_outside() {
    let mut b = popup_download(false);
    primary_list_click(&mut b);
    assert!(b.listing);
    check_popup_gone(&mut b);
}

#[test]
fn popup_focus_download_covers_popup() {
    let mut b = popup_download(true);
    primary_list_click(&mut b);
    check_popup_gone(&mut b);
}

#[test]
fn popup_focus_download_secondary() {
    let mut b = popup_download(false);
    let now = Instant::now();
    b.secondary(true, Mods::default(), now);
    assert!(b.pressed.is_none());
    b.secondary(false, Mods::default(), now);
    check_popup_gone(&mut b);
}

#[test]
fn popup_focus_download_middle() {
    let mut b = popup_download(false);
    let now = Instant::now();
    b.middle_pressed(now);
    assert!(b.pressed.is_none());
    b.pointer_released(true, now);
    check_popup_gone(&mut b);
}

#[test]
fn popup_focus_visible_beside_downloads() {
    let mut b = popup_download(true);
    b.pointer_moved(550.0, 130.0);
    assert!(b.list_hit().is_none());
    assert!(b.is_over_pane());
    let now = Instant::now();
    assert!(b.pointer_pressed(Mods::default(), now));
    assert!(b.pressed.is_none());
    assert!(b.read_pane(panes::Which::Popup, false).unwrap().pressed.is_some());
    b.pointer_released(false, now);
    let key = Key::Text("x".into());
    b.key(&key, Mods::default(), now);
    let p = b.read_pane(panes::Which::Popup, false).unwrap();
    assert!(p.pressed.is_none());
    assert!(p.down.contains(&(p.shown().unwrap().page.id, key)));
}

#[test]
fn popup_focus_suggestion_overlap() {
    let mut b = with_test_pane(Some(PxRect::new(120, 76, 200, 160)));
    b.search_tabs();
    b.prepare(Instant::now());
    b.pointer_moved(ui::URL_X + 20.0, b.top() + ui::ROW / 2.0);
    assert_eq!(b.on_suggestion(), Some(0));
    assert!(!b.is_over_pane());
    let current = b.tab().unwrap().number;
    primary_list_click(&mut b);
    assert_eq!(b.tab().unwrap().number, current);
    check_popup_gone(&mut b);
}

#[test]
fn popup_focus_secondary_suggestion_releases_address() {
    let mut b = with_test_pane(Some(PxRect::new(500, 76, 200, 160)));
    b.search_tabs();
    let now = Instant::now();
    b.prepare(now);
    b.pointer_moved(ui::URL_X + 20.0, b.top() + ui::ROW / 2.0);
    assert_eq!(b.on_suggestion(), Some(0));
    b.secondary(true, Mods::default(), now);
    assert!(b.pressed.is_none());
    b.secondary(false, Mods::default(), now);
    assert!(!b.in_field());
    check_popup_gone(&mut b);
}

#[test]
fn popup_focus_menu_outside() {
    let mut b = with_test_pane(Some(PxRect::new(350, 76, 130, 120)));
    b.downloads.sample_transfers();
    b.open_files_menu();
    b.prepare(Instant::now());
    b.pointer_moved(40.0, 250.0);
    assert!(b.has_menu() && b.list_hit().is_none());
    primary_list_click(&mut b);
    assert!(!b.has_menu());
    check_popup_gone(&mut b);
}

#[test]
fn popup_focus_menu_action() {
    let mut b = with_test_pane(Some(PxRect::new(350, 76, 130, 120)));
    b.downloads.sample_transfers();
    b.open_files_menu();
    b.prepare(Instant::now());
    let r = b.menu_place().unwrap().0;
    b.pointer_moved(r.x + 30.0, r.y + ui::ROW / 2.0);
    assert!(matches!(b.list_hit(), Some(ListHit::Menu(0))));
    primary_list_click(&mut b);
    assert_eq!(b.downloads.panel().1[0].acts[0], crate::downloads::Act::Pause);
    check_popup_gone(&mut b);
}

// A save notification can arrive between any two mouse events. Exercise
// the normal update path without starting a transfer or touching a file.
fn show_failed_download(b: &mut Browser) {
    let save = Save::Failed { name: "sample".into(), why: "offline".into() };
    b.on_update(b.active, false, 0, Update::Save(save), Instant::now());
    b.prepare(Instant::now());
    assert!(b.listing);
}

fn gesture_page(content: &str) -> Browser {
    let mut b = window(false);
    b.show_marks(false);
    b.resize((360, 520), 1.0, Instant::now());
    let page = crate::pages::data_url(&format!(
        "<title>Gesture</title><style>*{{margin:0}}body{{font:20px/40px monospace}}</style>\
         {content}<script>window.events='';\
         for(let t of ['mousedown','mousemove','mouseup'])\
         addEventListener(t,()=>window.events+=t.slice(5,6))</script>"
    ));
    b.navigate(&page, Instant::now());
    wait_for(&mut b, "Gesture");
    b.pointer_moved(12.0, b.top() + 20.0);
    b
}

fn gesture_result(b: &mut Browser, expression: &str) -> String {
    b.eval(expression);
    let start = Instant::now();
    loop {
        b.update(Instant::now());
        if let Some(result) = b.take_evaluated() {
            return result.unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
}

// Plain document selection lives in the page session. Ask it directly,
// even when the address field has since taken keyboard focus.
fn check_page_selection(b: &mut Browser, minimum: usize) {
    let page = &b.shown().unwrap().page;
    page.send(Command::FindSelection);
    b.selection_request = Some((page.id, None));
    let start = Instant::now();
    while b.selection_request.is_some() {
        b.update(Instant::now());
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(b.sought.len() > minimum && "abcdefghijklmnopqrstuvwxyz".contains(&b.sought));
}

fn drag_under_download(b: &mut Browser) {
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    show_failed_download(b);
    b.pointer_moved(256.0, b.top() + 20.0);
    assert!(b.in_list().is_some());
    b.pointer_released(false, Instant::now());
    assert!(b.pressed.is_none() && b.listing);
}

#[test]
fn gesture_selection_under_download() {
    let mut b = gesture_page("abcdefghijklmnopqrstuvwxyz");
    drag_under_download(&mut b);
    check_page_selection(&mut b, 10);
}

#[test]
fn gesture_slider_under_download() {
    let mut b = gesture_page("<input type=range value=0 style='width:320px;height:40px'>");
    drag_under_download(&mut b);
    assert_eq!(gesture_result(&mut b, "document.querySelector('input').value > 60"), "true");
}

#[test]
fn gesture_download_owns_hover_and_new_click_after_release() {
    let mut b = gesture_page("abcdefghijklmnopqrstuvwxyz");
    drag_under_download(&mut b);
    b.pointer_moved(160.0, b.top() + 22.0);
    assert!(b.in_list().is_some());
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    b.pointer_released(false, Instant::now());
    assert_eq!(gesture_result(&mut b, "window.events.slice(window.events.indexOf('d'))"), "dmu");
}

#[test]
fn gesture_pane_releases_under_download() {
    let mut b = with_test_pane(None);
    b.pointer_moved(800.0, 300.0);
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    show_failed_download(&mut b);
    b.pointer_moved(800.0, b.top() + 30.0);
    assert!(b.in_list().is_some());
    assert!(b.pane_over().unwrap().pressed.is_some());
    b.pointer_released(false, Instant::now());
    assert!(b.read_pane(panes::Which::Beside, false).unwrap().pressed.is_none());
    assert!(!b.is_over_pane());
}

#[test]
fn gesture_selection_under_suggestions() {
    let mut b = gesture_page("abcdefghijklmnopqrstuvwxyz");
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    b.search_tabs();
    b.prepare(Instant::now());
    b.pointer_moved(180.0, b.top() + 14.0);
    assert!(b.on_suggestion().is_some());
    b.pointer_released(false, Instant::now());
    check_page_selection(&mut b, 5);
}

#[test]
fn gesture_selection_under_menu() {
    let mut b = gesture_page("abcdefghijklmnopqrstuvwxyz");
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    b.downloads.sample_waiting();
    b.open_files_menu();
    b.prepare(Instant::now());
    b.pointer_moved(240.0, b.top() + 15.0);
    assert!(matches!(b.list_hit(), Some(ListHit::Menu(_))));
    b.pointer_released(false, Instant::now());
    check_page_selection(&mut b, 5);
}

#[test]
fn gesture_selection_under_select() {
    let mut b = gesture_page("abcdefghijklmnopqrstuvwxyz");
    assert!(b.pointer_pressed(Mods::default(), Instant::now()));
    let popup = Popup {
        rect: Rect::new(120.0, 0.0, 180.0, 8.0),
        fixed: true,
        options: vec![("One".into(), true), ("Two".into(), true)],
        selected: Some(0),
    };
    b.on_update(b.active, false, 0, Update::Popup(Some(popup)), Instant::now());
    b.prepare(Instant::now());
    b.pointer_moved(210.0, b.top() + 20.0);
    assert_eq!(b.popup_row(), Some(0));
    b.pointer_released(false, Instant::now());
    check_page_selection(&mut b, 5);
}

#[test]
fn polish_suggestion_keeps_the_full_result() {
    let mut b = window(false);
    b.resize((360, 520), 1.0, Instant::now());
    b.search_tabs();
    let full = b.suggestion_rows().unwrap().0.remove(0);
    let shown = b.suggestion_label(&full);
    let prefix = shown.strip_suffix('…').expect("missing ellipsis");
    assert!(!prefix.is_empty() && full.starts_with(prefix));
    assert_eq!(b.suggestion_rows().unwrap().0[0], full);
    b.resize((1100, 640), 1.0, Instant::now());
    assert_eq!(b.suggestion_label(&full), full);
}

#[test]
fn polish_german_tab_menu() {
    let mut b = window(false);
    b.open_front_menu();
    let names: Vec<_> = b.menu().unwrap().into_iter().map(|e| e.0).collect();
    assert_eq!(names, [
        "Neu laden", "Duplizieren", "Tab anheften", "Website stummschalten",
        "Tab schließen", "Andere Tabs schließen", "Tabs rechts schließen",
        "Geschlossenen Tab wieder öffnen", "Tab zu neuer Gruppe hinzufügen",
    ]);
}

#[test]
fn polish_reading_follows_downloads() {
    use lean_ipc::access::Role;
    let mut search = window(false);
    search.downloads.sample_transfers();
    search.search_tabs();
    search.toggle_list();
    assert!(search.suggestion_rows().is_some());
    for mut b in [covered_files_menu(), search] {
        assert!(b.download_origin().is_some());
        b.read_aloud(true);
        b.tend_reading(Instant::now());
        let reading = b.reading().unwrap();
        assert!(reading.all().any(|(_, n)| n.role == Role::List && n.name == "Downloads"));
        assert!(!reading.all().any(|(_, n)| matches!(n.role, Role::Menu | Role::ListBox)));
    }
}
