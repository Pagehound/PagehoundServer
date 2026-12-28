mod abs_accounts;
mod abs_catalog;
mod catalog;
mod http;
mod storage;
use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use std::{
    io::{self, BufRead},
    net::SocketAddr,
    path::PathBuf,
    time::Duration,
};
use storage::Store;

#[derive(Parser)]
#[command(about = "Pagehound library server")]
struct Args {
    #[arg(long, default_value = "./state", global = true)]
    state: PathBuf,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Init,
    LibraryAdd {
        name: String,
        root: PathBuf,
    },
    /// Read a password from stdin. Each --library grants access to one library.
    UserAdd {
        username: String,
        #[arg(long, required = true)]
        library: Vec<String>,
        #[arg(long)]
        download: bool,
    },
    /// Explicitly grant administration to an existing enabled account.
    PromoteAdmin {
        username: String,
    },
    /// Import local accounts and listening positions from stopped Audiobookshelf.
    ImportAbs {
        source: PathBuf,
        #[arg(long)]
        library: String,
        #[arg(long)]
        from_root: PathBuf,
        #[arg(long)]
        to_folder: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    /// Import metadata, series, shared collections and author portraits from a stopped ABS catalog.
    ImportCatalog {
        source: PathBuf,
        #[arg(long)]
        metadata: PathBuf,
        #[arg(long)]
        library: String,
        #[arg(long)]
        from_root: PathBuf,
        #[arg(long)]
        to_folder: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    UserDisable {
        username: String,
    },
    Scan {
        #[arg(long)]
        preview: bool,
    },
    /// Encrypt a database snapshot using a passphrase on stdin.
    Backup {
        destination: PathBuf,
    },
    /// Restore a backup to a fresh private state directory. Passphrase on stdin.
    Restore {
        source: PathBuf,
    },
    Serve {
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: SocketAddr,
        #[arg(long, requires = "key")]
        cert: Option<PathBuf>,
        #[arg(long, requires = "cert")]
        key: Option<PathBuf>,
        #[arg(long,default_value_t=900,value_parser=clap::value_parser!(u64).range(30..=86400))]
        rescan_seconds: u64,
    },
}
fn secret() -> Result<String> {
    use std::io::{IsTerminal, Read};
    ensure!(
        !io::stdin().is_terminal(),
        "pipe the secret from a protected file or password manager"
    );
    let mut value = String::new();
    io::stdin().lock().take(1026).read_line(&mut value)?;
    let value = value.trim_end_matches(['\n', '\r']);
    ensure!(
        !value.is_empty() && value.len() <= 1024,
        "invalid secret length"
    );
    Ok(value.to_string())
}
#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(feature = "speech")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|v| v == "__recognize")
    {
        return http::web::jobs::speech::child();
    }
    #[cfg(feature = "speech")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|v| v == "__fetch_weights")
    {
        return http::web::jobs::models::download();
    }
    let args = Args::parse();
    let s = Store::new(
        &args.state,
        matches!(args.command, Command::Init | Command::Restore { .. }),
    )?;
    match args.command {
        Command::Init => s.init(),
        Command::LibraryAdd { name, root } => s.library(&name, &root),
        Command::UserAdd {
            username,
            library,
            download,
        } => s.user(&username, &secret()?, &library, download),
        Command::PromoteAdmin { username } => s.promote(&username),
        Command::ImportAbs {
            source,
            library,
            from_root,
            to_folder,
            preview,
        } => {
            let counts = s.import_abs(&source, &library, &from_root, &to_folder, preview)?;
            println!(
                "{} listening positions, {} finished",
                counts.places, counts.finished
            );
            println!(
                "{} accounts, {} enabled, {} downloads allowed ({})",
                counts.total,
                counts.enabled,
                counts.downloads,
                if preview { "preview" } else { "imported" }
            );
            Ok(())
        }
        Command::ImportCatalog {
            source,
            metadata,
            library,
            from_root,
            to_folder,
            preview,
        } => s.import_catalog(
            &source, &metadata, &library, &from_root, &to_folder, preview,
        ),
        Command::UserDisable { username } => s.disable(&username),
        Command::Scan { preview } => {
            let report = s.scan(preview)?;
            println!("{report:?}");
            ensure!(
                report.unchanged == 0 && report.skipped == 0,
                "incomplete scan"
            );
            Ok(())
        }
        Command::Backup { destination } => s.backup(&destination, secret()?),
        Command::Restore { source } => s.restore(&source, secret()?),
        Command::Serve {
            bind,
            cert,
            key,
            rescan_seconds,
        } => {
            ensure!(
                bind.ip().is_loopback() || cert.is_some(),
                "non-loopback traffic requires TLS"
            );
            let db = s.clone();
            let scan = move || {
                let db = db.clone();
                tokio::task::spawn_blocking(move || db.scan(false))
            };
            eprintln!("Startup scan {:?}", scan().await??);
            let scans = s.clone();
            tokio::spawn(async move {
                let mut elapsed = 0;
                loop {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    elapsed += 5;
                    if !http::web::scan_due(&scans, elapsed, rescan_seconds) {
                        continue;
                    }
                    elapsed = 0;
                    if !matches!(
                        scan().await,
                        Ok(Ok(catalog::Report {
                            unchanged: 0,
                            skipped: 0,
                            ..
                        }))
                    ) {
                        eprintln!("Incomplete rescan. Check the media mounts.");
                        continue;
                    }
                    http::web::refresh_pairs(&scans);
                }
            });
            let app = http::router(s.clone())?.into_make_service();
            http::web::jobs::start(s)?;
            if let (Some(cert), Some(key)) = (cert, key) {
                let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
                axum_server::bind_rustls(bind, tls).serve(app).await?;
            } else {
                let sock = tokio::net::TcpListener::bind(bind).await?;
                axum::serve(sock, app).await?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
