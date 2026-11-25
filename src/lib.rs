//! `eucli-release-cli` — multi-target GitHub Release publishing and static
//! JSON catalog repository management built on the `gh` CLI.

pub mod catalog;
pub mod cli;
pub mod common;
pub mod config;
pub mod deps;
pub mod error;
pub mod gh;
pub mod manifest;
pub mod ops;
pub mod packager;
pub mod verify;
