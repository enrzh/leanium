//! One postal address, either submitted or explicitly chosen. Never a list.
use crate::secret::Zeroize;
use crate::wire::{Fault, Reader, Wire, Writer};

/// Parts in storage order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// Full name.
    Name,
    /// Given name.
    Given,
    /// Family name.
    Family,
    /// Organization.
    Company,
    /// First address line.
    Street,
    /// Separate house number.
    House,
    /// Second address line.
    Extra,
    /// Postal code.
    Zip,
    /// Locality.
    City,
    /// State or province.
    Region,
    /// Country name or code.
    Country,
    /// Telephone number.
    Phone,
    /// Email address.
    Email,
}

use Part::*;
/// Also the order of the fields in the editor.
pub const PARTS: [Part; 13] = [
    Name, Given, Family, Company, Street, House, Extra, Zip, City, Region, Country, Phone, Email,
];
/// Keeps the whole message within MAX_SECRET_BODY.
pub const LIMIT: usize = 150;
const _: () = assert!(PARTS.len() * (LIMIT + 4) + 32 <= crate::secret::MAX_SECRET_BODY);

/// A single address. Values are single lines.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct Address([String; PARTS.len()]);

impl std::fmt::Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Address")
    }
}

impl Drop for Address {
    fn drop(&mut self) {
        self.0.iter_mut().for_each(Zeroize::zeroize);
    }
}

impl Address {
    /// The literal value, without inferring any missing parts.
    pub fn get(&self, part: Part) -> &str {
        &self.0[part as usize]
    }

    /// Reject controls and overlong values rather than truncating.
    pub fn set(&mut self, part: Part, value: &str) -> bool {
        if value.len() > LIMIT || value.chars().any(char::is_control) {
            return false;
        }
        let slot = &mut self.0[part as usize];
        slot.zeroize();
        slot.push_str(value.trim());
        true
    }

    /// Enough for a postal address, including countries without postal codes.
    pub fn complete(&self) -> bool {
        !self.get(Street).is_empty() && (!self.get(City).is_empty() || !self.get(Zip).is_empty())
    }
}

impl Wire for Address {
    fn write(&self, to: &mut Writer) {
        for value in &self.0 {
            to.text(value);
        }
    }
    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        let mut address = Self::default();
        for part in PARTS {
            if !address.set(part, from.text(LIMIT, "address")?) {
                return Err(Fault::Value("address"));
            }
        }
        Ok(address)
    }
}
