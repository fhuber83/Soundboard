fn main() {
    println!("cargo:rerun-if-changed=windows/soundboard.rc");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    // Embeds the exe icon; does nothing when the target isn't Windows.
    embed_resource::compile("windows/soundboard.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
