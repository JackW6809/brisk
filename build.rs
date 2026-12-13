// Embeds an Info.plist in the macOS binary, so running `brisk` straight
// from the build folder can still ask for location access (macOS only
// shows the prompt to apps that say why they want it).
fn main() {
    // The project folder as it is now. (`env!` would bake in the folder this
    // script was first compiled in, and break the link after a move.)
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let plist = dir.join("assets/macos/Info.plist");
    // An absolute path, so that after the project moves Cargo finds the old
    // path missing and runs this again, instead of replaying the old link
    // argument.
    println!("cargo:rerun-if-changed={}", plist.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bin=brisk=-Wl,-sectcreate,__TEXT,__info_plist,{}", plist.display());
    }
}
