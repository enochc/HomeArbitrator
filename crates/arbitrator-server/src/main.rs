//! `arbitrator`: the Home Arbitrator service.
//!
//! ```text
//! arbitrator                      serve the API (default)
//! arbitrator client add <name>    make a client token, printed once
//! arbitrator client list
//! arbitrator client revoke <name>
//! arbitrator import facts <file|->       house-facts.md, replaces the facts
//! arbitrator import rules <file|->       answer-rules.json, the answer gate
//! arbitrator import voice-log <file|->...  voice-log.jsonl, skips what is already in
//! ```
//!
//! Configuration is read from the environment; see `config.rs`.

use std::sync::Arc;

use arbitrator_connectors::{home_assistant, Connector};
use std::io::Read;

use arbitrator_core::{clients, house};
use arbitrator_server::{config::Config, router, App};

fn main() -> anyhow::Result<()> {
    // Local runs read the gitignored .env; on the Pi systemd sets everything.
    let dotenv = arbitrator_server::config::load_dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    if let Some(path) = &dotenv {
        tracing::info!(path = %path.display(), "settings from .env");
    }
    let cfg = Config::from_env()?;
    let lexicon = std::env::var("ARB_VOICE_LEXICON").ok().filter(|v| !v.trim().is_empty());
    let lex = arbitrator_server::voice::lexicon::init(lexicon.as_deref())?;
    tracing::info!(language = %lex.language, "voice vocabulary");
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["serve"] => serve(cfg),
        ["client", rest @ ..] => client(&cfg, rest),
        ["import", rest @ ..] => import(&cfg, rest),
        _ => {
            eprintln!(
                "usage: arbitrator [serve | client add|list|revoke ... | import facts|rules|voice-log <file|->]"
            );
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

/// A path, or `-` for standard input.
fn open_input(path: &str) -> anyhow::Result<Box<dyn std::io::BufRead>> {
    use anyhow::Context;
    Ok(if path == "-" {
        Box::new(std::io::BufReader::new(std::io::stdin()))
    } else {
        let f = std::fs::File::open(path).with_context(|| format!("opening {path}"))?;
        Box::new(std::io::BufReader::new(f))
    })
}

fn read_all(path: &str) -> anyhow::Result<String> {
    let mut s = String::new();
    open_input(path)?.read_to_string(&mut s)?;
    Ok(s)
}

fn import(cfg: &Config, args: &[&str]) -> anyhow::Result<()> {
    let mut conn = arbitrator_core::open(&cfg.db_path)?;
    let now = arbitrator_core::now();
    match args {
        ["facts", path] => {
            let facts = house::facts_from_text(&read_all(path)?);
            if !house::set_facts(&mut conn, &facts, now)? {
                anyhow::bail!("the facts are over {} characters; trim them and try again", house::MAX_FACTS_CHARS);
            }
            println!("Imported {} facts.", facts.len());
        }
        ["rules", path] => {
            let body: serde_json::Value = serde_json::from_str(&read_all(path)?)?;
            anyhow::ensure!(body.is_object(), "expected a JSON object like answer-rules.json");
            house::set_rule(&conn, house::ANSWER_GATE, "answer_gate", &body, now)?;
            println!("Imported the answer gate rules.");
        }
        ["voice-log", paths @ ..] if !paths.is_empty() => {
            for path in paths {
                let r = house::import_voice_log(&mut conn, open_input(path)?)?;
                println!(
                    "{path}: {} imported, {} already there, {} unreadable",
                    r.imported, r.duplicates, r.unreadable
                );
            }
        }
        _ => anyhow::bail!("usage: arbitrator import facts <file|-> | rules <file|-> | voice-log <file|->..."),
    }
    Ok(())
}

#[tokio::main]
async fn serve(cfg: Config) -> anyhow::Result<()> {
    let listen = cfg
        .listen
        .ok_or_else(|| anyhow::anyhow!("ARB_LISTEN is not set (e.g. ARB_LISTEN=127.0.0.1:<port>)"))?;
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
                push: ha.push,
                ignore_platforms: ha.ignore_platforms.clone(),
                write_layout: ha.write_layout,
            })));
        }
        None => tracing::warn!("ARB_HA_TOKEN or ARB_HA_URL not set, the Home Assistant connector is off"),
    }

    let app = App::new(conn, connectors, cfg.event_days, cfg.voice.clone())?;
    if cfg.sync_on_start {
        let app = app.clone();
        tokio::spawn(async move {
            app.refresh().await;
        });
    }
    arbitrator_server::push::spawn(app.clone());
    arbitrator_server::voice::spawn_keep_warm(app.clone());

    let listener = tokio::net::TcpListener::bind(listen).await?;
    tracing::info!(listen = %listen, "serving");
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
