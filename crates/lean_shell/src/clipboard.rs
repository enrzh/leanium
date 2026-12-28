//! Representations of one async ClipboardItem at the browser boundary.
//! The existing permission channel carries strings. Each field is base64,
//! with '-' for a missing representation and an empty field for empty text.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use lean_ipc::act::{MAX_PASTE, MAX_RICH};
use lean_sys::PasteFormats;

/// Strip active content on both sides of the system clipboard.
fn clean(item: &mut PasteFormats) -> Option<()> {
    let mut size = item.text.as_ref().map_or(0, String::len);
    if size > MAX_PASTE {
        return None;
    }
    if let Some(html) = &mut item.html {
        if html.len() > MAX_PASTE {
            return None;
        }
        *html = lean_dom::clean_html(html, &|url| Some(url.to_owned()));
        if html.len() > MAX_PASTE {
            return None;
        }
        size = size.saturating_add(html.len());
    }
    if let Some(png) = &mut item.png {
        if png.len() > MAX_RICH {
            return None;
        }
        *png = lean_paint::clean_png(png, 16 << 20)?;
        size = size.saturating_add(png.len());
    }
    (size <= MAX_RICH).then_some(())
}

/// Answer a granted read. File URLs are never among the representations.
pub fn answer(mut item: PasteFormats) -> Option<String> {
    item.convert_image(MAX_RICH);
    clean(&mut item)?;
    let fields = [
        item.text.as_deref().map(str::as_bytes),
        item.html.as_deref().map(str::as_bytes),
        item.png.as_deref(),
    ];
    let encoded = fields
        .map(|part| part.map_or_else(|| "-".to_owned(), |bytes| STANDARD.encode(bytes)))
        .join("\n");
    (encoded.len() <= MAX_RICH).then_some(encoded)
}

/// Validate a complete write before the browser clears the old contents.
pub fn written(words: &str) -> Option<PasteFormats> {
    if words.len() > MAX_RICH {
        return None;
    }
    let mut fields = words.split('\n');
    let mut next = || match fields.next()? {
        "-" => Some(None),
        data => Some(Some(STANDARD.decode(data).ok()?)),
    };
    let text = next()?.map(String::from_utf8).transpose().ok()?;
    let html = next()?.map(String::from_utf8).transpose().ok()?;
    let png = next()?;
    if fields.next().is_some() || (text.is_none() && html.is_none() && png.is_none()) {
        return None;
    }
    let mut item = PasteFormats {
        text,
        html,
        png,
        ..Default::default()
    };
    clean(&mut item)?;
    Some(item)
}

#[test]
fn text_and_markup_have_independent_limits() {
    let item = PasteFormats {
        text: Some("a".repeat(700 << 10)),
        html: Some("b".repeat(400 << 10)),
        ..Default::default()
    };
    let copy = written(&answer(item).unwrap()).unwrap();
    assert_eq!(copy.html.unwrap().len(), 400 << 10);
    assert_eq!(copy.text.unwrap().len(), 700 << 10);
}

#[test]
fn clipboard_formats_are_clean_in_both_directions() {
    let html = "<b onclick='evil()'>Hi</b><script>evil()</script>";
    let words = format!("SGk=\n{}\n-", STANDARD.encode(html));
    let item = written(&words).unwrap();
    assert_eq!(item.html.as_deref(), Some("<b>Hi</b>"));
    let item = PasteFormats {
        html: Some(html.into()),
        ..item
    };
    assert_eq!(answer(item).unwrap(), "SGk=\nPGI+SGk8L2I+\n-");
    let png = lean_paint::encode_png(&lean_paint::Pixmap::new(1, 1).unwrap());
    let all = format!("SGk=\nPGI+SGk8L2I+\n{}", STANDARD.encode(&png));
    assert_eq!(answer(written(&all).unwrap()).unwrap(), all);
    assert!(written("SGk=\n-\nYWJj").is_none());
    assert!(written(&"a".repeat(MAX_RICH + 1)).is_none());
}
