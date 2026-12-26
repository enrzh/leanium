//! A field for a new password, and what the page says of the passwords it takes. The browser
//! makes one from that; all of it is only a wish of the page.

use crate::act::Field;
use crate::favor::{area_in, area_out};
use crate::wire::{Fault, Reader, Writer};

/// Longest `passwordrules` and longest `pattern`. A longer one is left out: a part of it would
/// say something else.
pub const MAX_RULE: usize = 1024;

/// What a page says of a new password.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldRules {
    /// `minlength` and `maxlength`, in UTF-16 units.
    pub least: Option<u32>,
    /// See `least`.
    pub most: Option<u32>,
    /// `passwordrules`.
    pub rules: String,
    /// `pattern`.
    pub pattern: String,
}

/// A field that a new password could go into.
#[derive(Clone, Debug, PartialEq)]
pub struct NewField {
    /// Where it is, and its number.
    pub field: Field,
    /// It is for a new one for sure. If not, a saved one may be meant.
    pub sure: bool,
    /// See there.
    pub rules: FieldRules,
}

impl NewField {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.u32(self.field.number);
        area_out(to, &self.field.area);
        to.bool(self.field.fixed);
        to.bool(self.field.led);
        to.bool(self.sure);
        to.option(self.rules.least, Writer::u32);
        to.option(self.rules.most, Writer::u32);
        for text in [&self.rules.rules, &self.rules.pattern] {
            to.text(if text.len() <= MAX_RULE { text } else { "" });
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<NewField, Fault> {
        let field = Field { number: from.u32()?, area: area_in(from)?, fixed: from.bool()?, led: from.bool()? };
        let sure = from.bool()?;
        let (least, most) = (from.option(Reader::u32)?, from.option(Reader::u32)?);
        let rules = from.text(MAX_RULE, "password rules")?.to_owned();
        let pattern = from.text(MAX_RULE, "pattern")?.to_owned();
        Ok(NewField { field, sure, rules: FieldRules { least, most, rules, pattern } })
    }
}
