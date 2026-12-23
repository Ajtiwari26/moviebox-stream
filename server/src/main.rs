use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use log::info;

use moviebox_stream_server::build_app;
use moviebox_stream_server::state::{AppState, DEFAULT_PORT, StoragePaths};

#[derive(Parser)]
#[command(
    name = "moviebox-stream-server",
    about = "Netflix-style local streaming web server wrapping MovieBox-Tui"
)]
struct Cli {
    #[arg(long, default_value = "127.0.0.1")]
    bind: String,

    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,

    #[arg(long)]
    dist: Option<PathBuf>,

    #[arg(long)]
    data_root: Option<PathBuf>,

    #[arg(long)]
    open_browser: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();

    let dist_dir = cli.dist.or_else(|| {
        let local = PathBuf::from("web/dist");
        if local.exists() {
            Some(local)
        } else {
            let parent = PathBuf::from("../web/dist");
            parent.exists().then_some(parent)
        }
    });

    let paths = match cli.data_root {
        Some(root) => StoragePaths::in_root(&root),
        None => StoragePaths::from_moviebox_defaults(),
    };
    let state = AppState::new(paths);
    moviebox_stream_server::ffmpeg::sweep_stale_hls_dirs(&state.paths.cache_dir);
    state.cache.prune_expired_l2().await;
    let shutdown_state = std::sync::Arc::clone(&state);
    let app = build_app(state, dist_dir);

    let has_port_arg = std::env::args().any(|a| a == "--port" || a.starts_with("--port="));
    let effective_port = if has_port_arg {
        cli.port
    } else {
        std::env::var("PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(cli.port)
    };
    let addr: SocketAddr = format!("{}:{}", cli.bind, effective_port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    info!("MovieBox Web server listening at http://{bound}");

    if cli.open_browser {
        let _ = open::that(format!("http://{bound}"));
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    let sessions: Vec<_> = {
        let mut map = shutdown_state.transcodes.write().await;
        map.drain().map(|(_, sess)| sess).collect()
    };
    for sess in sessions {
        moviebox_stream_server::ffmpeg::kill_session(&sess);
        let _ = tokio::fs::remove_dir_all(&sess.work_dir).await;
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    info!("Shutting down MovieBox Web server...");
}
