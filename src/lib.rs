//! What the providers share, and the system provider's own readings.
pub mod provider;

// FreeBSD has only the volume provider so far.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod system;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use system::Sampler;
