// Compile the native icon and Explorer version info with the installed SDK.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-env-changed=FLASHRAW_CAMERA_DB");
    println!("cargo:rerun-if-changed=assets/cameras.json");
    let configured = env::var_os("FLASHRAW_CAMERA_DB")
        .map(PathBuf::from)
        .and_then(|p| p.canonicalize().ok());
    assert_eq!(
        configured,
        Some(PathBuf::from("assets/cameras.json").canonicalize().unwrap()),
        "Build from the checkout root so Cargo uses Noir's camera database"
    );
    println!("cargo:rerun-if-changed=assets/noir.rc");
    println!("cargo:rerun-if-changed=assets/noir.ico");
    println!("cargo:rerun-if-env-changed=RC");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let res = out.join("noir.res");
    let version = env!("CARGO_PKG_VERSION");
    // Windows numeric version fields cannot contain a SemVer prerelease.
    let numeric = format!(
        "{},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
    );
    let rc = out.join("noir.rc");
    let template = std::fs::read_to_string("assets/noir.rc").unwrap();
    std::fs::write(
        &rc,
        template
            .replace("@VERSION@", version)
            .replace("@NUMERIC@", &numeric),
    )
    .unwrap();
    let compiler = env::var_os("RC")
        .map(PathBuf::from)
        .or_else(|| {
            let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
            sdk.read_dir()
                .ok()?
                .flatten()
                .map(|dir| dir.path().join("x64/rc.exe"))
                .filter(|file| file.is_file())
                .max()
        })
        .unwrap_or_else(|| "rc.exe".into());
    let status = Command::new(compiler)
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg(&rc)
        .status()
        .expect("Install Windows SDK or set RC to rc.exe");
    assert!(status.success(), "Resource compiler failed");
    println!("cargo:rustc-link-arg-bin=noir={}", res.display());
}
