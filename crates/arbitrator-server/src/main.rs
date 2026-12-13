//! `arbitrator`: the Home Arbitrator service.
//!
//! ```text
//! arbitrator                      serve the API (default)
//! arbitrator client add <name>    make a client token, printed once
//! arbitrator client list
//! arbitrator client revoke <name>
//! ```
//!
//! Configuration is read from the environment; see `config.rs`.

use std::sync::Arc;

use arbitrator_connectors::{home_assistant, Connector};
use arbitrator_core::clients;
use arbitrator_server::{config::Config, router, App};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cfg = Config::from_env()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["serve"] => serve(cfg),
        ["client", rest @ ..] => client(&cfg, rest),
        _ => {
            eprintln!("usage: arbitrator [serve | client add <name> | client list | client revoke <name>]");
            std::process::exit(2);
        }
    }
}

fn client(cfg: &Config, args: &[&str]) -> anyhow::Result<()> {
    let conn = arbitrator_core::open(&cfg.db_path)?;
    match args {
        ["add", name] => {
            let token = clients::add_client(&conn, name, arbitrator_core::now())?;
            println!("{token}");
            eprintln!("Token for {name}. It is shown only this once.");
        }
        ["list"] => {
            for c in clients::list_clients(&conn)? {
                let seen = c.last_seen.map_or("never".to_string(), |s| s.to_string());
                let state = if c.revoked { "revoked" } else { "active" };
                println!("{}\t{state}\tcreated {}\tlast seen {seen}", c.name, c.created_at);
            }
        }
        ["revoke", name] => {
            if !clients::revoke_client(&conn, name)? {
                anyhow::bail!("no client named {name}");
            }
        }
        _ => anyhow::bail!("usage: arbitrator client add <name> | list | revoke <name>"),
    }
    Ok(())
}

#[tokio::main]
async fn serve(cfg: Config) -> anyhow::Result<()> {
    let conn = arbitrator_core::open(&cfg.db_path)?;
    tracing::info!(db = %cfg.db_path, "database open");

    let mut connectors: Vec<Arc<dyn Connector>> = Vec::new();
    match &cfg.home_assistant {
        Some(ha) => {
            tracing::info!(id = %ha.id, url = %ha.url, "home assistant connector on");
            connectors.push(Arc::new(home_assistant::HomeAssistant::new(home_assistant::Config {
                id: ha.id.clone(),
                url: ha.url.clone(),
                token: ha.token.clone(),
                domains: ha.domains.clone(),
            })));
        }
        None => tracing::warn!("ARB_HA_TOKEN not set, the Home Assistant connector is off"),
    }

    let app = App::new(conn, connectors, cfg.event_days)?;
    if cfg.sync_on_start {
        let app = app.clone();
        tokio::spawn(async move {
            app.refresh().await;
        });
    }

    let listener = tokio::net::TcpListener::bind(cfg.listen).await?;
    tracing::info!(listen = %cfg.listen, "serving");
    axum::serve(listener, router(app)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
    tracing::info!("shutting down");
}
