fn main() {
    println!("cargo:rerun-if-changed=../Cargo.toml");
    println!("cargo:rerun-if-env-changed=HOPSENSE_UPDATER_PUBLIC_KEY");
    let manifest: toml::Value =
        toml::from_str(&std::fs::read_to_string("../Cargo.toml").unwrap()).unwrap();
    let version = manifest["workspace"]["package"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        version,
        std::env::var("CARGO_PKG_VERSION").unwrap(),
        "bump the updater with the agent"
    );
    let key = std::env::var("HOPSENSE_UPDATER_PUBLIC_KEY").unwrap_or_default();
    let key = key.trim();
    assert!(
        !key.contains(['\n', '\r']),
        "use the base64 Tauri public key, on one line"
    );
    println!("cargo:rustc-env=HOPSENSE_UPDATER_PUBLIC_KEY={key}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        tauri_build::build();
    }
}
