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
    let content = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    if padding > 0 {
        out.push(b'%');
        out.resize(out.len() + padding, b'x');
        out.push(b'\n');
    }
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref_at = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}
