//! The Windows system calls of the project.
//!
//! The rules for what the calls return are plain functions that every system
//! compiles and tests. The calls themselves exist on Windows only.

#[cfg(windows)]
pub mod console;
#[cfg(windows)]
pub mod dirs;
#[cfg(windows)]
pub mod disk;
pub mod environment;
#[cfg(windows)]
pub mod host;
#[cfg(windows)]
pub mod identity;
#[cfg(windows)]
pub mod junction;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod process;
#[cfg(windows)]
pub mod protect;
pub mod readers;
#[cfg(windows)]
pub mod security;
#[cfg(windows)]
pub mod service;
#[cfg(test)]
#[cfg(windows)]
mod test_service;
pub mod tree;
