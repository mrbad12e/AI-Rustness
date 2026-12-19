mod agents;
mod api_metadata;
mod mcp;
mod providers;
mod workflows;

use axum::Router;
use axum::routing::get;

use crate::AppState;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/agents", get(agents::list))
        .route("/providers", get(providers::list))
        .route("/providers/{name}/models", get(providers::models))
        .route("/metadata", get(api_metadata::get).put(api_metadata::put))
        .route(
            "/agents/{name}",
            get(agents::get_one)
                .put(agents::put_one)
                .delete(agents::delete_one),
        )
        .route("/workflows", get(workflows::list))
        .route(
            "/workflows/{name}",
            get(workflows::get_one)
                .put(workflows::put_one)
                .delete(workflows::delete_one),
        )
        .route("/mcp", get(mcp::list))
        .route(
            "/mcp/{name}",
            get(mcp::get_one).put(mcp::put_one).delete(mcp::delete_one),
        )
}
