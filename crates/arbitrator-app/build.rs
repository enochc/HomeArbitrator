fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");
    built_in_setting("ARB_APP_SERVER");
    built_in_setting("ARB_APP_DOWNLOAD");
    android_libcxx_shim();
}

/// See native/hash_memory.cpp. Built only for Android, and without asking cc
/// to link libc++_shared (Skia already links the static libc++).
fn android_libcxx_shim() {
    println!("cargo:rerun-if-changed=native/hash_memory.cpp");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    cc::Build::new()
        .cpp(true)
        .cpp_link_stdlib(None)
        .flag_if_supported("-std=c++17")
        .flag("-fno-exceptions")
        .file("native/hash_memory.cpp")
        .cargo_metadata(false)
        .compile("arbitrator_libcxx_shim");
    // Whole archive: the references come from Skia, which the linker sees
    // after this crate, so a plain static lib would be skipped.
    let out = std::env::var("OUT_DIR").expect("OUT_DIR");
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static:+whole-archive=arbitrator_libcxx_shim");
}

/// The server the app points at before anything is saved (`ARB_APP_SERVER`) and
/// where an invite says to get the app (`ARB_APP_DOWNLOAD`) come from the
/// environment or the workspace's `.env` (gitignored), so the home's real
/// addresses never land in the repo. Unset means empty.
fn built_in_setting(key: &str) {
    let env_file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env");
    println!("cargo:rerun-if-env-changed={key}");
    println!("cargo:rerun-if-changed={}", env_file.display());
    let from_file = || {
        std::fs::read_to_string(&env_file).ok()?.lines().find_map(|line| {
            let (k, v) = line.trim().split_once('=')?;
            (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
        })
    };
    let value = std::env::var(key).ok().or_else(from_file).unwrap_or_default();
    println!("cargo:rustc-env={key}={value}");
}
