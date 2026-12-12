//! patientspace-core — the facility binary.
//!
//! Runs on a NUC at the facility (e.g., Petauke District Hospital). Exposes
//! a localhost HTTP API for the Svelte frontend and serves FHIR REST
//! endpoints. Runs the PSEP sync agent in the background when enabled.
//! (DuckDB-backed analytics are planned but not wired yet.)
//!
//! v0.1: boots an axum server with `/health`, `/api/sync/status`,
//! `/api/facility`, the FHIR Patient endpoints, and generic
//! `/fhir/{resource_type}` routes wired up to a real PSEP-backed
//! [`patientspace_core::http::AppState`]. Starts the sync agent when
//! `PATIENTSPACE_SYNC_ENABLED=true` (the default).

use std::sync::Arc;

use anyhow::Context;
use axum::{routing::get, Router};
use std::net::SocketAddr;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use patientspace_core::bootstrap;
use patientspace_core::config;
use patientspace_core::http::{self, AppState};
use patientspace_core::import::{self, ImportJobs};
use patientspace_shared::FacilityId;
use patientspace_sync::{EventLog, SyncAgent};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cfg = config::Config::load()?;
    tracing::info!(
        facility_id = %cfg.facility_id,
        bind = %cfg.bind,
        keystore = %cfg.keystore_path.display(),
        "patientspace-core starting"
    );

    // Open the local PSEP event log. For sqlite::memory: this is per-process;
    // production deploys should set PATIENTSPACE_DATABASE_URL to a file path.
    let log = EventLog::open(&cfg.database_url).await?;
    let facility_id = FacilityId::new(cfg.facility_id.clone());

    // Load the persistent facility keypair. This must happen before serving
    // requests: a fresh key would make existing records unreadable.
    let passphrase = config::keystore_passphrase().context("read keystore passphrase")?;
    let keypair = Arc::new(
        bootstrap::load_or_create_keypair(&cfg.keystore_path, &log, passphrase.as_deref())
            .await
            .context("load facility keystore")?,
    );
    if passphrase.is_none() {
        tracing::info!(
            "keystore is unencrypted at rest; set PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE \
             to encrypt it (see docs/sync-protocol.md §5.7)"
        );
    }

    // Peer public keys are included as recipients on every locally authored
    // envelope so those peers can decrypt records after a sync.
    let recipients = Arc::new(
        bootstrap::load_recipients(cfg.recipients_path.as_deref(), &facility_id)
            .context("load recipients")?,
    );

    // SmartCare import job store. Jobs share the facility database so an
    // in-flight import is never silently lost; any job left running by a
    // previous process is marked failed on boot.
    let import_base_url = cfg
        .self_base_url()
        .unwrap_or_else(|| "http://127.0.0.1:8080".to_string());
    let import_jobs = ImportJobs::new(log.pool().clone())
        .await
        .context("initialise import job store")?;
    match import_jobs.mark_interrupted().await {
        Ok(n) if n > 0 => {
            tracing::warn!(
                count = n,
                "marked interrupted SmartCare import job(s) as failed"
            )
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "could not mark interrupted import jobs"),
    }

    let shutdown = CancellationToken::new();
    let (sync_status, sync_handle) = if cfg.sync_enabled {
        let hub_url = reqwest::Url::parse(&cfg.hub_url)
            .with_context(|| format!("invalid PATIENTSPACE_HUB_URL: {}", cfg.hub_url))?;
        let agent = SyncAgent::new(hub_url, facility_id.clone(), keypair.clone(), log.clone());
        let status = agent.status();
        let token = shutdown.clone();
        let handle = tokio::spawn(async move {
            agent.run_forever(token).await;
        });
        tracing::info!(
            hub_url = %cfg.hub_url,
            "PSEP sync agent started"
        );
        (Some(status), Some(handle))
    } else {
        tracing::info!("PSEP sync agent disabled (PATIENTSPACE_SYNC_ENABLED=false)");
        (None, None)
    };

    let state = AppState {
        facility_id,
        keypair,
        log,
        recipients,
        hub_url: Some(cfg.hub_url.clone()),
        sync_enabled: cfg.sync_enabled,
        sync_status,
        admin_token: cfg.admin_token.clone(),
        import_jobs: Some(import_jobs.clone()),
        import_base_url: import_base_url.clone(),
        import_allow_unauthenticated: cfg.bind_is_loopback(),
    };

    let app = Router::new()
        .route("/health", get(http::health))
        .route("/api/sync/status", get(http::sync_status))
        .route("/api/facility", get(http::facility_identity))
        .route(
            "/api/import/smartcare/dry-run",
            axum::routing::post(import::dry_run_handler),
        )
        .route(
            "/api/import/smartcare/run",
            axum::routing::post(import::start_run),
        )
        .route("/api/import/jobs", get(import::list_jobs))
        .route("/api/import/jobs/{id}", get(import::get_job))
        .route(
            "/fhir/Patient",
            get(http::list_patients).post(http::create_patient),
        )
        .route("/fhir/Patient/{id}", get(http::get_patient))
        // Generic FHIR resource routes (Encounter, Observation, MedicationRequest, etc.)
        .route(
            "/fhir/{resource_type}",
            get(http::list_resources).post(http::create_resource),
        )
        .route(
            "/fhir/{resource_type}/{id}",
            get(http::get_resource).put(http::update_resource),
        )
        .with_state(state);

    let addr: SocketAddr = cfg.bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "listening");

    tokio::select! {
        result = axum::serve(listener, app) => {
            result?;
        }
        _ = shutdown_signal() => {
            tracing::info!("shutdown signal received");
        }
    }

    shutdown.cancel();
    if let Some(handle) = sync_handle {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
    }

    Ok(())
}

/// Resolve on Ctrl-C or SIGTERM so containers stop gracefully.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
