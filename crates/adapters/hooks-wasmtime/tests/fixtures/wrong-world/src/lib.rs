//! A component of the right package whose `pre-commit` takes a name and returns a flag, and which
//! has no `post-commit`: validation must name the mismatch.

wit_bindgen::generate!({
    inline: r"
        package rustdrive:hooks@0.1.0;

        world upload-hook {
            export pre-commit: func(name: string) -> bool;
        }
    ",
    world: "upload-hook",
});

struct WrongWorld;

impl Guest for WrongWorld {
    fn pre_commit(name: String) -> bool {
        !name.is_empty()
    }
}

export!(WrongWorld);
