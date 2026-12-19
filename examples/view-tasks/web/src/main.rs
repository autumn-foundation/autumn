//! Serve the view-tasks screen on port 3000.
//!
//! ```text
//! cargo run -p view-tasks-web
//! ```

#[autumn_web::main]
async fn main() {
    let app = autumn_web::app()
        .with_config_loader(view_tasks_web::CsrfOn)
        .state_initializer(view_tasks_web::install)
        .routes(view_tasks_web::routes());
    // Boxed: the boot future is about 26 KB, over clippy's `large_futures`
    // limit for a future held on the stack.
    Box::pin(app.run()).await;
}
