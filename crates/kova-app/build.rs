fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Rune's Windows event loop runs on the executable's main thread. The
    // default 1 MiB MSVC stack overflowed while creating the debug overlay.
    // Reserve address space only; Windows commits pages as needed.
    if std::env::var_os("CARGO_FEATURE_UI").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=kova=/STACK:8388608");
    }
}
