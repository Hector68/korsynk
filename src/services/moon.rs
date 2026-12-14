//! Moon+ Reader's own position coordinates.
//!
//! Moon+ writes `<timestamp>*<chapter>@<page>#<offset>:<percent>%` into a `.po` cache file, and
//! every field means something specific:
//!
//! * `chapter` is the **1-based index of a table-of-contents entry** — not an EPUB spine index.
//!   `0` means "before the first entry". Moon+ lists the entries of the NCX or of the EPUB 3
//!   navigation document in document order, nested levels included, and numbers them from one.
//! * `offset` counts characters (codepoints) from that entry's anchor, not from the start of the
//!   spine item and not from the start of the book. Offsets may run past the entry's end; Moon+
//!   keeps them and lands in the following text.
//! * `page` is always `0` for EPUB.
//! * `percent` is Moon+'s own percentage, computed from its pagination. It does not match the
//!   reader's percentage and is not used to place Moon+ at all — the app places itself from
//!   `chapter`+`offset` and only displays the percentage.
//!
//! All of that was measured against Moon+ Reader Pro on three books (a flat EPUB 3 navigation
//! document, a nested NCX and a flat NCX), moving through chapters and syncing after every move.

#[derive(Debug, Clone, Default)]
pub struct Chapter {
    pub title: String,
    /// Spine item the entry points into.
    pub spine: usize,
    /// Codepoints from the start of that spine item to the entry's anchor.
    pub offset: u32,
    /// Codepoints from the start of the book.
    pub absolute: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Index {
    /// Table-of-contents entries in Moon+'s order; the first one is chapter `1`.
    pub chapters: Vec<Chapter>,
    /// Codepoints before each spine item.
    pub before: Vec<u32>,
    pub total: u32,
}

impl Index {
    /// Whether the book has a table of contents to place positions against.
    pub fn is_usable(&self) -> bool {
        !self.chapters.is_empty() && self.total > 0
    }

    /// Moon+'s `(chapter, offset)` as an EPUB `(spine, codepoint offset)`.
    pub fn position(&self, chapter: usize, offset: u32) -> Option<(usize, u32)> {
        let start = match chapter {
            0 => 0,
            _ => self.chapters.get(chapter - 1)?.absolute,
        };

        self.locate(start.saturating_add(offset).min(self.total))
    }

    /// An EPUB `(spine, codepoint offset)` as Moon+'s `(chapter, offset)`.
    pub fn coordinates(&self, spine: usize, offset: u32) -> Option<(usize, u32)> {
        if self.chapters.is_empty() {
            return None;
        }

        let absolute = self.absolute(spine, offset);
        let mut chosen = None;
        for (index, chapter) in self.chapters.iter().enumerate() {
            if chapter.absolute <= absolute {
                chosen = Some((index, chapter));
            }
        }

        match chosen {
            Some((index, chapter)) => Some((index + 1, absolute - chapter.absolute)),
            None => Some((0, absolute)),
        }
    }

    /// Codepoints from the start of the book to `(spine, offset)`.
    pub fn absolute(&self, spine: usize, offset: u32) -> u32 {
        let start = self.before.get(spine).copied().unwrap_or(self.total);

        start.saturating_add(offset).min(self.total)
    }

    /// The `(spine, offset)` a book-level codepoint position falls into.
    pub fn locate(&self, absolute: u32) -> Option<(usize, u32)> {
        if self.before.is_empty() {
            return None;
        }

        let mut spine = 0;
        for (index, start) in self.before.iter().enumerate() {
            if *start > absolute {
                break;
            }
            spine = index;
        }

        Some((spine, absolute - self.before[spine]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Index {
        // Three spine items of 100, 200 and 100 codepoints, two TOC entries in the middle one.
        let chapters = vec![
            Chapter {
                title: "First".to_owned(),
                spine: 1,
                offset: 20,
                absolute: 120,
            },
            Chapter {
                title: "Second".to_owned(),
                spine: 1,
                offset: 150,
                absolute: 250,
            },
        ];

        Index {
            chapters,
            before: vec![0, 100, 300],
            total: 400,
        }
    }

    #[test]
    fn maps_a_chapter_offset_onto_the_spine() {
        let index = index();

        assert_eq!(index.position(1, 80), Some((1, 100)));
        assert_eq!(index.position(2, 25), Some((1, 175)));
        assert_eq!(index.position(1, 400), Some((2, 100)));
    }

    #[test]
    fn follows_an_offset_past_the_end_of_the_chapter() {
        let index = index();

        // Moon+ lets a position run past the entry it names instead of clamping it.
        assert_eq!(index.position(1, 500), Some((2, 100)));
    }

    #[test]
    fn maps_a_spine_offset_onto_its_chapter() {
        let index = index();

        assert_eq!(index.coordinates(1, 30), Some((1, 10)));
        assert_eq!(index.coordinates(1, 200), Some((2, 50)));
        assert_eq!(index.coordinates(2, 50), Some((2, 100)));
    }

    #[test]
    fn a_position_before_the_first_chapter_is_chapter_zero() {
        let index = index();

        assert_eq!(index.coordinates(0, 100), Some((0, 100)));
    }

    #[test]
    fn chapter_zero_counts_from_the_start_of_the_book() {
        let index = index();

        assert_eq!(index.position(0, 150), Some((1, 50)));
    }
}
