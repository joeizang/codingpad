fn main() {
    // Windows reserves 1 MB for the main thread, and Linux 8 MB. Tauri builds
    // every command's future on the main thread, so a large one overflows the
    // Windows stack before it reaches tokio (#202). Reserve 8 MB there too.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
    tauri_build::build()
}
