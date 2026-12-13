fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        for path in ["windows.rc", "windows.manifest", "ui/bytebroom.ico"] {
            println!("cargo:rerun-if-changed={path}");
        }
        let version = [
            concat!("BB_MAJOR=", env!("CARGO_PKG_VERSION_MAJOR")),
            concat!("BB_MINOR=", env!("CARGO_PKG_VERSION_MINOR")),
            concat!("BB_PATCH=", env!("CARGO_PKG_VERSION_PATCH")),
        ];
        embed_resource::compile_for("windows.rc", ["bytebroom"], version)
            .manifest_required()
            .expect("failed to embed ByteBroom's Windows resources");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bin=bytebroom=/MANIFEST:NO");
        }
    }
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-light".into())
        .with_edition((1, 19));
    slint_build::compile_with_config("ui/app-window.slint", config)
        .expect("failed to compile the ByteBroom interface");
}
