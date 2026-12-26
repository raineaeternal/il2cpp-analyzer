use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use server::analysis::Analyzer;
use server::crashes::{self, Crashes};
use server::db::Db;
use server::downloads::{Downloads, Sources};
use server::files::SymbolFiles;
use server::web;

/// Stores, analyzes and shows crashes of Beat Saber on Quest.
///
/// The settings can also be in a file with the name .env.
#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Address of the database, postgres://user:password@host/name
    #[arg(long, env, hide_env_values = true, global = true, default_value = "")]
    postgres_uri: String,
    /// Directory with the symbol files
    #[arg(long, env, global = true, default_value = "versions")]
    versions_path: PathBuf,
    /// Directory of the search index
    #[arg(long, env, global = true, default_value = "search-index")]
    index_path: PathBuf,
    #[arg(long, env, global = true, default_value_t = 5000)]
    port: u16,
}

/// The server can keep running during all of these. It updates the search index
/// within an hour, or when it starts.
#[derive(Subcommand)]
enum Command {
    /// Run the server (default)
    Serve,
    /// Analyze stored crashes again that have no game version or header
    Reanalyze {
        /// Analyze all crashes. Names are lost if their symbol files are gone
        #[arg(long)]
        all: bool,
    },
    /// Build the search index again
    Reindex,
    /// Delete old crashes
    DeleteOld {
        #[arg(long, default_value_t = 150)]
        days: u32,
    },
    /// Check that the server answers. Docker uses this
    Health,
}

#[tokio::main]
async fn main() -> Result<()> {
    match dotenvy::dotenv() {
        Err(e) if !e.not_found() => return Err(e).context("Cannot read .env"),
        _ => {}
    }
    let args = Args::parse();
    if let Some(Command::Health) = args.command {
        let url = format!("http://127.0.0.1:{}/api/versions", args.port);
        reqwest::get(url).await?.error_for_status()?;
        return Ok(());
    }
    ensure!(!args.postgres_uri.is_empty(), "POSTGRES_URI is not set");
    let db = Db::connect(&args.postgres_uri).await?;

    match args.command.as_ref().unwrap_or(&Command::Serve) {
        Command::Serve | Command::Health => serve(&args, db).await,
        Command::Reanalyze { all } => {
            let analyzer = analyzer(&args)?;
            if let Err(e) = analyzer.downloads.update_so_info().await {
                eprintln!("{e:#}");
            }
            let ids = db.ids(!all).await?;
            for (i, id) in ids.iter().enumerate() {
                if let Err(e) = crashes::analyze(&db, &analyzer, id).await {
                    eprintln!("{e:#}");
                }
                if (i + 1) % 100 == 0 {
                    println!("{} of {}", i + 1, ids.len());
                }
            }
            println!("Analyzed {} crashes", ids.len());
            Ok(())
        }
        Command::Reindex => {
            db.clear_indexed().await?;
            println!("The server will build the index again");
            Ok(())
        }
        Command::DeleteOld { days } => {
            println!("Deleted {} crashes", db.delete_older_than(*days).await?);
            Ok(())
        }
    }
}

fn analyzer(args: &Args) -> Result<Arc<Analyzer>> {
    std::fs::create_dir_all(&args.versions_path)?;
    let files = Arc::new(SymbolFiles::open(&args.versions_path)?);
    let downloads = Downloads::new(files.clone(), Sources::default())?;
    Ok(Arc::new(Analyzer::new(files, downloads)))
}

async fn serve(args: &Args, db: Db) -> Result<()> {
    let analyzer = analyzer(args)?;
    println!(
        "Found {} symbol files",
        analyzer.files.symbols().names().len()
    );
    let crashes = Crashes::open(db, analyzer, &args.index_path).await?;

    // Separate, because the first downloads can take hours.
    let downloading = crashes.analyzer.clone();
    every_hour(move || {
        let analyzer = downloading.clone();
        async move { analyzer.downloads.update_qpackages().await }
    });
    let unfinished = crashes.clone();
    every_hour(move || {
        let crashes = unfinished.clone();
        async move {
            if let Err(e) = crashes.analyzer.downloads.update_so_info().await {
                eprintln!("{e:#}");
            }
            crashes.catch_up().await
        }
    });

    let listener = TcpListener::bind(("0.0.0.0", args.port))
        .await
        .with_context(|| format!("Cannot use port {}", args.port))?;
    println!("Listening on port {}", args.port);
    axum::serve(listener, web::router(crashes)?)
        .with_graceful_shutdown(stopped())
        .await?;
    Ok(())
}

/// Runs a task now and then every hour. It never overlaps with itself.
fn every_hour<F: Future<Output = Result<()>> + Send>(task: impl Fn() -> F + Send + 'static) {
    tokio::spawn(async move {
        let mut hour = tokio::time::interval(Duration::from_secs(60 * 60));
        hour.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            hour.tick().await;
            if let Err(e) = task().await {
                eprintln!("{e:#}");
            }
        }
    });
}

/// Waits for Ctrl+C or for the container to stop.
async fn stopped() {
    let Ok(mut terminate) = signal(SignalKind::terminate()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}
