//! `eucli-release-cli` — business-agnostic GitHub Release publishing and
//! static JSON index repository management built on the `gh` CLI.

pub mod cli;
pub mod common;
pub mod config;
pub mod error;
pub mod gh;
pub mod index;
pub mod ops;
