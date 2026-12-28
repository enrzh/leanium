//! Derive a form section from markup only. Neither focus nor submission consults the store.
use super::*;
use lean_ipc::address::{
    Address,
    Part::{self, *},
    LIMIT, PARTS,
};

#[derive(PartialEq, Eq)]
pub(super) struct Target {
    pub(super) node: NodeId,
    form: Option<NodeId>,
    section: String,
    part: Part,
}

fn named(raw: &str) -> Option<(&'static str, Part)> {
    if raw.len() > 128 {
        return None;
    }
    let key: String = raw
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    let (mut name, mut section) = (key.as_str(), "");
    for (prefix, group) in [
        ("shipping", "shipping"),
        ("delivery", "shipping"),
        ("liefer", "shipping"),
        ("billing", "billing"),
        ("rechnungs", "billing"),
    ] {
        if let Some(rest) = name.strip_prefix(prefix) {
            (name, section) = (rest, group);
            break;
        }
    }
    let part = match name {
        "name" | "fullname" | "yourname" | "vollständigername" | "vollstaendigername" => Name,
        "givenname" | "firstname" | "fname" | "vorname" => Given,
        "lastname" | "surname" | "familyname" | "lname" | "nachname" | "familienname" => Family,
        "organization" | "company" | "firma" | "unternehmen" => Company,
        "street" | "streetaddress" | "address" | "address1" | "addressline1" | "adresse"
        | "anschrift" | "str" | "straße" | "strasse" | "strassehausnummer" | "straßehausnummer" => {
            Street
        }
        "housenumber" | "houseno" | "hausnummer" | "hausnr" => House,
        "address2" | "addressline2" | "apartment" | "zusatz" | "adresszusatz" => Extra,
        "zip" | "zipcode" | "postalcode" | "postcode" | "plz" | "postleitzahl" => Zip,
        "city" | "town" | "ort" | "stadt" | "wohnort" => City,
        "region" | "state" | "province" | "bundesland" => Region,
        "country" | "countryname" | "land" => Country,
        "phone" | "phonenumber" | "tel" | "telephone" | "mobile" | "telefon" | "telefonnummer"
        | "mobil" | "handy" => Phone,
        "email" | "mail" | "emailaddress" | "emailadresse" => Email,
        _ => return None,
    };
    Some((section, part))
}

pub(super) fn target(d: &Document, node: NodeId) -> Option<Target> {
    let kind = forms::input_type(d, node);
    if !(matches!(kind.as_deref(), Some("text" | "tel" | "email" | "number"))
        || matches!(d.tag(node), Some(a::TEXTAREA | a::SELECT)))
        || !is_writable(d, node)
        || d.attr_by_name(node, "hidden").is_some()
        || d.attr_by_name(node, "multiple").is_some()
    {
        return None;
    }
    let form = forms::form_of(d, node);
    let attr = |key| d.attr_by_name(node, key).unwrap_or("").trim();
    let auto = attr("autocomplete");
    if auto.len() > 192 {
        return None;
    }
    let auto = auto.to_ascii_lowercase();
    let (section, part) = if auto.is_empty() || auto == "on" {
        if auto.is_empty() && form.is_some_and(|f| is_for(d, f, |v| v == "off")) {
            return None;
        }
        for field in [attr("name"), attr("id")] {
            if field.len() > 128 {
                return None;
            }
            let key = field.to_ascii_lowercase();
            if [
                "card",
                "kreditkarte",
                "kartennummer",
                "cvv",
                "cvc",
                "otp",
                "one-time",
                "password",
                "passwort",
            ]
            .iter()
            .any(|word| key.contains(*word))
                || key.starts_with("cc")
            {
                return None;
            }
        }
        let (section, part) = named(attr("name"))
            .or_else(|| named(attr("id")))
            .or_else(|| match kind.as_deref() {
                Some("tel") => Some(("", Phone)),
                Some("email") => Some(("", Email)),
                _ => None,
            })?;
        (section.to_owned(), part)
    } else {
        let mut words = auto.split_ascii_whitespace().peekable();
        let section = words.next_if(|s| s.starts_with("section-")).unwrap_or("");
        let group = words
            .next_if(|s| matches!(*s, "billing" | "shipping"))
            .unwrap_or("");
        words.next_if(|s| matches!(*s, "work" | "home" | "mobile"));
        let part = match words.next()? {
            "name" => Name,
            "given-name" => Given,
            "family-name" => Family,
            "organization" => Company,
            "street-address" | "address-line1" => Street,
            "address-line2" => Extra,
            "postal-code" => Zip,
            "address-level2" => City,
            "address-level1" => Region,
            "country" | "country-name" => Country,
            "tel" | "tel-national" => Phone,
            "email" => Email,
            _ => return None,
        };
        if words.next().is_some() {
            return None;
        }
        (
            format!(
                "{section}{sep}{group}",
                sep = if section.is_empty() { "" } else { " " }
            ),
            part,
        )
    };
    Some(Target {
        node,
        form,
        section,
        part,
    })
}

fn value(a: &Address, part: Part, split_house: bool) -> String {
    let join = |x, y| format!("{} {}", a.get(x), a.get(y)).trim().to_owned();
    match part {
        Name if a.get(Name).is_empty() => join(Given, Family),
        Given | Family if a.get(part).is_empty() => {
            let name = a.get(Name);
            let (given, family) = name.split_once(' ').unwrap_or((name, ""));
            if part == Given { given } else { family }.to_owned()
        }
        Street if !split_house => join(Street, House),
        _ => a.get(part).to_owned(),
    }
}

impl PageSession<'_> {
    fn address_visible(&self, n: NodeId) -> bool {
        if !self
            .rect_of(n)
            .is_some_and(|(r, _)| r.width >= 4.0 && r.height >= 4.0)
        {
            return false;
        }
        let view = self.view.borrow();
        let Some(styles) = &view.styles else {
            return false;
        };
        self.engine.doc(|d| {
            displayed(d, styles, n)
                && styles
                    .get(n)
                    .is_some_and(|s| s.text.visibility == lean_style::Visibility::Visible)
                && std::iter::once(n)
                    .chain(around(d, n))
                    .all(|p| styles.get(p).is_none_or(|s| s.rare.opacity > 0.0))
        })
    }

    // Use the same clips, transforms and stacking order as a pointer press.
    fn address_exposed(&self, n: NodeId) -> bool {
        let Some((r, fixed)) = self.rect_of(n) else {
            return false;
        };
        let v = self.view.borrow();
        let size = v.viewport();
        let (sx, sy) = if fixed { (0., 0.) } else { v.scroll };
        drop(v);
        let x = r.x + r.width / 2. - sx;
        let y = r.y + r.height / 2. - sy;
        x >= 2.
            && y >= 2.
            && x + 2. <= size.width
            && y + 2. <= size.height
            && self.address_visible(n)
            && [(-1.5, -1.5), (1.5, 1.5), (0., 0.)]
                .into_iter()
                .all(|(dx, dy)| self.hit((x + dx, y + dy)).is_some_and(|hit| hit.node == n))
    }

    pub(in crate::session::input) fn address_sent(&mut self, form: NodeId) {
        if self.is_framed() || self.input.logins.edited.is_empty() {
            return;
        }
        let controls = self.engine.doc(|d| forms::controls(d, form));
        let mut groups: Vec<(String, Address, bool)> = Vec::new();
        for n in controls.iter().copied().take(MOST_FIELDS) {
            let Some(t) = self.engine.doc(|d| {
                target(d, n).filter(|_| d.attr_by_name(n, "name").is_some_and(|s| !s.is_empty()))
            }) else {
                continue;
            };
            if !self.address_visible(n) {
                continue;
            }
            let raw = self.engine.doc(|d| forms::value(d, n));
            if raw.is_empty() || raw.len() > LIMIT {
                continue;
            }
            if groups.len() < 8 && !groups.iter().any(|g| g.0 == t.section) {
                groups.push((t.section.clone(), Address::default(), false));
            }
            if let Some((_, a, touched)) = groups.iter_mut().find(|g| g.0 == t.section) {
                *touched |= self.input.logins.edited.contains(&n);
                if a.get(t.part).is_empty() {
                    let mut lines = raw.lines();
                    a.set(t.part, lines.next().unwrap_or(""));
                    if t.part == Street && a.get(Extra).is_empty() {
                        a.set(Extra, lines.next().unwrap_or(""));
                    }
                }
            }
        }
        self.input.logins.edited.retain(|n| !controls.contains(n));
        for (_, address, _) in groups.into_iter().filter(|g| g.2 && g.1.complete()).take(2) {
            self.updates.push(Update::Address(
                self.security.origin().to_string(),
                Box::new(address),
            ));
        }
    }

    pub(in crate::session) fn fill_address(&mut self, number: u32, address: &Address) {
        if self.is_framed() || number != self.input.logins.number {
            return;
        }
        let Some(anchor) = self.input.logins.address.take() else {
            return;
        };
        self.hurry();
        self.refresh();
        let current = |s: &Self, t: &Target| {
            s.engine.doc(|d| {
                d.is_alive(t.node)
                    && connected(d, t.node)
                    && target(d, t.node).as_ref() == Some(t)
                    && (t.node == anchor.node
                        || (!s.input.logins.edited.contains(&t.node)
                            && forms::value(d, t.node).is_empty()))
            })
        };
        if self.input.edit.as_ref().map(|e| e.node) != Some(anchor.node)
            || !current(self, &anchor)
            || !self.address_exposed(anchor.node)
        {
            return;
        }
        // Snapshot membership before any input event. Never follow a replacement control.
        let mut group = self.engine.doc(|d| {
            fields(d, anchor.node)
                .into_iter()
                .take(MOST_FIELDS)
                .filter_map(|n| target(d, n))
                .filter(|t| t.form == anchor.form && t.section == anchor.section)
                .collect::<Vec<_>>()
        });
        group.retain(|t| {
            t.node == anchor.node || (current(self, t) && self.address_exposed(t.node))
        });
        group.sort_by_key(|t| t.node != anchor.node);
        let split_house = group.iter().any(|t| t.part == House);
        let mut seen = [false; PARTS.len()];
        for t in group {
            if std::mem::replace(&mut seen[t.part as usize], true)
                || (t.node != anchor.node && (!current(self, &t) || !self.address_exposed(t.node)))
            {
                continue;
            }
            let n = t.node;
            let mut text = value(address, t.part, split_house);
            if text.is_empty() {
                continue;
            }
            if self.engine.doc(|d| d.tag(n) == Some(a::SELECT)) {
                let index = self.engine.doc(|d| {
                    forms::options(d, n).iter().position(|&o| {
                        forms::option_value(d, o).eq_ignore_ascii_case(&text)
                            || forms::option_label(d, o).eq_ignore_ascii_case(&text)
                    })
                });
                if let Some(i) = index {
                    self.choose_option(n, i);
                }
            } else {
                if t.part == Street
                    && self.engine.doc(|d| d.tag(n) == Some(a::TEXTAREA))
                    && !address.get(Extra).is_empty()
                {
                    text.push('\n');
                    text.push_str(address.get(Extra));
                }
                self.put_in(n, &text);
            }
            // Event handlers can move or conceal the next control.
            self.hurry();
            self.refresh();
        }
    }
}
