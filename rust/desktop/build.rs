fn main() {
    if cfg!(windows) {
        let resource =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../DeckBridge.res");
        println!("cargo:rerun-if-changed={}", resource.display());
        if resource.is_file() {
            println!("cargo:rustc-link-arg-bin=deckbridge={}", resource.display());
        }
    }
}
