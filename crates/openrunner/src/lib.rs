//! `OpenRunner`: a self-hosted runner for GitHub Actions that serves many
//! registrations from one process.

pub mod config;
pub mod files;
pub mod jit;
pub mod registration;
pub mod registrations;
