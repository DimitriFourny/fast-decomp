//! Named constants of library call arguments: which names a parameter's value may be spelled
//! with (`open(path, O_WRONLY | O_CREAT, 0644)`). The sets are curated per function and
//! parameter; the values are the ones the ABI's headers define.

use std::fmt;

use crate::format::ConstantKind;
use crate::library::Library;

/// The constants a parameter of a library function takes.
#[derive(Clone, Copy)]
pub struct ConstantSet<'a> {
    library: &'a Library,
    kind: ConstantKind,
    names: &'static str,
    fields: &'static str,
}

fn mask(bits: u32) -> u128 {
    if bits >= 128 { u128::MAX } else { (1u128 << bits) - 1 }
}

fn list(names: &'static str) -> impl Iterator<Item = &'static str> {
    names.split(',').filter(|name| !name.is_empty())
}

impl Library {
    /// The constant set of parameter `param` (0-based) of the function with C name `function`
    /// (a [`crate::Prototype::name`]), if the data has one.
    pub fn constant_set(&self, function: &str, param: usize) -> Option<ConstantSet<'_>> {
        let (kind, names, fields) = self.constant_set_data(function, param)?;
        Some(ConstantSet { library: self, kind, names, fields })
    }
}

impl<'a> ConstantSet<'a> {
    pub fn kind(&self) -> ConstantKind {
        self.kind
    }

    /// A name's value truncated to `bits`; a mask may also be written as a hexadecimal literal.
    fn value(&self, name: &str, bits: u32) -> Option<u128> {
        let value = match name.strip_prefix("0x") {
            Some(digits) => i128::from_str_radix(digits, 16).ok()?,
            None => self.library.constant(name)?,
        };
        Some(value as u128 & mask(bits))
    }

    /// `(mask name, member names)` of each value field inside a flag word.
    fn fields(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.fields.split(';').filter_map(|field| field.split_once(':'))
    }

    /// Every name of the set this ABI's headers define, with its value truncated to `bits`.
    pub fn names(&self, bits: u32) -> impl Iterator<Item = (&'static str, u128)> + '_ {
        list(self.names)
            .chain(self.fields().flat_map(|(_, names)| list(names)))
            .filter_map(move |name| Some((name, self.value(name, bits)?)))
    }

    /// The names whose value is exactly `value` (as a `bits`-wide argument): the possible
    /// spellings of a single constant. Use [`ConstantSet::write`] for an OR of flags.
    pub fn names_for(&self, value: u64, bits: u32) -> impl Iterator<Item = &'static str> + '_ {
        let word = u128::from(value) & mask(bits);
        self.names(bits).filter(move |&(_, named)| named == word).map(|(name, _)| name)
    }

    /// Writes the source spelling of `value` as a `bits`-wide argument (`O_WRONLY | O_CREAT`,
    /// `0644`, `SEEK_END`) and returns true, or writes nothing and returns false when the value
    /// has no exact spelling. A `Values` set needs an equal name; a `Flags` set needs at least
    /// one name and prints the bits no name covers as a hexadecimal remainder; an `Octal` set
    /// prints file modes between 010 and 07777.
    pub fn write(&self, value: u64, bits: u32, out: &mut impl fmt::Write) -> Result<bool, fmt::Error> {
        let word = u128::from(value) & mask(bits);
        match self.kind {
            ConstantKind::Octal => {
                if !(8..=0o7777).contains(&word) {
                    return Ok(false);
                }
                write!(out, "0{word:o}")?;
                Ok(true)
            }
            ConstantKind::Values => match self.names_for(value, bits).next() {
                Some(name) => {
                    out.write_str(name)?;
                    Ok(true)
                }
                None => Ok(false),
            },
            ConstantKind::Flags => self.write_flags(word, bits, out),
        }
    }

    fn write_flags(&self, word: u128, bits: u32, out: &mut impl fmt::Write) -> Result<bool, fmt::Error> {
        // Dry run first: nothing is written unless the whole word has a spelling.
        for emit in [false, true] {
            let mut rest = word;
            let mut parts = Parts { emit, count: 0 };
            let mut named = false;
            // A field holds one of its values, zero included: `O_RDONLY | O_CREAT`.
            for (field_mask, names) in self.fields() {
                let Some(field_mask) = self.value(field_mask, bits) else { continue };
                let value = rest & field_mask;
                if let Some(name) = list(names).find(|name| self.value(name, bits) == Some(value)) {
                    parts.add(out, name)?;
                    named |= value != 0;
                    rest &= !field_mask;
                }
            }
            if word == 0 && parts.count == 0 {
                return match self.flag_names(bits).find(|&(_, value)| value == 0) {
                    Some((name, _)) => {
                        out.write_str(name)?;
                        Ok(true)
                    }
                    None => Ok(false),
                };
            }
            // Wider masks first, so a combined name wins over its parts; ties keep list order.
            for width in (1..=bits.min(128)).rev() {
                for (name, value) in self.flag_names(bits) {
                    if value.count_ones() == width && rest & value == value {
                        parts.add(out, name)?;
                        named = true;
                        rest &= !value;
                    }
                }
            }
            // A zero field value alone spells a zero word, never other bits (`O_RDONLY | 0x8`).
            if parts.count == 0 || (!named && rest != 0) {
                return Ok(false);
            }
            if emit && rest != 0 {
                write!(out, " | {rest:#x}")?;
            }
        }
        Ok(true)
    }

    /// The plain flags: the set's names, preceded by the members of fields whose mask this ABI
    /// does not define (they are ordinary flags there).
    fn flag_names(&self, bits: u32) -> impl Iterator<Item = (&'static str, u128)> + '_ {
        self.fields()
            .filter(move |(field_mask, _)| self.value(field_mask, bits).is_none())
            .flat_map(|(_, names)| list(names))
            .chain(list(self.names))
            .filter_map(move |name| Some((name, self.value(name, bits)?)))
    }
}

/// The `|`-separated names of a flag word; counts without writing on the dry run.
struct Parts {
    emit: bool,
    count: u32,
}

impl Parts {
    fn add(&mut self, out: &mut impl fmt::Write, name: &str) -> fmt::Result {
        if self.emit {
            if self.count > 0 {
                out.write_str(" | ")?;
            }
            out.write_str(name)?;
        }
        self.count += 1;
        Ok(())
    }
}
