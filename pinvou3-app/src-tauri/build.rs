fn main() {
    // Bundle system prompt and security hook changes must invalidate the
    // extracted immutable bundle on existing installations.
    let mut hashed = Vec::new();
    for file in [
        "resources/common/bundle/instructions-shared.md",
        "resources/common/bundle/instructions-work.md",
        "resources/common/bundle/instructions-work-bound.md",
        "resources/common/bundle/instructions-code.md",
        "resources/common/bundle/deny_sensitive_paths.sh",
    ] {
        println!("cargo:rerun-if-changed={file}");
        hashed.extend(std::fs::read(file).unwrap_or_else(|_| panic!("{file} must exist")));
    }
    println!(
        "cargo:rustc-env=BUNDLE_INSTRUCTIONS_HASH={:016x}",
        fnv1a_64(&hashed)
    );
    tauri_build::build();

    // ScreenCaptureKit.framework only ships on macOS 12.3+, but the app
    // declares minimumSystemVersion 11.0. The framework dependency must be
    // weak so dyld skips it on older systems instead of refusing to launch;
    // the capture path gates on the runtime OS version and falls back to
    // xcap/CGWindowList there (see computer_use/platform/screen_capture_kit.rs).
    // The bare `rustc-link-arg` instruction already applies to bins, tests
    // and cdylibs; a bins/tests loop on top would pass the flag twice.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-weak_framework");
        println!("cargo:rustc-link-arg=ScreenCaptureKit");
    }

    // Windows test-resource note (2026-12-11, tauri-build 2.8): 2.7 linked the
    // Common Controls manifest resource into binaries only, so this script used
    // to re-archive the generated resource for a cfg(test) #[link] in
    // src/lib.rs. tauri-build 2.8 switched to embed-resource's
    // compile_for_everything (cargo:rustc-link-arg, every artifact including
    // test harnesses) precisely so test binaries get the manifest; keeping the
    // archive would put two resource objects on the test link line and lld-link
    // rejects that ("more than one resource obj file"). The workaround is gone
    // (see windows_rust_test_manifest_contract.test.js, which pins its absence);
    // tauri-build alone supplies the resource. A toolchain downgrade below
    // tauri-build 2.8 must consciously restore the old archiver and flip that
    // contract back.
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}
