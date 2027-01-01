//! Picchio: a web browser as a private service in your own cloud account, built on Rondine.
//!
//! This crate says what a run is ([`Plan`]) and what it returns ([`Report`]). `picchio-runner` does the work in Chrome.
//! See `DESIGN.md` at the root of the repository.

mod plan;
mod report;

pub use plan::*;
pub use report::*;
