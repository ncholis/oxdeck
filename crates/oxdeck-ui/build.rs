fn main() -> Result<(), embed_resource::CompilationResult> {
    println!("cargo:rerun-if-changed=assets/oxdeck.ico");
    embed_resource::compile("oxdeck.rc", embed_resource::NONE).manifest_optional()
}
