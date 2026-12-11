//! patientspace-hub binary entrypoint.
//!
//! Boots an axum server that implements the PSEP §7 endpoints. The hub holds
//! an [`EventLog`] (SQLite) of every envelope it has ever received, plus a
//! [`FacilityRegistry`] for verifying envelope signatures.
//!
//! The hub **cannot** decrypt envelope payloads — only facilities hold the
//! private keys (see §5).
//!
//! # Facility registration
//!
//! The hub only accepts pushes from registered facilities. Registrations are
//! loaded from two sources at boot:
//!   1. The hub database (`patientspace-hub register ...` writes here).
//!   2. An optional JSON file at `PATIENTSPACE_HUB_REGISTRY`, in the same
//!      format as the core recipients file.
//!
//! Register a facility from a keypair's public keys:
//!
//! ```text
//! patientspace-hub register \
//!   --facility-id F-PETAUKE1 \
//!   --verifying-key <base64 ed25519> \
//!   --encryption-key <base64 x25519>
//! ```

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use axum::Router;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use patientspace_hub::endpoints;
use patientspace_hub::registry::InMemoryFacilityRegistry;
use patientspace_hub::state::HubState;
use patientspace_shared::FacilityId;
use patientspace_sync::{EventLog, FacilityPublicKeys, FacilityRecord};

#[derive(Parser)]
#[command(name = "patientspace-hub")]
#[command(about = "PatientSpace PSEP hub (regional/national relay)")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Register a facility's public keys in the hub database and exit.
    Register {
        #[arg(long)]
        facility_id: String,
        /// Base64 Ed25519 verifying key (32 bytes).
        #[arg(long)]
        verifying_key: String,
        /// Base64 X25519 encryption public key (32 bytes).
        #[arg(long)]
        encryption_key: String,
        /// Hub database URL. Defaults to PATIENTSPACE_HUB_DATABASE_URL.
        #[arg(long)]
        database_url: Option<String>,
    },
}

fn hub_database_url() -> String {
    std::env::var("PATIENTSPACE_HUB_DATABASE_URL")
        .unwrap_or_else(|_| "sqlite:patientspace-hub.db?mode=rwc".to_string())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let cli = Cli::parse();

    if let Some(Commands::Register {
        facility_id,
        verifying_key,
        encryption_key,
        database_url,
    }) = cli.command
    {
        let url = database_url.unwrap_or_else(hub_database_url);
        let log = EventLog::open(&url)
            .await
            .context("open hub database for registration")?;
        let keys = FacilityPublicKeys::from_base64(&verifying_key, &encryption_key)
            .context("parse facility public keys")?;
        let facility_id = FacilityId::new(facility_id);
        log.register_facility(&facility_id, &keys)
            .await
            .context("register facility")?;
        println!(
            "registered facility {} (verifying={}..., encryption={}...)",
            facility_id.as_str(),
            &verifying_key[..verifying_key.len().min(8)],
            &encryption_key[..encryption_key.len().min(8)],
        );
        return Ok(());
    }

    // Open the hub's event log.
    let database_url = hub_database_url();
    let log = EventLog::open(&database_url).await?;

    // Build the facility registry from the database plus an optional file.
    let mut registry = InMemoryFacilityRegistry::new();
    for (facility_id, keys) in log
        .list_facility_keys()
        .await
        .context("load facility registry from database")?
    {
        registry.register(facility_id, keys);
    }
    load_registry_file(&mut registry)?;

    if registry.is_empty() {
        tracing::warn!(
            "facility registry is empty; all pushes will be rejected. \
             Register facilities with `patientspace-hub register ...` or set \
             PATIENTSPACE_HUB_REGISTRY to a JSON file."
        );
    } else {
        tracing::info!(facilities = registry.len(), "facility registry loaded");
    }

    let state = HubState::new(log, Arc::new(registry));

    let app = Router::new()
        .route("/health", get(health))
        .route("/psep/v1/ping", get(ping))
        .route("/psep/v1/handshake", post(endpoints::handshake))
        .route("/psep/v1/push", post(endpoints::push))
        .route("/psep/v1/pull", post(endpoints::pull))
        .route("/psep/v1/pull-ack", post(endpoints::pull_ack))
        .layer(DefaultBodyLimit::disable())
        .with_state(state);

    let bind = std::env::var("PATIENTSPACE_HUB_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8081".to_string());
    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "patientspace-hub listening");
    axum::serve(listener, app).await?;

    Ok(())
}

/// Load facility records from `PATIENTSPACE_HUB_REGISTRY`, if set.
fn load_registry_file(registry: &mut InMemoryFacilityRegistry) -> anyhow::Result<()> {
    let Some(path) = std::env::var_os("PATIENTSPACE_HUB_REGISTRY") else {
        return Ok(());
    };
    if path.is_empty() {
        return Ok(());
    }

    let path = std::path::PathBuf::from(path);
    let json = std::fs::read_to_string(&path)
        .with_context(|| format!("read hub registry file {}", path.display()))?;
    let records: Vec<FacilityRecord> = serde_json::from_str(&json)
        .with_context(|| format!("parse hub registry file {}", path.display()))?;

    for record in records {
        let keys = record.public_keys().with_context(|| {
            format!(
                "invalid public keys for facility {} in {}",
                record.facility_id,
                path.display()
            )
        })?;
        registry.register(record.facility_id, keys);
    }
    Ok(())
}

async fn health() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "status": "ok",
        "service": "patientspace-hub",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn ping() -> &'static str {
    "pong"
}
