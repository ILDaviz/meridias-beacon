#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]
//! Runnable HTTP server entrypoint for the `lighthouse-rust` Blog API example.

use std::process::ExitCode;

use blog_api::{configure_blog_app, seed_sample_data_on, setup_database_on};
use laravel::db::DatabaseManager;

fn main() -> ExitCode {
    configure_blog_app()
        .booted(|container| async move {
            let db = container.resolve::<DatabaseManager>().await?;
            setup_database_on(&db).await?;
            let _ = seed_sample_data_on(&db).await?;
            Ok::<(), laravel::Error>(())
        })
        .run()
}
