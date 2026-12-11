//! `patientspace-migrate` CLI — migrates SmartCare data into PatientSpace.
//!
//! The CLI is a thin wrapper over `patientspace_smartcare_adapter::pipeline`.
//! The same code path is used by the core HTTP import API and the `/import` UI.
//!
//! Usage:
//!   patientspace-migrate mock-server --bind 127.0.0.1:9090
//!   patientspace-migrate run --source-url http://127.0.0.1:9090/fhir \
//!       --target-url http://127.0.0.1:8080 --dry-run
//!   patientspace-migrate run --source-url ... --target-url ...
//!   patientspace-migrate validate --source-url ... --target-url ...
//!
//! The pipeline uses `reqwest::blocking`. `main` is therefore synchronous;
//! only the mock-server subcommand builds a Tokio runtime.

use clap::{Parser, Subcommand};
use tracing::info;

use patientspace_smartcare_adapter::{
    count_source, dry_run, run, FhirAdapterConfig, ImportConfig, ResourceValidation,
    ValidationReport, ValidationStatus,
};

#[derive(Parser)]
#[command(name = "patientspace-migrate")]
#[command(about = "Migrate SmartCare data into PatientSpace")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start a mock SmartCare HIE server (for testing).
    MockServer {
        #[arg(long, default_value = "127.0.0.1:9090")]
        bind: String,
        #[arg(long, default_value_t = 100)]
        patients: u32,
        #[arg(long, default_value_t = 500)]
        encounters: u32,
        #[arg(long, default_value_t = 1000)]
        observations: u32,
    },
    /// Migrate data from SmartCare to PatientSpace.
    Run {
        /// URL of the SmartCare HIE FHIR endpoint.
        #[arg(long, default_value = "http://127.0.0.1:9090/fhir")]
        source_url: String,
        /// PatientSpace core URL.
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        target_url: String,
        /// Bearer token for the SmartCare HIE, if required.
        #[arg(long, default_value = "")]
        bearer_token: String,
        /// Records per source page.
        #[arg(long, default_value_t = 100)]
        page_size: u32,
        /// Dry-run: count and validate without ingesting.
        #[arg(long)]
        dry_run: bool,
    },
    /// Validate a completed migration by comparing source and target counts.
    Validate {
        /// URL of the SmartCare HIE FHIR endpoint.
        #[arg(long, default_value = "http://127.0.0.1:9090/fhir")]
        source_url: String,
        /// PatientSpace core URL.
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        target_url: String,
        /// Bearer token for the SmartCare HIE, if required.
        #[arg(long, default_value = "")]
        bearer_token: String,
        #[arg(long, default_value_t = 100)]
        page_size: u32,
    },
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::MockServer {
            bind,
            patients,
            encounters,
            observations,
        } => {
            info!(%bind, patients, encounters, observations, "starting mock SmartCare HIE server");
            let config = patientspace_smartcare_adapter::mock_server::MockServerConfig {
                bind,
                num_patients: patients,
                num_encounters: encounters,
                num_observations: observations,
            };
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(patientspace_smartcare_adapter::mock_server::start_server(
                config,
            ))?;
        }
        Commands::Run {
            source_url,
            target_url,
            bearer_token,
            page_size,
            dry_run: is_dry_run,
        } => {
            info!(%source_url, %target_url, dry_run = is_dry_run, "starting migration");
            let config = ImportConfig {
                source: FhirAdapterConfig {
                    base_url: source_url,
                    bearer_token,
                    page_size,
                },
                target_url,
                target_bearer_token: String::new(),
            };

            if is_dry_run {
                let report = dry_run(&config, &mut |p| {
                    if p.processed % 100 == 0 {
                        info!(
                            resource_type = %p.resource_type,
                            processed = p.processed,
                            "dry-run progress"
                        );
                    }
                })?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }

            let report = run(&config, &mut |p| {
                if p.processed % 100 == 0 {
                    info!(
                        resource_type = %p.resource_type,
                        processed = p.processed,
                        imported = p.imported,
                        duplicates = p.duplicates,
                        failed = p.failed,
                        "import progress"
                    );
                }
            })?;

            println!("{}", report.to_json());
            if report.status == ValidationStatus::Fail {
                std::process::exit(1);
            }
        }
        Commands::Validate {
            source_url,
            target_url,
            bearer_token,
            page_size,
        } => {
            info!(%source_url, %target_url, "validating migration");
            let source = FhirAdapterConfig {
                base_url: source_url,
                bearer_token,
                page_size,
            };

            let source_counts = count_source(&source)?;
            let http = reqwest::blocking::Client::new();
            let target = target_url.trim_end_matches('/');

            let mut resources = Vec::new();
            for (resource_type, source_count) in source_counts {
                let url = format!("{target}/fhir/{resource_type}?_count=1");
                let target_count: u32 = http
                    .get(&url)
                    .send()?
                    .error_for_status()?
                    .json::<serde_json::Value>()?
                    .get("total")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as u32;

                resources.push(ResourceValidation::new(
                    resource_type,
                    source_count,
                    target_count,
                    0,
                    0,
                ));
            }

            let report = ValidationReport::from_resources(resources, Vec::new(), 0, 0);
            println!("{}", report.to_json());
            if report.status == ValidationStatus::Fail {
                std::process::exit(1);
            }
        }
    }

    Ok(())
}
