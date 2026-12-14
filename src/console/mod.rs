//! `library:index` and `library:inspect`.

use laravel::console::{Console, command};
use laravel::prelude::*;

use crate::services::library::Library;

/// Rebuild the book index from the EPUBs in the books directory.
#[command("library:index")]
pub async fn index_books(library: Inject<Library>, console: &mut Console) -> laravel::Result<()> {
    let report = library.index()?;

    console.info(format!(
        "Indexed {} book(s) from {}",
        report.indexed,
        library.books_dir().display()
    ));

    for failure in report.failed {
        console.info(format!("  skipped {failure}"));
    }

    Ok(())
}

/// Show how a chapter maps between character offsets and KOReader XPaths.
#[command("library:inspect")]
pub async fn inspect_book(
    /// Part of the book's filename.
    book: String,
    /// Spine index to inspect.
    #[arg(long, default_value = "0")]
    spine: usize,
    /// How many text runs to show.
    #[arg(long, default_value = "5")]
    limit: usize,
    library: Inject<Library>,
    console: &mut Console,
) -> laravel::Result<()> {
    let needle = book.to_lowercase();
    let Some(book) = library
        .books()?
        .into_iter()
        .find(|candidate| candidate.filename.to_lowercase().contains(&needle))
    else {
        console.info(format!("No indexed book matches `{book}`."));

        return Ok(());
    };

    let chapter = library.chapter(&book, spine)?;
    console.info(format!(
        "{} — spine {spine} of {}, {} run(s), {} visible character(s)",
        book.filename,
        book.spine.len(),
        chapter.runs.len(),
        chapter.total
    ));
    console.info(format!(
        "percentage before this chapter: {:.2}%",
        book.progress_before(spine) * 100.0
    ));

    for run in chapter
        .runs
        .iter()
        .filter(|run| !run.whitespace_only)
        .take(limit)
    {
        let Some(xpath) = chapter.xpath_for(spine, run.start) else {
            continue;
        };
        let round_trip =
            crate::services::text::parse_xpath(&xpath).map(|locator| chapter.offset_for(&locator));

        console.info(format!(
            "  offset {:>6} -> {xpath} -> {:?}",
            run.start, round_trip
        ));
    }

    Ok(())
}

/// Show how a position maps between Moon+'s `.po` coordinates and the book.
#[command("library:moon")]
pub async fn inspect_moon_position(
    /// Part of the book's filename.
    book: String,
    /// Moon+ chapter (1-based table-of-contents entry, `0` for before the first one).
    #[arg(long)]
    chapter: Option<usize>,
    /// Moon+ offset inside that chapter, in characters.
    #[arg(long, default_value = "0")]
    offset: u32,
    library: Inject<Library>,
    console: &mut Console,
) -> laravel::Result<()> {
    let needle = book.to_lowercase();
    let Some(book) = library
        .books()?
        .into_iter()
        .find(|candidate| candidate.filename.to_lowercase().contains(&needle))
    else {
        console.info(format!("No indexed book matches `{book}`."));

        return Ok(());
    };

    let index = library.moon_index(&book)?;
    console.info(format!(
        "{} — {} spine item(s), {} character(s), {} table-of-contents entry/entries",
        book.filename,
        book.spine.len(),
        index.total,
        index.chapters.len()
    ));

    for (number, entry) in index.chapters.iter().enumerate() {
        console.info(format!(
            "  {:>3} {:>8} chars  spine {:>2} +{:<7} {:.2}%  {}",
            number + 1,
            entry.absolute,
            entry.spine,
            entry.offset,
            f64::from(entry.absolute) / f64::from(index.total.max(1)) * 100.0,
            entry.title
        ));
    }

    if let Some(chapter) = chapter {
        match index.position(chapter, offset) {
            Some((spine, char_offset)) => {
                let xpath = library
                    .chapter(&book, spine)?
                    .xpath_for(spine, char_offset)
                    .unwrap_or_default();
                console.info(format!(
                    "Moon+ {chapter}@{offset} -> spine {spine} offset {char_offset} -> {xpath}"
                ));
            }
            None => console.info(format!("Moon+ chapter {chapter} is outside the book.")),
        }
    }

    Ok(())
}
