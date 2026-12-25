//! The Rust versions of Shadowroom's heaviest loops: the eye network
//! interpreter, the preview resizers and the preview cache format. Blood
//! kernels replace them where they can, and the tests compare the two.
//!
//! They live in their own crate so development and test builds can optimize
//! them while the application itself compiles quickly without optimization.
//! Nothing here may be generic across the crate boundary: such code would be
//! compiled, unoptimized, in the caller.
pub mod net;
pub mod packed;
pub mod resize;
