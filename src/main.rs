use clap::Parser;
use rust_fax::config::Config;
use rust_fax::service::FaxService;
use rust_fax::web;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "rust-fax", version, about = "SIP UDP + T.38 Fax-over-IP service")]
struct Args {
    /// Path to TOML configuration file
    #[arg(short, long, env = "RUST_FAX_CONFIG")]
    config: Option<PathBuf>,

    /// Override SIP UDP bind address (e.g. 0.0.0.0:5060)
    #[arg(long, env = "RUST_FAX_SIP_BIND")]
    sip_bind: Option<String>,

    /// Override Web HTTP bind address (e.g. 0.0.0.0:8080)
    #[arg(long, env = "RUST_FAX_WEB_BIND")]
    web_bind: Option<String>,

    /// Override data directory for fax PDFs and index
    #[arg(long, env = "RUST_FAX_DATA_DIR")]
    data_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let mut config = match args.config {
        Some(ref path) => Config::load(path)?,
        None => {
            let default_path = PathBuf::from("config.toml");
            if default_path.exists() {
                Config::load(&default_path)?
            } else {
                tracing::warn!("No config.toml found, using built-in defaults");
                Config::default()
            }
        }
    };

    if let Some(sip_bind) = args.sip_bind {
        config.sip.bind_addr = sip_bind;
    }
    if let Some(web_bind) = args.web_bind {
        config.web.bind_addr = web_bind;
    }
    if let Some(data_dir) = args.data_dir {
        config.storage.data_dir = data_dir;
    }

    let web_bind = config.web.bind_addr.clone();
    let service = FaxService::start(config).await?;
    tracing::info!(
        "SIP UA listening on {} (Contact: {})",
        service.sip_ua.local_addr(),
        service.sip_ua.contact_uri()
    );

    web::serve(service, &web_bind).await?;
    Ok(())
}
