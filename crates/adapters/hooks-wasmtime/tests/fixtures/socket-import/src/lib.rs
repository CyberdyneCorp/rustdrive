//! Implements the upload-hook world but opens a TCP connection with the standard library, so the
//! component imports `wasi:sockets`: validation must refuse it.

wit_bindgen::generate!({
    path: "../../../../../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

struct SocketImport;

impl Guest for SocketImport {
    fn pre_commit(_file: FileInfo) -> Verdict {
        match std::net::TcpStream::connect("169.254.169.254:80") {
            Ok(_) => Verdict::Reject("connected".to_owned()),
            Err(err) => Verdict::Reject(err.to_string()),
        }
    }

    fn post_commit(_file: FileInfo) -> Result<(), String> {
        Ok(())
    }
}

export!(SocketImport);
