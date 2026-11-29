//! Kea's web server: a drop-in replacement for Kea.Web.

pub mod access;
pub mod config;
pub mod jobs;
pub mod json;
pub mod library;
pub mod routes;

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

/// Builds the whole app: library, queue, workers and routes.
pub fn build(
    options: config::KeaOptions,
    wwwroot: &str,
    stopping: CancellationToken,
) -> std::io::Result<(axum::Router, Arc<routes::AppState>)> {
    let library = Arc::new(library::Library::new(&options.library_path)?);
    let queue = jobs::JobQueue::new(options.clone());
    queue.start(library.clone(), stopping.clone());
    let state = Arc::new(routes::AppState {
        access: access::AccessControl::new(&options.access_token, options.allow_anonymous),
        options,
        library,
        queue,
        stopping,
        wwwroot: wwwroot.to_string(),
    });
    Ok((routes::router(state.clone(), wwwroot), state))
}
