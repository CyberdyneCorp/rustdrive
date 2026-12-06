//! A pre-commit hook that rejects executables: ELF, Windows PE (and DOS) and Mach-O files.
//! It looks at the file's first bytes, not at its name or MIME type, which the uploader
//! chooses.

wit_bindgen::generate!({
    path: "../../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

use rustdrive::hooks::host;

/// The leading bytes of each refused format.
const MAGICS: &[(&[u8], &str)] = &[
    (b"\x7fELF", "ELF"),
    (b"MZ", "Windows PE"),
    (b"\xfe\xed\xfa\xce", "Mach-O"),
    (b"\xfe\xed\xfa\xcf", "Mach-O"),
    (b"\xce\xfa\xed\xfe", "Mach-O"),
    (b"\xcf\xfa\xed\xfe", "Mach-O"),
];

struct RejectExecutables;

impl Guest for RejectExecutables {
    fn pre_commit(file: FileInfo) -> Verdict {
        let head = match host::read_chunk(0, 8) {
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

fn executable_format(head: &[u8]) -> Option<&'static str> {
    MAGICS
        .iter()
        .find(|(magic, _)| head.starts_with(magic))
        .map(|(_, format)| *format)
}

export!(RejectExecutables);
