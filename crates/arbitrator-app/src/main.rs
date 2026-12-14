//! Desktop entry point. Everything else lives in the library so Android can
//! load the same code.

fn main() -> Result<(), slint::PlatformError> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    arbitrator_app::run()
}
