//! The error type the JSON API handlers return.

use super::*;

pub(crate) type ApiError = (StatusCode, Json<serde_json::Value>);

pub(crate) fn api_error(status: StatusCode, msg: impl Into<String>) -> ApiError {
    (status, Json(serde_json::json!({ "error": msg.into() })))
}

/// Run a handler's work as a task of its own. A client that hangs up drops the
/// handler's future; work that must not stop halfway carries on (and keeps its locks).
pub(crate) async fn detached<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::spawn(work).await.unwrap_or_else(|e| {
        error!(error = %e, "A request's task failed");
        Err(api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The request failed unexpectedly",
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn detached_work_outlives_its_request() {
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let (done_tx, done) = tokio::sync::oneshot::channel();
        let request = tokio::spawn(detached(async move {
            let _ = started_tx.send(());
            let _ = wait.await;
            let _ = done_tx.send(());
            Ok(())
        }));
        started.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        go.send(()).unwrap();
        done.await.expect("the work ran to its end");
    }
}
