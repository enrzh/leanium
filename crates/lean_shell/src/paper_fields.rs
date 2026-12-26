//! The fields of a form in a PDF file: controls that lie over the picture of a page, so that
//! one types, copies, undoes and goes on with Tab as in any other. No `<form>` is around them,
//! so nothing is ever sent. Of the file only texts are in the markup, escaped, and in styles
//! only numbers. A control that the picture shows already is clear until it has the focus.
use crate::paper_page::escape;
use lean_ipc::media::fields::{Field, Kind, Notes};
use std::fmt::Write;

/// What is said about a form above the pages.
pub(crate) fn told(notes: Notes, any: bool) -> String {
    let mut out = String::new();
    let mut say = |text: &str| out.push_str(&format!("<p align=center><font size=2>{text}</font></p>"));
    match notes {
        Notes { encrypted: true, .. } => say("The form in this file cannot be filled in here, as the file is encrypted. It is shown as it is."),
        Notes { unread: true, .. } if any => say("Some fields of this form cannot be filled in here."),
        Notes { unread: true, .. } => say("The form in this file cannot be filled in here. It is shown as it is."),
        _ => {}
    }
    if any && notes.signed {
        say("This file is signed. A filled copy keeps the signature, but programs will say that the file was changed after it.");
    }
    if any && notes.calculates {
        say("This form calculates some values with scripts. They do not run here, so fill in these fields yourself.");
    }
    out
}

/// The controls of a page that is shown with this size.
pub(crate) fn layer(out: &mut String, page: usize, (width, height): (u32, u32), fields: &[Field]) {
    for (i, f) in fields
        .iter()
        .enumerate()
        .filter(|(_, f)| f.page as usize == page)
    {
        let [x, y, right, bottom] = f.rect.map(|n| 100.0 * f64::from(n) / 65535.0);
        let (w, h) = (right - x, bottom - y);
        let mut attrs = format!(
            "id=widget{i} autocomplete=off style=\"position:absolute;left:{x:.5}%;top:{y:.5}%;width:{w:.5}%;height:{h:.5}%;box-sizing:border-box;margin:0;"
        );
        if f.painted {
            attrs.push_str("opacity:0;");
        }
        // About as large as PDF programs write into a field of this height.
        let font = (f64::from(height) * h / 100.0 * 0.7).clamp(4.0, 16.0);
        if f.kind == Kind::Comb {
            // A letter of such a font is 0.6 wide.
            let cell = f64::from(width) * w / 100.0 / f64::from(f.max.max(1));
            let font = font.min(cell / 0.6);
            let space = (cell - 0.6 * font).max(0.0);
            let _ = write!(
                attrs,
                "font-family:monospace;font-size:{font:.2}px;letter-spacing:{space:.3}px;border:0;padding:0 0 0 {:.3}px;",
                space / 2.0
            );
        } else if !matches!(f.kind, Kind::Check | Kind::Radio) {
            let _ = write!(attrs, "font-size:{font:.2}px;padding:0 2px;");
        }
        // By the name the parts of a field know each other.
        let _ = write!(attrs, "\" name=group{}", f.group);
        if f.required {
            attrs.push_str(" required title=\"Required\"");
        }
        match f.kind {
            _ if !f.locked => {}
            // Can still be copied.
            Kind::Text | Kind::Comb | Kind::Lines => attrs.push_str(" readonly tabindex=-1"),
            _ => attrs.push_str(" disabled"),
        }
        let value = escape(&f.value);
        match &f.kind {
            Kind::Text | Kind::Comb => {
                let _ = write!(out, "<input {attrs} maxlength={} value=\"{value}\">", f.max);
            }
            Kind::Lines => {
                let _ = write!(
                    out,
                    "<textarea {attrs} maxlength={}>\n{value}</textarea>",
                    f.max
                );
            }
            Kind::Check | Kind::Radio => {
                let kind = if f.kind == Kind::Radio {
                    "radio"
                } else {
                    "checkbox"
                };
                let checked = if f.value == "1" { " checked" } else { "" };
                let _ = write!(
                    out,
                    "<input {attrs} type={kind}{checked}>"
                );
            }
            Kind::Choice(labels) => {
                let _ = write!(out, "<select {attrs}><option value=\"\"></option>");
                for (j, label) in labels.iter().enumerate() {
                    let selected = if j.to_string() == f.value {
                        " selected"
                    } else {
                        ""
                    };
                    let _ = write!(
                        out,
                        "<option value={j}{selected}>{}</option>",
                        escape(label)
                    );
                }
                out.push_str("</select>");
            }
        }
    }
}
