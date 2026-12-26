//! Passive controls only. Never send PDF dictionaries, actions or filenames.
use super::{Area, Fault, MAX_SHEETS, Reader, Writer, area};

/// Maximum size of an incremental update.
pub const REVISION: usize = 3 << 20;
/// Maximum widgets per document.
pub const COUNT: usize = 512;
/// Maximum UTF-8 bytes per value.
pub const LENGTH: usize = 4096;
/// Maximum aggregate wire size.
pub const BUDGET: usize = 512 << 10;

/// Display and edit semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Plain text.
    Text,
    /// Text with line breaks.
    Lines,
    /// One character per cell.
    Comb,
    /// Independent switch.
    Check,
    /// One of a group.
    Radio,
    /// Single selection, labels in document order.
    Choice(Vec<String>),
}

/// A widget located in normalized page coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// Zero-based page.
    pub page: u32,
    /// Shared field identity.
    pub group: u32,
    /// Visible rectangle.
    pub rect: Area,
    /// Editing mode.
    pub kind: Kind,
    /// Text, 1 or 0, or decimal choice index.
    pub value: String,
    /// Character limit.
    pub max: u16,
    /// Editing prohibited.
    pub locked: bool,
    /// Required for completion.
    pub required: bool,
    /// Normal appearance supplied by the file.
    pub painted: bool,
}

impl Field {
    /// Conservative size on the wire.
    pub fn cost(&self) -> usize {
        let options = match &self.kind {
            Kind::Choice(labels) => labels.iter().map(|s| 4 + s.len()).sum(),
            _ => 0usize,
        };
        32 + self.value.len() + options
    }

    pub(super) fn write(&self, to: &mut Writer) {
        to.u32(self.page);
        to.u32(self.group);
        self.rect.iter().for_each(|n| to.u16(*n));
        to.text(&self.value);
        to.u16(self.max);
        to.bool(self.locked);
        to.bool(self.required);
        to.bool(self.painted);
        match &self.kind {
            Kind::Text => to.u8(0),
            Kind::Lines => to.u8(1),
            Kind::Comb => to.u8(2),
            Kind::Check => to.u8(3),
            Kind::Radio => to.u8(4),
            Kind::Choice(labels) => {
                to.u8(5);
                to.list(labels, |w, s| w.text(s));
            }
        }
    }

    pub(super) fn read(r: &mut Reader<'_>) -> Result<Self, Fault> {
        let page = r.u32()?;
        let group = r.u32()?;
        let rect = area(r)?;
        let value = r.text(LENGTH, "value")?.to_owned();
        let max = r.u16()?;
        let locked = r.bool()?;
        let required = r.bool()?;
        let painted = r.bool()?;
        let kind = match r.u8()? {
            0 => Kind::Text,
            1 => Kind::Lines,
            2 => Kind::Comb,
            3 => Kind::Check,
            4 => Kind::Radio,
            5 => Kind::Choice(r.list(128, "options", |r| Ok(r.text(512, "label")?.to_owned()))?),
            _ => return Err(Fault::Value("field type")),
        };
        if page as usize >= MAX_SHEETS
            || max == 0
            || max as usize > LENGTH
            || rect[0] == rect[2]
            || rect[1] == rect[3]
        {
            return Err(Fault::Value("field"));
        }
        Ok(Self {
            page,
            group,
            rect,
            value,
            max,
            locked,
            required,
            painted,
            kind,
        })
    }
}
