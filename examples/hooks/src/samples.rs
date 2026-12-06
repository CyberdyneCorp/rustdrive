//! Sample files for the examples, built in code so each test shows what its input holds.

/// The start of a 64-bit little-endian ELF executable.
pub fn elf() -> Vec<u8> {
    let mut bytes = b"\x7fELF\x02\x01\x01\x00".to_vec();
    bytes.resize(64, 0);
    bytes
}

/// The start of a Windows PE executable: the DOS header pointing at the `PE` signature.
pub fn pe() -> Vec<u8> {
    let mut bytes = vec![0u8; 0x80];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
    bytes
}

/// The start of a universal (fat) Mach-O, as `/bin/ls` on macOS begins: the magic, then two
/// architectures.
pub fn mach_o_fat() -> Vec<u8> {
    let mut bytes = b"\xca\xfe\xba\xbe".to_vec();
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.resize(64, 0);
    bytes
}

/// The start of a Java class file: the fat Mach-O magic followed by a class version (52).
pub fn java_class() -> Vec<u8> {
    let mut bytes = b"\xca\xfe\xba\xbe".to_vec();
    bytes.extend_from_slice(&[0, 0, 0, 52]);
    bytes.resize(64, 0);
    bytes
}

/// The start of a 64-bit Mach-O executable.
pub fn mach_o() -> Vec<u8> {
    let mut bytes = b"\xcf\xfa\xed\xfe".to_vec();
    bytes.resize(32, 0);
    bytes
}

/// A PNG signature and header chunk: not an executable, and no EXIF data.
pub fn png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
    bytes.extend_from_slice(&[0x90, 0x77, 0x53, 0xde]);
    bytes
}

/// The EXIF fields [`jpeg_with_exif`] writes.
pub const EXIF_MAKE: &str = "RustDrive";
pub const EXIF_MODEL: &str = "Harness One";
pub const EXIF_TAKEN: &str = "2026:12:06 10:30:00";

/// A JPEG whose APP1 segment holds a little-endian TIFF structure with `Make`, `Model`,
/// `Orientation` and, in the EXIF IFD, `DateTimeOriginal`; `padding` bytes of image data
/// follow, to make the file larger than what the hook reads.
pub fn jpeg_with_exif(padding: usize) -> Vec<u8> {
    let tiff = exif_tiff();
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1];
    let segment_len = u16::try_from(2 + 6 + tiff.len()).expect("small segment");
    bytes.extend_from_slice(&segment_len.to_be_bytes());
    bytes.extend_from_slice(b"Exif\0\0");
    bytes.extend_from_slice(&tiff);
    // A comment segment stands in for the image data.
    let mut rest = padding;
    while rest > 0 {
        let chunk = rest.min(60_000);
        bytes.extend_from_slice(&[0xff, 0xfe]);
        bytes.extend_from_slice(&u16::try_from(chunk + 2).unwrap().to_be_bytes());
        bytes.resize(bytes.len() + chunk, b'x');
        rest -= chunk;
    }
    bytes.extend_from_slice(&[0xff, 0xd9]);
    bytes
}

const ASCII: u16 = 2;
const SHORT: u16 = 3;
const LONG: u16 = 4;

/// One IFD entry: tag, type, count and the value's bytes.
struct Entry(u16, u16, u32, Vec<u8>);

fn ascii(tag: u16, text: &str) -> Entry {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    Entry(tag, ASCII, bytes.len() as u32, bytes)
}

/// The TIFF structure: header, then the EXIF IFD, then IFD0 pointing at it.
fn exif_tiff() -> Vec<u8> {
    let exif_at = 8;
    let exif = ifd(&[ascii(0x9003, EXIF_TAKEN)], exif_at);
    let ifd0_at = exif_at + exif.len();
    let ifd0 = ifd(
        &[
            ascii(0x010f, EXIF_MAKE),
            ascii(0x0110, EXIF_MODEL),
            Entry(0x0112, SHORT, 1, 1u16.to_le_bytes().to_vec()),
            Entry(0x8769, LONG, 1, (exif_at as u32).to_le_bytes().to_vec()),
        ],
        ifd0_at,
    );
    let mut tiff = b"II\x2a\x00".to_vec();
    tiff.extend_from_slice(&(ifd0_at as u32).to_le_bytes());
    tiff.extend_from_slice(&exif);
    tiff.extend_from_slice(&ifd0);
    tiff
}

/// An IFD at offset `at` (entries sorted by tag), with its out-of-line values after it.
fn ifd(entries: &[Entry], at: usize) -> Vec<u8> {
    let data_at = at + 2 + 12 * entries.len() + 4;
    let mut table = (entries.len() as u16).to_le_bytes().to_vec();
    let mut data = Vec::new();
    for Entry(tag, kind, count, value) in entries {
        table.extend_from_slice(&tag.to_le_bytes());
        table.extend_from_slice(&kind.to_le_bytes());
        table.extend_from_slice(&count.to_le_bytes());
        if value.len() <= 4 {
            let mut inline = value.clone();
            inline.resize(4, 0);
            table.extend_from_slice(&inline);
        } else {
            table.extend_from_slice(&((data_at + data.len()) as u32).to_le_bytes());
            data.extend_from_slice(value);
            if data.len() % 2 == 1 {
                data.push(0);
            }
        }
    }
    table.extend_from_slice(&0u32.to_le_bytes());
    table.extend_from_slice(&data);
    table
}

/// A one-page PDF showing `text` in Helvetica, with a correct cross-reference table.
pub fn pdf(text: &str) -> Vec<u8> {
    pdf_with_padding(text, 0)
}

/// [`pdf`] with a comment of `padding` bytes after the header, to make the file larger.
pub fn pdf_with_padding(text: &str, padding: usize) -> Vec<u8> {
    let mut objects = pdf_objects(text);
    objects.push((3, PAGE.as_bytes().to_vec()));
    build_pdf(objects, padding)
}

/// [`pdf`] with its page object inside a compressed object stream (`/Type /ObjStm`) whose
/// content, padded with spaces, inflates to `inflated` bytes. A reader decodes object
/// streams while it loads the document: past its decompression limit it drops the stream,
/// and with it the page, so the text is found only when `inflated` is within the limit.
pub fn pdf_with_page_in_object_stream(text: &str, inflated: usize) -> Vec<u8> {
    use std::io::Write;

    let header = "3 0 ";
    let mut plain = format!("{header}{PAGE}").into_bytes();
    plain.resize(inflated.max(plain.len()), b' ');
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&plain).expect("in-memory write");
    let compressed = encoder.finish().expect("in-memory write");
    let mut stream = format!(
        "<< /Type /ObjStm /N 1 /First {} /Filter /FlateDecode /Length {} >>\nstream\n",
        header.len(),
        compressed.len()
    )
    .into_bytes();
    stream.extend_from_slice(&compressed);
    stream.extend_from_slice(b"\nendstream");
    let mut objects = pdf_objects(text);
    objects.push((6, stream));
    build_pdf(objects, 0)
}

/// The page object of [`pdf`], number 3.
const PAGE: &str = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
                    /Resources << /Font << /F1 5 0 R >> >> >>";

/// The objects of [`pdf`] but its page: catalog, page tree, content stream and font.
fn pdf_objects(text: &str) -> Vec<(u32, Vec<u8>)> {
    let content = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
    let stream = format!(
        "<< /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    );
    vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (4, stream.into_bytes()),
        (
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ),
    ]
}

/// A PDF of `objects` (by number; a number left out is a free entry) after a comment of
/// `padding` bytes, with a correct cross-reference table.
fn build_pdf(mut objects: Vec<(u32, Vec<u8>)>, padding: usize) -> Vec<u8> {
    objects.sort_by_key(|(number, _)| *number);
    let mut out = b"%PDF-1.4\n".to_vec();
    if padding > 0 {
        out.push(b'%');
        out.resize(out.len() + padding, b'x');
        out.push(b'\n');
    }
    let size = objects.last().map_or(0, |(number, _)| number + 1);
    let mut offsets = vec![None; size as usize];
    for (number, object) in &objects {
        offsets[*number as usize] = Some(out.len());
        out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    for offset in offsets {
        let entry = match offset {
            Some(offset) => format!("{offset:010} 00000 n \n"),
            None => "0000000000 65535 f \n".to_string(),
        };
        out.extend_from_slice(entry.as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n")
            .as_bytes(),
    );
    out
}
