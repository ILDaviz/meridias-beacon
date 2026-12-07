#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]
//! Binary entrypoint for the `blog-api` Laravel Rust + Lighthouse server and Artisan CLI.

use std::process::ExitCode;

fn main() -> ExitCode {
    blog_api::app::configure().run()
}
