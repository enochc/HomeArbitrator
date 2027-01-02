//! Desktop entry point. Everything else lives in the library so Android can
//! load the same code.

fn main() -> Result<(), slint::PlatformError> {
    let logger = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).build();
    let level = logger.filter();
    arbitrator_app::applog::install(Box::new(logger), level);
    arbitrator_app::run()
}
