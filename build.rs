// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const NTGCALLS_VERSION: &str = "3.0.7";

/// Largest release zip is about 133 MB (windows); this only stops a runaway download.
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// SHA-256 of `ntgcalls.<asset>-static_libs.zip` for NTGCALLS_VERSION.
/// Update this table together with NTGCALLS_VERSION.
const NTGCALLS_SHA256: [(&str, &str); 6] = [
    (
        "linux-x86_64",
        "8b4b2d1421780f626b231e607134d9bfe752211ea7bbf753b4cd259223727d01",
    ),
    (
        "linux-arm64",
        "d60d9a6c971b4e18d490a23b69e0a3294fe2b70620657bfecc28dae38883224d",
    ),
    (
        "muslinux-x86_64",
        "23a881f713cf529c06e0c96da3e1e90990c56a6cf26a827883de78ae02d3a6b5",
    ),
    (
        "muslinux-arm64",
        "2f055a6bd567d6cb9ceef0c65449619d72c8e91d70ab74514acdc88000f57162",
    ),
    (
        "macos-arm64",
        "9776715b22f810b13c57a43757ceae562c62779c54e8b683a5d36c0ce52f2140",
    ),
    (
        "windows-x86_64",
        "f2367a3ab9cbe845608fb701cd854b17255edeadbedafb9cb59353d8721d502e",
    ),
];

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn platform_asset_name() -> Option<&'static str> {
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let libc = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    match (os.as_str(), arch.as_str(), libc.as_str()) {
        ("linux", "x86_64", "musl") => Some("muslinux-x86_64"),
        ("linux", "aarch64", "musl") => Some("muslinux-arm64"),
        ("linux", "x86_64", _) => Some("linux-x86_64"),
        ("linux", "aarch64", _) => Some("linux-arm64"),
        ("macos", _, _) => Some("macos-arm64"),
        ("windows", "x86_64", _) => Some("windows-x86_64"),
        _ => None,
    }
}

fn resolve_ntgcalls(manifest_dir: &Path, out_dir: &Path) -> (PathBuf, PathBuf) {
    if let (Ok(lib_dir), Ok(inc_dir)) = (
        env::var("NTGCALLS_LIB_DIR"),
        env::var("NTGCALLS_INCLUDE_DIR"),
    ) {
        return (PathBuf::from(lib_dir), PathBuf::from(inc_dir));
    }

    let local_static = manifest_dir.join("cpp/ntgcalls/static-output");
    if local_static.join("lib").is_dir() && local_static.join("include").is_dir() {
        return (local_static.join("lib"), local_static.join("include"));
    }

    let submodule_dir = manifest_dir.join("cpp/ntgcalls");
    if env::var("BUILD_NTGCALLS_FROM_SOURCE").as_deref() == Ok("1")
        && submodule_dir.join("CMakeLists.txt").is_file()
    {
        let _dst = cmake::Config::new(&submodule_dir)
            .define("STATIC_BUILD", "ON")
            .define("BINDING", "c")
            .build_target("ntgcalls-native")
            .build();
        let built_static = submodule_dir.join("static-output");
        if built_static.join("lib").is_dir() && built_static.join("include").is_dir() {
            return (built_static.join("lib"), built_static.join("include"));
        }
    }

    let prebuilt_dir = out_dir.join("ntgcalls-prebuilt");
    if !prebuilt_dir.join("lib").is_dir() {
        let asset = platform_asset_name().expect("unsupported target platform for ntgcalls");
        let url = format!(
            "https://github.com/pytgcalls/ntgcalls/releases/download/v{NTGCALLS_VERSION}/ntgcalls.{asset}-static_libs.zip"
        );
        let bytes = ureq::get(&url)
            .call()
            .unwrap_or_else(|e| panic!("failed to download ntgcalls static archive {url}: {e}"))
            .into_body()
            .into_with_config()
            .limit(MAX_ARCHIVE_BYTES)
            .read_to_vec()
            .expect("read ntgcalls release archive");
        let expected = NTGCALLS_SHA256
            .iter()
            .find(|(name, _)| *name == asset)
            .map(|(_, hash)| *hash)
            .unwrap_or_else(|| panic!("no pinned SHA-256 for ntgcalls asset {asset}"));
        let actual = sha256_hex(&bytes);
        assert!(
            actual == expected,
            "ntgcalls archive {url} has SHA-256 {actual}, expected {expected}; \
             refusing to build with an unverified native library"
        );
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("open ntgcalls zip");
        fs::create_dir_all(&prebuilt_dir).expect("create ntgcalls prebuilt dir");
        archive
            .extract(&prebuilt_dir)
            .expect("extract ntgcalls archive");
    }

    (prebuilt_dir.join("lib"), prebuilt_dir.join("include"))
}

fn main() {
    println!("cargo:rerun-if-changed=cpp/wrapper.h");
    println!("cargo:rerun-if-changed=cpp/wrapper.cpp");
    println!("cargo:rerun-if-env-changed=NTGCALLS_LIB_DIR");
    println!("cargo:rerun-if-env-changed=NTGCALLS_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=BUILD_NTGCALLS_FROM_SOURCE");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let (lib_dir, include_dir) = resolve_ntgcalls(&manifest_dir, &out_dir);

    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file(manifest_dir.join("cpp/wrapper.cpp"))
        .include(manifest_dir.join("cpp"))
        .include(&include_dir)
        .warnings(false)
        .compile("ferrix_wrapper");

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=ntgcalls");

    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            for lib in ["stdc++", "m", "z", "resolv"] {
                println!("cargo:rustc-link-lib=dylib={lib}");
            }
        }
        Ok("macos") => {
            println!("cargo:rustc-link-lib=dylib=c++");
            println!("cargo:rustc-link-lib=dylib=z");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=CoreFoundation");
        }
        Ok("windows") => {
            for lib in [
                "winmm",
                "ws2_32",
                "strmiids",
                "dmoguids",
                "iphlpapi",
                "msdmo",
                "secur32",
                "wmcodecdspuuid",
                "d3d11",
                "dxgi",
                "dwmapi",
                "shcore",
                "bcrypt",
                "ntdll",
                "crypt32",
                "userenv",
                "gdi32",
                "user32",
            ] {
                println!("cargo:rustc-link-lib=dylib={lib}");
            }
        }
        _ => {}
    }

    let bindings = bindgen::Builder::default()
        .header(manifest_dir.join("cpp/wrapper.h").to_string_lossy())
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        // Nobody reads the generated file, and this needs neither `rustfmt` nor `prettyplease`.
        .formatter(bindgen::Formatter::None)
        .allowlist_function("fb_ntg_.*")
        .allowlist_type("fb_ntg_.*")
        .allowlist_type("fb_.*_cb")
        .generate()
        .expect("unable to generate bindings for cpp/wrapper.h");

    bindings
        .write_to_file(out_dir.join("bindings.rs"))
        .expect("couldn't write bindings.rs");
}
