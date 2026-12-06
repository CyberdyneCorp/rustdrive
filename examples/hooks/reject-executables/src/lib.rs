//! A pre-commit hook that rejects executables: ELF, Windows PE (and DOS) and Mach-O files,
//! universal (fat) Mach-O included. It looks at the file's first bytes, not at its name or
//! MIME type, which the uploader chooses.

wit_bindgen::generate!({
    path: "../../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

use rustdrive::hooks::host;

/// The bytes the hook judges.
const HEAD_LEN: u64 = 8;

/// The leading bytes of each refused format.
const MAGICS: &[(&[u8], &str)] = &[
    (b"\x7fELF", "ELF"),
    (b"MZ", "Windows PE"),
    (b"\xfe\xed\xfa\xce", "Mach-O"),
    (b"\xfe\xed\xfa\xcf", "Mach-O"),
    (b"\xce\xfa\xed\xfe", "Mach-O"),
    (b"\xcf\xfa\xed\xfe", "Mach-O"),
];

/// The most architectures a universal Mach-O names. Java class files share its magic,
/// `CA FE BA BE`, but follow it with a version of 45 or more.
const MAX_FAT_ARCHS: u32 = 30;

struct RejectExecutables;

impl Guest for RejectExecutables {
    fn pre_commit(file: FileInfo) -> Verdict {
        let head = match read_prefix(HEAD_LEN) {
            Ok(head) => head,
            // A file the hook cannot judge is refused, like a hook that fails.
            Err(error) => return Verdict::Reject(format!("the upload could not be read: {error}")),
        };
        match executable_format(&head) {
            Some(format) => {
                host::log(2, &format!("{}: {format} executable", file.path));
                Verdict::Reject(format!("{format} executables are not allowed"))
            }
            None => Verdict::Accept,
        }
    }

    fn post_commit(_file: FileInfo) -> Result<(), String> {
        Ok(())
    }
}

/// The first `len` bytes of the file, fewer only when it is shorter: the host may answer
/// fewer bytes than asked, so the hook reads on until a call returns nothing.
fn read_prefix(len: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < len {
        let chunk = host::read_chunk(bytes.len() as u64, (len - bytes.len() as u64) as u32)?;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn executable_format(head: &[u8]) -> Option<&'static str> {
    if is_fat_mach_o(head) {
        return Some("Mach-O");
    }
    MAGICS
        .iter()
        .find(|(magic, _)| head.starts_with(magic))
        .map(|(_, format)| *format)
}

/// A universal Mach-O: its magic, then a small architecture count in the same byte order.
fn is_fat_mach_o(head: &[u8]) -> bool {
    let count = match head {
        [0xca, 0xfe, 0xba, 0xbe | 0xbf, a, b, c, d, ..] => u32::from_be_bytes([*a, *b, *c, *d]),
        [0xbe | 0xbf, 0xba, 0xfe, 0xca, a, b, c, d, ..] => u32::from_le_bytes([*a, *b, *c, *d]),
        _ => return false,
    };
    (1..=MAX_FAT_ARCHS).contains(&count)
}

export!(RejectExecutables);
