//! Reading a text by its units, each as an element of its own.

use crate::{Any, OffsetKind, Out};

/// A place between two units of a text.
///
/// Read on from it to go through a text piece by piece: finding a unit by its number takes a look
/// at every character before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TextPlace {
    /// Where the character of the next unit starts, in bytes.
    byte: usize,
    /// How many units of that character are behind this place.
    within: usize,
}

fn units(c: char, encoding: OffsetKind) -> usize {
    match encoding {
        OffsetKind::Bytes => c.len_utf8(),
        OffsetKind::Utf16 => c.len_utf16(),
    }
}

impl TextPlace {
    /// The place in front of the unit at `offset`, or the end of `text` if that is before it.
    pub(crate) fn at(text: &str, offset: usize, encoding: OffsetKind) -> Self {
        let mut left = offset;
        for (byte, c) in text.char_indices() {
            let len = units(c, encoding);
            if left < len {
                return TextPlace { byte, within: left };
            }
            left -= len;
        }
        TextPlace {
            byte: text.len(),
            within: 0,
        }
    }

    /// Reads units of `text` into `buf` from here on, and goes behind them. Returns how many
    /// there were.
    ///
    /// A character that takes several gives itself at the first one and empty strings after it.
    pub(crate) fn read(&mut self, text: &str, buf: &mut [Out], encoding: OffsetKind) -> usize {
        let mut read = 0;
        for c in text[self.byte..].chars() {
            let len = units(c, encoding);
            while self.within < len {
                if read == buf.len() {
                    return read;
                }
                let value = if self.within == 0 {
                    String::from(c)
                } else {
                    String::new()
                };
                buf[read] = Out::Any(Any::from(value));
                read += 1;
                self.within += 1;
            }
            self.byte += c.len_utf8();
            self.within = 0;
        }
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_reads_the_same_in_pieces_of_any_size() {
        let text = "aé😀b";
        for (encoding, expected) in [
            (OffsetKind::Bytes, vec!["a", "é", "", "😀", "", "", "", "b"]),
            (OffsetKind::Utf16, vec!["a", "é", "😀", "", "b"]),
        ] {
            let expected: Vec<Out> = expected.into_iter().map(|s| Out::Any(s.into())).collect();
            for size in 1..=expected.len() + 1 {
                let mut place = TextPlace::default();
                let mut all = Vec::new();
                loop {
                    let mut buf = vec![Out::default(); size];
                    let read = place.read(text, &mut buf, encoding);
                    if read == 0 {
                        break;
                    }
                    all.extend(buf.into_iter().take(read));
                    assert_eq!(place, TextPlace::at(text, all.len(), encoding));
                }
                assert_eq!(all, expected);
            }
        }
    }
}
