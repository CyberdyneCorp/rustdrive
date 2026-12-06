//! Each example hook, built by `scripts/build_hooks.sh`, run on sample files (task 4.6). The
//! tests skip when the components were not built and `RUSTDRIVE_HOOK_FIXTURES` is unset;
//! with it set (as in `.github/workflows/hooks.yml`), a missing component fails.

use rustdrive_hook_examples::{
    ALLOWED_IMPORTS, Harness, MAX_DOC_BYTES, Upload, Verdict, built_component, samples,
};
use wasmtime::component::Component;

/// The harness and the component `name`, or `None` (skip) when it was not built.
fn load(name: &str) -> Option<(Harness, Component)> {
    let Some(wasm) = built_component(name).expect("the built component") else {
        eprintln!("skipping: {name}.wasm is not built (run scripts/build_hooks.sh)");
        return None;
    };
    let harness = Harness::new().expect("the harness");
    let component = harness.load(&wasm).expect("a valid hook component");
    Some((harness, component))
}

fn reason(verdict: Verdict) -> String {
    match verdict {
        Verdict::Reject(reason) => reason,
        Verdict::Accept => panic!("expected a rejection"),
    }
}

#[test]
fn every_example_imports_only_the_host_and_the_wasi_subset() {
    // `Harness::load` refuses an import outside `ALLOWED_IMPORTS` (no filesystem, sockets
    // or HTTP), so loading each example is the check.
    for name in ["reject-executables", "exif-extractor", "pdf-text"] {
        load(name);
    }
    assert!(
        ALLOWED_IMPORTS
            .iter()
            .all(|prefix| !prefix.contains("filesystem"))
    );
}

#[test]
fn reject_executables_rejects_elf_pe_and_mach_o() {
    let Some((harness, hook)) = load("reject-executables") else {
        return;
    };
    let cases = [
        ("tool", samples::elf(), "ELF executables are not allowed"),
        (
            "setup.exe",
            samples::pe(),
            "Windows PE executables are not allowed",
        ),
        (
            "app",
            samples::mach_o(),
            "Mach-O executables are not allowed",
        ),
    ];
    for (name, content, expected) in cases {
        // The MIME type the uploader claims does not matter.
        let upload = Upload::new(name, "text/plain", content);
        let (verdict, report) = harness.pre_commit(&hook, &upload).unwrap();
        assert_eq!(reason(verdict), expected, "{name}");
        assert_eq!(report.bytes_read, 8, "only the leading bytes are read");
        assert!(
            report
                .logs
                .iter()
                .any(|(_, msg)| msg.starts_with(&format!("/{name}:")))
        );
        assert!(report.metadata.is_none());
    }
}

#[test]
fn reject_executables_accepts_other_files() {
    let Some((harness, hook)) = load("reject-executables") else {
        return;
    };
    for (name, content) in [
        ("photo.png", samples::png()),
        ("notes.txt", b"notes: MZ only counts at the start".to_vec()),
        ("empty", Vec::new()),
    ] {
        let upload = Upload::new(name, "application/octet-stream", content);
        let (verdict, _) = harness.pre_commit(&hook, &upload).unwrap();
        assert!(matches!(verdict, Verdict::Accept), "{name}");
    }
    let upload = Upload::new("tool", "application/octet-stream", samples::elf());
    let (outcome, report) = harness.post_commit(&hook, &upload).unwrap();
    assert_eq!(outcome, Ok(()));
    assert_eq!(report.bytes_read, 0);
}

#[test]
fn exif_extractor_stores_the_fields_of_a_jpeg() {
    let Some((harness, hook)) = load("exif-extractor") else {
        return;
    };
    // A 1 MiB photo: the hook reads only the start of it.
    let upload = Upload::new("photo.jpg", "image/jpeg", samples::jpeg_with_exif(1 << 20));
    let (verdict, _) = harness.pre_commit(&hook, &upload).unwrap();
    assert!(matches!(verdict, Verdict::Accept));

    let (outcome, report) = harness.post_commit(&hook, &upload).unwrap();
    assert_eq!(outcome, Ok(()));
    let doc = report.metadata.expect("a metadata document");
    assert_eq!(doc["Make"], samples::EXIF_MAKE);
    assert_eq!(doc["Model"], samples::EXIF_MODEL);
    assert_eq!(doc["DateTimeOriginal"], samples::EXIF_TAKEN);
    assert_eq!(doc["Orientation"], "row 0 at top and column 0 at left");
    assert!(
        report.bytes_read <= 256 * 1024,
        "read {}",
        report.bytes_read
    );
    assert!(report.fuel_used > 0);
}

#[test]
fn exif_extractor_writes_nothing_for_a_file_without_exif() {
    let Some((harness, hook)) = load("exif-extractor") else {
        return;
    };
    for content in [samples::png(), b"plain text".to_vec(), Vec::new()] {
        let upload = Upload::new("file", "image/png", content);
        let (outcome, report) = harness.post_commit(&hook, &upload).unwrap();
        assert_eq!(outcome, Ok(()));
        assert!(report.metadata.is_none());
    }
}

#[test]
fn pdf_text_stores_the_text_of_a_pdf() {
    let Some((harness, hook)) = load("pdf-text") else {
        return;
    };
    let upload = Upload::new(
        "report.pdf",
        "application/pdf",
        samples::pdf("Hello from RustDrive"),
    );
    let (outcome, report) = harness.post_commit(&hook, &upload).unwrap();
    assert_eq!(outcome, Ok(()));
    let doc = report.metadata.expect("a metadata document");
    assert_eq!(doc["pages"], 1);
    assert_eq!(doc["truncated"], false);
    assert!(
        doc["text"]
            .as_str()
            .unwrap()
            .contains("Hello from RustDrive"),
        "{doc}"
    );
}

#[test]
fn pdf_text_reads_a_large_file_in_several_chunks() {
    let Some((harness, hook)) = load("pdf-text") else {
        return;
    };
    // 2 MiB: more than one chunk of the hook and of the host.
    let content = samples::pdf_with_padding("Page after the padding", 2 << 20);
    let size = content.len() as u64;
    let upload = Upload::new("big.pdf", "application/pdf", content);
    let (outcome, report) = harness.post_commit(&hook, &upload).unwrap();
    assert_eq!(outcome, Ok(()));
    assert_eq!(report.bytes_read, size);
    let doc = report.metadata.expect("a metadata document");
    assert!(
        doc["text"]
            .as_str()
            .unwrap()
            .contains("Page after the padding"),
        "{doc}"
    );
}

#[test]
fn pdf_text_cuts_long_text_to_fit_a_metadata_document() {
    let Some((harness, hook)) = load("pdf-text") else {
        return;
    };
    let long = "lorem ipsum ".repeat(10_000);
    let upload = Upload::new("long.pdf", "application/pdf", samples::pdf(&long));
    let (outcome, report) = harness.post_commit(&hook, &upload).unwrap();
    assert_eq!(outcome, Ok(()));
    let doc = report.metadata.expect("a metadata document");
    assert_eq!(doc["truncated"], true);
    assert!(doc.to_string().len() <= MAX_DOC_BYTES);
}

#[test]
fn pdf_text_fails_on_a_file_that_is_not_a_pdf() {
    let Some((harness, hook)) = load("pdf-text") else {
        return;
    };
    let upload = Upload::new(
        "fake.pdf",
        "application/pdf",
        b"%PDF-1.4 truncated".to_vec(),
    );
    let (outcome, report) = harness.post_commit(&hook, &upload).unwrap();
    let error = outcome.expect_err("an unreadable PDF fails the run");
    assert!(error.starts_with("not a readable PDF"), "{error}");
    assert!(report.metadata.is_none());
}
