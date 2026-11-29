//! `kea-web`: serves the Kea API and the web UI.

use std::net::SocketAddr;
use std::time::Duration;

use kea_server::config::{self, KeaOptions};
use tokio_util::sync::CancellationToken;

fn wwwroot() -> String {
    if let Ok(dir) = std::env::var("KEA_WWWROOT") {
        return dir;
    }
    // ASP.NET serves wwwroot from its content root, the working directory in the container.
    let here = std::path::Path::new("wwwroot");
    if here.is_dir() {
        return "wwwroot".into();
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("wwwroot")))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "wwwroot".into())
}

async fn shutdown_signal() {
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
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("KEA_LOG").unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .init();

    // The container's health check: `kea-web --health` asks the running server for /api/health.
    if std::env::args().any(|a| a == "--health") {
        std::process::exit(health_check().await);
    }

    let options = match KeaOptions::from_env() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let addrs = match config::listen_addresses() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let stopping = CancellationToken::new();
    let (app, state) = match kea_server::build(options.clone(), &wwwroot(), stopping.clone()) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("Could not open the library at {}: {e}", options.library_path);
            std::process::exit(1);
        }
    };

    tracing::info!("Library: {}", state.library.root());
    if state.access.token_required() {
        tracing::info!("Access: token required.");
    } else if options.allow_anonymous {
        tracing::warn!(
            "Access: ANONYMOUS. Anyone who can reach this port can queue downloads and read the library. \
             Only do this behind a proxy that authenticates first."
        );
    } else {
        tracing::info!(
            "Access: local only. No token is set, so remote requests are refused. \
             Set Kea:AccessToken (or KEA_ACCESSTOKEN) to use this from another machine."
        );
    }

    let mut servers = Vec::new();
    for addr in addrs {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("Could not listen on {addr}: {e}");
                std::process::exit(1);
            }
        };
        tracing::info!("Now listening on: http://{addr}");
        let app = app.clone();
        let stop = stopping.clone();
        servers.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move { stop.cancelled().await })
                .await;
        }));
    }

    shutdown_signal().await;
    tracing::info!("Stopping. Unfinished jobs stay saved and run again on the next start.");
    stopping.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(10), futures::future::join_all(servers)).await;
}

/// Exit code 0 when the local server answers its health probe.
async fn health_check() -> i32 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let port = config::listen_addresses()
        .ok()
        .and_then(|a| a.first().map(|s| s.port()))
        .unwrap_or(8080);
    let attempt = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        s.write_all(b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .ok()?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.ok()?;
        let text = String::from_utf8_lossy(&buf);
        Some(text.starts_with("HTTP/1.1 200") && text.contains("\"status\":\"ok\""))
    };
    match tokio::time::timeout(Duration::from_secs(5), attempt).await {
        Ok(Some(true)) => 0,
        _ => 1,
    }
}
