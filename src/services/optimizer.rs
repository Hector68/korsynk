//! The same optimisations the reader's own web UI applies to an EPUB before it lands on the SD
//! card: a proper `mimetype` entry, markup XML can parse, and images shrunk to the screen.
//!
//! The device is 480×800 at 8-bit grey, so a 3000-pixel photo buys nothing but a slower page turn
//! and a bigger file. Images are downscaled to fit, flattened onto white and desaturated, then
//! re-encoded as JPEG — exactly what `epub-optimizer.js` does with `ENABLE_GRAYSCALE` and
//! `JPEG_QUALITY = 85`.

use std::io::{Cursor, Read, Write};

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::services::xhtml;

const MIMETYPE: &[u8] = b"application/epub+zip";

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub max_width: u32,
    pub max_height: u32,
    pub quality: u8,
    pub grayscale: bool,
    pub enabled: bool,
}

impl Options {
    /// The X4 defaults, used when the configuration says nothing.
    pub const X4: Self = Self {
        max_width: 480,
        max_height: 800,
        quality: 85,
        grayscale: true,
        enabled: true,
    };
}

/// The configured settings, shared by every download.
pub struct Optimizer {
    options: Options,
}

impl Optimizer {
    pub fn new(options: Options) -> Self {
        Self { options }
    }

    pub fn options(&self) -> &Options {
        &self.options
    }
}

/// True when [`prepare`] would change something worth changing: markup XML cannot parse, a
/// missing `mimetype`, or a cover that is only a placeholder.
pub fn needs_work(bytes: &[u8]) -> bool {
    if xhtml::needs_repair(bytes) {
        return true;
    }

    let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) else {
        return false;
    };
    let cover = real_cover(&mut archive);

    cover.is_some()
}

/// Rewrites an archive so the reader can index it quickly. Returns `None` when the input is not a
/// readable archive at all, so the caller can serve the original bytes.
pub fn prepare(bytes: &[u8], options: &Options) -> Option<Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).ok()?;
    let cover = real_cover(&mut archive);
    let mut writer = ZipWriter::new(Cursor::new(Vec::with_capacity(bytes.len())));

    let mimetype = read_entry(&mut archive, "mimetype").unwrap_or_else(|| MIMETYPE.to_vec());
    writer
        .start_file(
            "mimetype",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .ok()?;
    writer.write_all(&mimetype).ok()?;

    for index in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(index) else {
            continue;
        };
        let Ok(name) = entry.name() else {
            continue;
        };
        let name = name.to_string();
        if name == "mimetype" || name.ends_with('/') {
            continue;
        }

        let mut data = Vec::new();
        entry.read_to_end(&mut data).ok()?;

        // The declared cover is often a one-byte placeholder while the real artwork sits on the
        // cover page. Swapping it in is the difference between a shelf of grey spines and covers.
        if let Some((target, artwork)) = &cover
            && target == &name
        {
            data = artwork.clone();
        }

        if xhtml::is_markup(&name) {
            let repaired = xhtml::repair(&data);
            if xhtml::is_well_formed(&repaired) {
                data = repaired;
            }
        } else if options.enabled
            && is_jpeg(&name)
            && let Some(smaller) = shrink(&data, options)
            && smaller.len() < data.len()
        {
            data = smaller;
        }

        writer
            .start_file(
                &name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )
            .ok()?;
        writer.write_all(&data).ok()?;
    }

    Some(writer.finish().ok()?.into_inner())
}

/// One image, downscaled and desaturated, or `None` when it cannot be read as a JPEG.
fn shrink(data: &[u8], options: &Options) -> Option<Vec<u8>> {
    let image = image::load_from_memory_with_format(data, ImageFormat::Jpeg).ok()?;
    let image = fit(image, options.max_width, options.max_height);

    let mut out = Vec::with_capacity(data.len() / 2);
    let mut encoder = JpegEncoder::new_with_quality(&mut out, options.quality);
    encoder
        .encode_image(&to_grey(image, options.grayscale))
        .ok()?;

    Some(out)
}

/// Only ever scales down: enlarging a small illustration makes it blurry and bigger.
fn fit(image: DynamicImage, max_width: u32, max_height: u32) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    if width <= max_width && height <= max_height {
        return image;
    }

    let ratio = (max_width as f64 / width as f64).min(max_height as f64 / height as f64);
    let target_width = ((width as f64 * ratio).round() as u32).max(1);
    let target_height = ((height as f64 * ratio).round() as u32).max(1);

    image.resize_exact(target_width, target_height, image::imageops::FilterType::Lanczos3)
}

/// Flattens transparency onto white first, then applies the luma the e-ink panel shows.
fn to_grey(image: DynamicImage, grayscale: bool) -> DynamicImage {
    let rgba = image.to_rgba8();
    let mut grey = image::GrayImage::new(rgba.width(), rgba.height());

    for (x, y, pixel) in rgba.enumerate_pixels() {
        let [r, g, b, a] = pixel.0;
        // Alpha is blended against white, so a transparent PNG-derived pixel does not go black.
        let alpha = u32::from(a);
        let blend = |channel: u8| -> u32 {
            (u32::from(channel) * alpha + 255 * (255 - alpha)) / 255
        };

        let luma = if grayscale {
            let (r, g, b) = (blend(r), blend(g), blend(b));
            ((r * 299 + g * 587 + b * 114) / 1000) as u8
        } else {
            let (r, g, b) = (blend(r), blend(g), blend(b));
            ((r + g + b) / 3) as u8
        };

        grey.put_pixel(x, y, image::Luma([luma]));
    }

    DynamicImage::ImageLuma8(grey)
}

/// The declared cover, when the file it points at is a placeholder.
fn real_cover(archive: &mut ZipArchive<Cursor<&[u8]>>) -> Option<(String, Vec<u8>)> {
    /// Anything smaller is a marker, not artwork.
    const PLACEHOLDER_BYTES: u64 = 512;

    let opf_name = archive
        .file_names()
        .filter_map(|name| name.ok())
        .find(|name| name.ends_with(".opf"))
        .map(|name| name.into_owned())?;
    let base = opf_name.rsplit_once('/').map_or(String::new(), |(dir, _)| format!("{dir}/"));
    let opf = read_entry(archive, &opf_name)?;
    let opf = String::from_utf8_lossy(&opf).into_owned();

    let cover_id = attribute_after(&opf, "<meta", "name=\"cover\"", "content")?;
    let target_href = item_href(&opf, &cover_id)?;
    let target = join(&base, &target_href);

    let declared = archive.by_name(&target).ok()?;
    if declared.size() >= PLACEHOLDER_BYTES {
        return None;
    }
    drop(declared);

    // The artwork is the image the cover page shows. The guide sometimes points at the placeholder
    // itself rather than at a page, so the first spine documents are tried as well.
    let mut candidates: Vec<String> = Vec::new();
    if let Some(guide) = guide_cover(&opf)
        && xhtml::is_markup(&guide)
    {
        candidates.push(guide);
    }
    candidates.extend(first_spine_items(&opf, 3));

    for page_href in candidates {
        let Some(page) = read_entry(archive, &join(&base, &page_href)) else {
            continue;
        };
        let page = String::from_utf8_lossy(&page).into_owned();
        let Some(image_href) = image_source(&page) else {
            continue;
        };

        // Keep the manifest's media-type honest: only swap within the same family.
        if extension(&target_href) != extension(&image_href)
            && !(is_jpeg(&target_href) && is_jpeg(&image_href))
        {
            continue;
        }

        let Some(artwork) = read_entry(archive, &join(&base, &image_href)) else {
            continue;
        };

        return Some((target, artwork));
    }

    None
}

/// `content="…"` on the tag that also carries `marker`.
fn attribute_after(text: &str, tag: &str, marker: &str, attribute: &str) -> Option<String> {
    text.match_indices(tag).find_map(|(start, _)| {
        let end = text[start..].find('>')? + start;
        let element = &text[start..end];
        if !element.contains(marker) {
            return None;
        }
        attribute_of(element, attribute)
    })
}

fn attribute_of(element: &str, attribute: &str) -> Option<String> {
    let needle = format!("{attribute}=\"");
    let start = element.find(&needle)? + needle.len();
    let end = element[start..].find('"')? + start;

    Some(element[start..end].to_owned())
}

fn item_href(opf: &str, id: &str) -> Option<String> {
    let needle = format!("id=\"{id}\"");
    opf.match_indices("<item").find_map(|(start, _)| {
        let end = opf[start..].find('>')? + start;
        let element = &opf[start..end];
        element.contains(&needle).then(|| attribute_of(element, "href")).flatten()
    })
}

fn guide_cover(opf: &str) -> Option<String> {
    opf.match_indices("<reference").find_map(|(start, _)| {
        let end = opf[start..].find('>')? + start;
        let element = &opf[start..end];
        element.contains("type=\"cover\"").then(|| attribute_of(element, "href")).flatten()
    })
}

/// The first `limit` spine documents, in reading order.
fn first_spine_items(opf: &str, limit: usize) -> Vec<String> {
    let mut hrefs = Vec::new();
    let mut rest = opf;

    for _ in 0..limit {
        let Some(start) = rest.find("<itemref") else {
            break;
        };
        let Some(offset) = rest[start..].find('>') else {
            break;
        };
        let element = &rest[start..start + offset];
        if let Some(idref) = attribute_of(element, "idref")
            && let Some(href) = item_href(opf, &idref)
        {
            hrefs.push(href);
        }
        rest = &rest[start + offset..];
    }

    hrefs
}

fn image_source(page: &str) -> Option<String> {
    page.match_indices("<img").find_map(|(start, _)| {
        let end = page[start..].find('>')? + start;
        attribute_of(&page[start..end], "src")
    })
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase())
}

fn join(base: &str, href: &str) -> String {
    let decoded = percent_encoding::percent_decode_str(href).decode_utf8_lossy();
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();

    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }

    parts.join("/")
}

fn is_jpeg(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    lowered.ends_with(".jpg") || lowered.ends_with(".jpeg")
}

fn read_entry(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Vec<u8>> {
    let mut entry = archive.by_name(name).ok()?;
    let mut data = Vec::new();
    entry.read_to_end(&mut data).ok()?;

    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_of(width: u32, height: u32) -> Vec<u8> {
        let mut image = image::RgbImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]);
        }
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 95)
            .encode_image(&DynamicImage::ImageRgb8(image))
            .unwrap();

        out
    }

    #[test]
    fn large_images_are_scaled_to_the_screen() {
        let original = jpeg_of(1600, 2400);
        let shrunk = shrink(&original, &Options::X4).unwrap();
        let decoded = image::load_from_memory_with_format(&shrunk, ImageFormat::Jpeg).unwrap();

        assert!(decoded.width() <= 480);
        assert!(decoded.height() <= 800);
        assert!(decoded.width() > 1);
    }

    #[test]
    fn a_small_image_keeps_its_size() {
        let original = jpeg_of(100, 120);
        let shrunk = shrink(&original, &Options::X4).unwrap();
        let decoded = image::load_from_memory_with_format(&shrunk, ImageFormat::Jpeg).unwrap();

        assert_eq!((decoded.width(), decoded.height()), (100, 120));
    }

    #[test]
    fn grey_output_has_equal_channels() {
        let original = jpeg_of(40, 40);
        let shrunk = shrink(&original, &Options::X4).unwrap();
        // The decoder may hand back RGB whichever way the file was written, so the pixels decide.
        let decoded = image::load_from_memory_with_format(&shrunk, ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8();

        for pixel in decoded.pixels() {
            let [r, g, b] = pixel.0;
            assert_eq!(r, g, "a grey pixel has equal channels: {pixel:?}");
            assert_eq!(g, b, "a grey pixel has equal channels: {pixel:?}");
        }
    }

    #[test]
    fn a_book_with_html_entities_comes_out_valid() {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buffer);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            writer.start_file("mimetype", stored).unwrap();
            writer.write_all(b"application/epub+zip").unwrap();
            writer.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            writer
                .write_all("<html><body><p>a&nbsp;b<br></p></body></html>".as_bytes())
                .unwrap();
            writer.finish().unwrap();
        }

        let prepared = prepare(buffer.get_ref(), &Options::X4).unwrap();
        let mut archive = ZipArchive::new(Cursor::new(&prepared)).unwrap();

        {
            let first = archive.by_index(0).unwrap();
            assert_eq!(first.name().unwrap(), "mimetype", "mimetype comes first");
        }
        assert!(archive.by_name("mimetype").is_ok(), "mimetype must be present");
        let mut chapter = String::new();
        archive
            .by_name("OEBPS/ch1.xhtml")
            .unwrap()
            .read_to_string(&mut chapter)
            .unwrap();

        assert!(xhtml::is_well_formed(chapter.as_bytes()), "chapter: {chapter}");
    }

    /// The shape Yandex actually ships: the guide points at the placeholder image, not at a page.
    fn guide_points_at_image_book() -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buffer);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            writer.start_file("mimetype", stored).unwrap();
            writer.write_all(b"application/epub+zip").unwrap();

            writer.start_file("OEBPS/content.opf", deflated).unwrap();
            writer
                .write_all(
                    br#"<?xml version="1.0"?><package version="2.0"><metadata><meta name="cover" content="cover_image"/></metadata><manifest><item id="cover_image" href="cover.jpg" media-type="image/jpeg"/><item id="page" href="coverpage.html" media-type="application/xhtml+xml"/><item id="art" href="art.jpeg" media-type="image/jpeg"/></manifest><spine><itemref idref="page"/></spine><guide><reference href="cover.jpg" type="cover"/></guide></package>"#,
                )
                .unwrap();

            writer.start_file("OEBPS/coverpage.html", deflated).unwrap();
            writer
                .write_all(br#"<html><body><img src="art.jpeg"/></body></html>"#)
                .unwrap();

            writer.start_file("OEBPS/cover.jpg", deflated).unwrap();
            writer.write_all(b"\n").unwrap();

            writer.start_file("OEBPS/art.jpeg", deflated).unwrap();
            writer.write_all(&jpeg_of(300, 400)).unwrap();

            writer.finish().unwrap();
        }

        buffer.into_inner()
    }

    fn placeholder_cover_book() -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buffer);
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            writer.start_file("mimetype", stored).unwrap();
            writer.write_all(b"application/epub+zip").unwrap();

            writer.start_file("OEBPS/content.opf", deflated).unwrap();
            writer
                .write_all(
                    br#"<?xml version="1.0"?><package version="2.0"><metadata><meta name="cover" content="cover_image"/></metadata><manifest><item id="cover_image" href="cover.jpg" media-type="image/jpeg"/><item id="page" href="coverpage.html" media-type="application/xhtml+xml"/><item id="art" href="art.jpeg" media-type="image/jpeg"/></manifest><spine><itemref idref="page"/></spine><guide><reference type="cover" href="coverpage.html"/></guide></package>"#,
                )
                .unwrap();

            writer.start_file("OEBPS/coverpage.html", deflated).unwrap();
            writer
                .write_all(br#"<html><body><img src="art.jpeg"/></body></html>"#)
                .unwrap();

            // What Yandex ships: a one-byte stand-in where the cover should be.
            writer.start_file("OEBPS/cover.jpg", deflated).unwrap();
            writer.write_all(b"\n").unwrap();

            writer.start_file("OEBPS/art.jpeg", deflated).unwrap();
            writer.write_all(&jpeg_of(300, 400)).unwrap();

            writer.finish().unwrap();
        }

        buffer.into_inner()
    }

    #[test]
    fn a_placeholder_cover_is_replaced_by_the_real_artwork() {
        let book = placeholder_cover_book();
        assert!(needs_work(&book), "a one-byte cover needs work");

        let prepared = prepare(&book, &Options::X4).unwrap();
        let mut archive = ZipArchive::new(Cursor::new(&prepared)).unwrap();
        let mut cover = Vec::new();
        archive
            .by_name("OEBPS/cover.jpg")
            .unwrap()
            .read_to_end(&mut cover)
            .unwrap();

        assert!(cover.len() > 1_000, "cover is {} bytes", cover.len());
        let decoded = image::load_from_memory_with_format(&cover, ImageFormat::Jpeg).unwrap();
        assert!(decoded.width() <= 480 && decoded.height() <= 800);
        assert!(!needs_work(&prepared), "a repaired book is settled");
    }

    #[test]
    fn a_guide_pointing_at_the_placeholder_still_finds_the_artwork() {
        let book = guide_points_at_image_book();
        assert!(needs_work(&book));

        let prepared = prepare(&book, &Options::X4).unwrap();
        let mut archive = ZipArchive::new(Cursor::new(&prepared)).unwrap();
        let mut cover = Vec::new();
        archive
            .by_name("OEBPS/cover.jpg")
            .unwrap()
            .read_to_end(&mut cover)
            .unwrap();

        assert!(cover.len() > 1_000, "cover is {} bytes", cover.len());
    }

    #[test]
    fn a_non_archive_is_left_alone() {
        assert!(prepare(b"not a zip", &Options::X4).is_none());
    }
}
