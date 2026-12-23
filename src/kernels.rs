//! Shadowroom's functional core written in Blood (`kernels/`), linked as a C library.
//!
//! Each submodule wraps one folder of `kernels/`. Callers keep a Rust
//! implementation and use it when a kernel is absent, the CPU lacks the
//! instructions it was built for, or the kernel fails: an exported Blood
//! function returns zero after a failed run-time check instead of unwinding
//! into Rust. Both sides must produce the same result.
//!
//! Only functions without side effects belong here. A failed check skips
//! Blood's own cleanup, so nothing that owns a file, lock or transaction may
//! run inside a kernel.

use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) mod cachepng;
pub(crate) mod catalog;
pub(crate) mod codecs;
/// Public because the views live in the application binary.
pub mod desktop;
pub(crate) mod eyes;
pub(crate) mod files;
pub(crate) mod ingest;
pub(crate) mod jpeg;
pub(crate) mod pixels;
pub(crate) mod services;

/// Declares exported Blood functions. Builds without the library get stand-ins
/// that fail, so wrappers need no conditional compilation.
macro_rules! blood {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> i32;)*) => {
        #[cfg(blood_kernels)]
        unsafe extern "C" { $($(#[$doc])* fn $name($($arg: $ty),*) -> i32;)* }
        $(
            #[cfg(not(blood_kernels))]
            #[allow(clippy::too_many_arguments)]
            unsafe fn $name($(_: $ty),*) -> i32 { 0 }
        )*
    };
}
pub(crate) use blood;

/// Failures after which a kernel stays off until the next launch. One odd
/// photo should not disable it, but a broken kernel should not run (and leak
/// its working memory) for every photo.
const FAILURE_LIMIT: u32 = 3;

/// One exported function and how often it has failed.
pub(crate) struct Kernel {
    name: &'static str,
    failures: AtomicU32,
}

impl Kernel {
    pub(crate) const fn new(name: &'static str) -> Self {
        Self {
            name,
            failures: AtomicU32::new(0),
        }
    }

    /// Runs `call` and returns its positive result. `None` means "use Rust":
    /// the kernels are unavailable, or this one failed. Treat its output
    /// buffers as garbage then. Tests panic on a failure instead, because the
    /// fallback would hide it.
    pub(crate) fn run(&self, call: impl FnOnce() -> i32) -> Option<i32> {
        if !available() || self.failures.load(Ordering::Relaxed) >= FAILURE_LIMIT {
            return None;
        }
        let code = call();
        if code > 0 {
            return Some(code);
        }
        #[cfg(test)]
        if REFUSING.get() {
            return None;
        }
        #[cfg(test)]
        panic!(
            "Blood kernel {} failed (result {code}, trap {})",
            self.name,
            last_trap()
        );
        #[cfg(not(test))]
        self.failed(code)
    }

    #[cfg(not(test))]
    fn failed(&self, code: i32) -> Option<i32> {
        let failures = self.failures.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "Blood kernel {} failed (result {code}, trap {}); using Rust{}",
            self.name,
            last_trap(),
            if failures >= FAILURE_LIMIT {
                " from now on"
            } else {
                ""
            }
        );
        None
    }
}

fn last_trap() -> i32 {
    #[cfg(blood_kernels)]
    {
        unsafe extern "C" {
            fn blood_last_trap_code() -> i32;
        }
        // SAFETY: reads a thread-local integer.
        unsafe { blood_last_trap_code() }
    }
    #[cfg(not(blood_kernels))]
    0
}

/// Whether the kernels are linked and this CPU can run them.
/// `SHADOWROOM_BLOOD=0` keeps every caller on its Rust implementation.
pub fn available() -> bool {
    #[cfg(test)]
    if OFF.get() {
        return false;
    }
    #[cfg(blood_kernels)]
    {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            std::env::var_os("SHADOWROOM_BLOOD").is_none_or(|value| value != "0") && cpu()
        })
    }
    #[cfg(not(blood_kernels))]
    false
}

#[cfg(test)]
thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static REFUSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `call`, which gives kernels arguments they must refuse.
#[cfg(test)]
pub(crate) fn refusing<T>(call: impl FnOnce() -> T) -> T {
    REFUSING.set(true);
    let result = call();
    REFUSING.set(false);
    result
}

/// Runs `call` with this thread's callers on their Rust implementations.
#[cfg(test)]
pub(crate) fn in_rust<T>(call: impl FnOnce() -> T) -> T {
    let before = OFF.replace(true);
    let result = call();
    OFF.set(before);
    result
}

/// Blood compiles for x86-64-v3; the app itself supports older CPUs.
#[cfg(all(blood_kernels, target_arch = "x86_64"))]
fn cpu() -> bool {
    use std::arch::is_x86_feature_detected as has;
    has!("avx2")
        && has!("bmi1")
        && has!("bmi2")
        && has!("f16c")
        && has!("fma")
        && has!("lzcnt")
        && has!("movbe")
        && has!("popcnt")
}

/// Every Apple silicon Mac qualifies. Linux needs Armv8.2 with dot products.
#[cfg(all(blood_kernels, target_arch = "aarch64"))]
fn cpu() -> bool {
    use std::arch::is_aarch64_feature_detected as has;
    has!("dotprod") && has!("lse")
}
