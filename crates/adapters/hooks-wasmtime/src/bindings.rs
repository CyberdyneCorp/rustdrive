//! Rust bindings of `wit/rustdrive-hooks.wit`, generated at compile time, so the build fails
//! when the WIT file does not parse. Host functions and exports are async: host calls cross
//! the connection to the caller.

wasmtime::component::bindgen!({
    path: "../../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
    imports: { default: async },
    exports: { default: async },
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bindings_match_the_supported_world() {
        let file = rustdrive::hooks::types::FileInfo {
            node_id: "n".into(),
            version_id: "v".into(),
            name: "a.pdf".into(),
            mime: "application/pdf".into(),
            size: 1,
            path: "/a.pdf".into(),
        };
        assert_eq!(file.path, "/a.pdf");
        let verdict = rustdrive::hooks::types::Verdict::Reject("no".into());
        assert!(matches!(
            verdict,
            rustdrive::hooks::types::Verdict::Reject(_)
        ));
    }
}
