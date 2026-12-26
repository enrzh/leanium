//! Native controls over the page bitmap. There is no enclosing form. Only
//! numbers from validated geometry and fixed CSS enter style attributes.
use crate::paper_page::escape;
use lean_ipc::media::fields::{Field, Kind};
use std::fmt::Write;

pub(crate) fn layer(out: &mut String, page: usize, width: u32, fields: &[Field]) {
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
        if f.kind == Kind::Comb {
            let cell = f64::from(width) * w / 100.0 / f64::from(f.max.max(1));
            let _ = write!(
                attrs,
                "font-family:monospace;font-size:12px;letter-spacing:{:.3}px;",
                (cell - 7.2).max(0.0)
            );
        }
        attrs.push('"');
        if f.required {
            attrs.push_str(" required title=\"Required\"");
        }
        if f.locked {
            attrs.push_str(" disabled");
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
                    "<input {attrs} type={kind} name=group{}{checked}>",
                    f.group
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
