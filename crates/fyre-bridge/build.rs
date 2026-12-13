use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set by Cargo"),
    );
    let target_os =
        env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS must be set by Cargo");
    let target_arch =
        env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH must be set by Cargo");

    let platform_dir = match (target_os.as_str(), target_arch.as_str()) {
        ("macos", "aarch64") => "macos-arm64",
        ("macos", "x86_64") => "macos-x86_64",
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        (os, arch) => panic!(
            "Unsupported target platform `{os}-{arch}` for vendored libcrane_mock.a \
             (supported: macos-arm64, macos-x86_64, linux-x86_64, linux-aarch64)"
        ),
    };

    let vendor_dir = manifest_dir
        .join("..")
        .join("..")
        .join("third_party")
        .join("crane-mock");
    let lib_dir = vendor_dir.join("native").join(platform_dir);
    let lib_path = lib_dir.join("libcrane_mock.a");

    assert!(
        lib_path.exists(),
        "Missing vendored static library at {}. Run ./scripts/sync-crane-mock.sh to sync.",
        lib_path.display()
    );

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=crane_mock");
    println!(
        "cargo:rerun-if-changed={}",
        vendor_dir.join("include").join("crane_mock.h").display()
    );
    println!("cargo:rerun-if-changed={}", lib_path.display());
}
