fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");
    default_server();
}

/// The server the app points at before anything is saved comes from
/// `ARB_APP_SERVER`, in the environment or the workspace's `.env` (gitignored),
/// so the home's real address never lands in the repo. Unset means empty.
fn default_server() {
    const KEY: &str = "ARB_APP_SERVER";
    let env_file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env");
    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rerun-if-changed={}", env_file.display());
    let from_file = || {
        std::fs::read_to_string(&env_file).ok()?.lines().find_map(|line| {
            let (k, v) = line.trim().split_once('=')?;
            (k.trim() == KEY).then(|| v.trim().trim_matches('"').to_string())
        })
    };
    let value = std::env::var(KEY).ok().or_else(from_file).unwrap_or_default();
    println!("cargo:rustc-env={KEY}={value}");
}
