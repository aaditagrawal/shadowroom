//! Links the Blood pixel kernels when the `blood` feature is on.
//! `scripts/build-kernels.sh` compiles `kernels/` into the library first.
use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(blood_kernels)");
    println!("cargo:rerun-if-env-changed=SHADOWROOM_KERNELS_DIR");
    if env::var_os("CARGO_FEATURE_BLOOD").is_none() {
        return;
    }
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let target = env::var("TARGET").unwrap();
    let directory = env::var_os("SHADOWROOM_KERNELS_DIR")
        .map_or_else(|| root.join(".local/kernels").join(&target), PathBuf::from);
    let library = directory.join("libshadowroom_kernels.a");
    println!("cargo:rerun-if-changed={}", library.display());
    assert!(
        library.is_file(),
        "{} is missing. Run scripts/build-kernels.sh, or build without the `blood` feature.",
        library.display()
    );
    println!("cargo:rustc-link-search=native={}", directory.display());
    println!("cargo:rustc-link-lib=static=shadowroom_kernels");
    println!("cargo:rustc-link-lib=m");
    println!("cargo:rustc-cfg=blood_kernels");
}
