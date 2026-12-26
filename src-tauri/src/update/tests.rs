use super::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;

fn signer() -> SigningKey {
    SigningKey::generate(&mut rand::rngs::OsRng)
}

fn source(signer: &SigningKey) -> Source<'static> {
    Source::new(
        "example/project",
        &STANDARD.encode(signer.verifying_key().to_bytes()),
    )
    .unwrap()
}

fn signed(key: &SigningKey, version: &str) -> Vec<u8> {
    signed_assets(key, version, json!({}))
}

fn signed_assets(key: &SigningKey, version: &str, files: serde_json::Value) -> Vec<u8> {
    let content =
        json!({"schema":1, "repository":"example/project", "version":version, "files":files})
            .to_string();
    let signature = key.sign(content.as_bytes());
    json!({"signed":content, "signature":STANDARD.encode(signature.to_bytes())})
        .to_string()
        .into_bytes()
}

#[test]
fn green_dot_requires_signed_newer_release_with_a_valid_matching_asset() {
    let key = signer();
    let src = source(&key);
    let package = || Package::Deb("amd64");
    let name = package().filename("1.3.0");
    let offer = |files| {
        let data = signed_assets(&key, "1.3.0", files);
        let manifest = src.verify(&data, "1.2.0").unwrap().unwrap();
        select_release(manifest, package(), PathBuf::from("test-app"))
    };
    assert!(offer(json!({})).is_err());
    assert!(offer(json!({(name.clone()):{"size":0,"sha256":"00".repeat(32)}})).is_err());
    assert!(offer(json!({(name.clone()):{"size":1,"sha256":"invalid"}})).is_err());
    let ready = || offer(json!({(name.clone()):{"size":1,"sha256":"00".repeat(32)}})).unwrap();
    let mut state = Updates::default();
    assert!(state.take_offer().is_none());
    state.accept_probe(Some(ready()));
    assert!(state.offer.is_some());
    let update = state.take_offer().unwrap();
    assert_eq!(
        update.url,
        format!("https://github.com/example/project/releases/download/v1.3.0/{name}")
    );
    state.accept_probe(Some(ready()));
    assert!(state.take_offer().is_none());
    state.finish(update, false);
    let retry = state.take_offer().unwrap();
    state.finish(retry, true);
    state.accept_probe(Some(ready()));
    assert!(state.offer.is_none());
}

#[test]
fn only_newer_stable_releases() {
    let key = signer();
    let src = source(&key);
    for version in ["1.9.9", "1.10.0"] {
        assert!(src
            .verify(&signed(&key, version), "1.10.0")
            .unwrap()
            .is_none());
    }
    assert!(src
        .verify(&signed(&key, "1.10.0"), "1.9.0")
        .unwrap()
        .is_some());
    for version in ["2.0.0-rc.1", "2.0.0+build", "2.0", "../other"] {
        assert!(src.verify(&signed(&key, version), "1.0.0").is_err());
    }
}

#[test]
fn source_and_signature_are_required() {
    let key = signer();
    let mut src = source(&key);
    let valid = signed(&key, "2.0.0");
    let changed = String::from_utf8(valid.clone())
        .unwrap()
        .replace("2.0.0", "3.0.0");
    assert!(src.verify(changed.as_bytes(), CURRENT).is_err());
    assert!(src.verify(&signed(&signer(), "2.0.0"), CURRENT).is_err());
    assert!(src.verify(b"{}", CURRENT).is_err());
    src.repository = "another/project";
    assert!(src.verify(&valid, CURRENT).is_err());
    let public = STANDARD.encode(key.verifying_key().to_bytes());
    for bad in [
        "",
        "../repo",
        "owner/..",
        "owner/repo/releases",
        "owner/repo?other",
    ] {
        assert!(Source::new(bad, &public).is_err());
    }
    assert!(Source::new("example/project", "invalid").is_err());
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires Python 3 and OpenSSL 3; run in release CI"]
async fn openssl_publisher_matches_client() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let pem = tmp.path().join("test.pem");
    let invoke = |action: &str, path: &Path| {
        let mut cmd = std::process::Command::new("python3");
        cmd.arg(root.join("scripts/release.py"))
            .arg(action)
            .arg(path);
        cmd
    };
    let output = invoke("keygen", &pem).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let key = stdout
        .trim()
        .strip_prefix("SYNCWAVE_UPDATE_PUBLIC_KEY=")
        .unwrap();
    let folder = tmp.path().join("packages");
    std::fs::create_dir(&folder).unwrap();
    let packages = [
        Package::Deb("amd64"),
        Package::Rpm("x86_64"),
        Package::Windows,
        Package::Portable,
        Package::Dmg("arm64"),
    ];
    for package in &packages {
        std::fs::write(folder.join(package.filename(CURRENT)), b"release fixture").unwrap();
    }
    let mut sign = invoke("sign", &folder);
    sign.env("SYNCWAVE_UPDATE_REPO", "example/project")
        .env_remove("SYNCWAVE_SKIP_MACOS")
        .env("GITHUB_REF_NAME", format!("v{CURRENT}"))
        .env("SYNCWAVE_UPDATE_PUBLIC_KEY", key)
        .env(
            "SYNCWAVE_UPDATE_PRIVATE_KEY",
            std::fs::read_to_string(pem).unwrap(),
        );
    let rpm = folder.join(Package::Rpm("x86_64").filename(CURRENT));
    std::fs::remove_file(&rpm).unwrap();
    assert!(!sign.output().unwrap().status.success());
    assert!(!folder.join("update.json").exists());
    std::fs::write(rpm, b"rpm fixture").unwrap();
    assert!(sign.status().unwrap().success());
    let bytes = std::fs::read(folder.join("update.json")).unwrap();
    let src = Source::new("example/project", key).unwrap();
    let manifest = src.verify(&bytes, "0.0.0").unwrap().unwrap();
    assert_eq!(manifest.version, CURRENT);
    for package in packages {
        let name = package.filename(CURRENT);
        let asset = &manifest.files[&name];
        asset.validate().unwrap();
        asset.verify_file(&folder.join(name)).await.unwrap();
    }

    std::fs::remove_file(folder.join("update.json")).unwrap();
    std::fs::remove_file(folder.join("SHA256SUMS")).unwrap();
    let dmg = folder.join(Package::Dmg("arm64").filename(CURRENT));
    sign.env("SYNCWAVE_SKIP_MACOS", "true");
    assert!(!sign.output().unwrap().status.success());
    std::fs::remove_file(dmg).unwrap();
    sign.env_remove("SYNCWAVE_SKIP_MACOS");
    assert!(!sign.output().unwrap().status.success());
    sign.env("SYNCWAVE_SKIP_MACOS", "true");
    assert!(sign.status().unwrap().success());
    let bytes = std::fs::read(folder.join("update.json")).unwrap();
    let manifest = src.verify(&bytes, "0.0.0").unwrap().unwrap();
    assert_eq!(manifest.files.len(), 4);
    for package in [
        Package::Deb("amd64"),
        Package::Rpm("x86_64"),
        Package::Windows,
        Package::Portable,
    ] {
        let name = package.filename(CURRENT);
        manifest.files[&name]
            .verify_file(&folder.join(name))
            .await
            .unwrap();
    }
}

#[test]
fn package_names_match_build_scripts() {
    for (arch, rpm, expected) in [
        ("x86_64", false, "syncwave_1.2.3_amd64.deb"),
        ("aarch64", false, "syncwave_1.2.3_arm64.deb"),
        ("x86_64", true, "syncwave-1.2.3-1.x86_64.rpm"),
        ("aarch64", true, "syncwave-1.2.3-1.aarch64.rpm"),
    ] {
        let package = Package::linux(arch, rpm).unwrap();
        assert_eq!(package.filename("1.2.3"), expected);
        assert_eq!(
            package.linux_installer()[0],
            if rpm { "/usr/bin/rpm" } else { "/usr/bin/dpkg" }
        );
    }
    assert!(Package::linux("i686", true).is_err());
    for (os, arch, portable, expected) in [
        ("windows", "x86_64", false, "SyncWave_1.2.3_x64-setup.exe"),
        ("windows", "x86_64", true, "SyncWave_portable.exe"),
        ("macos", "aarch64", false, "SyncWave_1.2.3_arm64.dmg"),
        ("macos", "x86_64", false, "SyncWave_1.2.3_x86_64.dmg"),
    ] {
        assert_eq!(
            Package::target(os, arch, portable)
                .unwrap()
                .filename("1.2.3"),
            expected
        );
    }
    assert!(Package::target("windows", "aarch64", false).is_err());
}

#[tokio::test]
async fn refuses_truncation_oversize_and_replacement_before_install() {
    let mut asset = Asset {
        size: 5,
        sha256: hex_encode(&Sha256::digest(b"hello")),
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("package");
    std::fs::write(&path, b"hello").unwrap();
    asset.validate().unwrap();
    asset.verify_file(&path).await.unwrap();
    for bytes in ["hell", "hello!", "world"] {
        std::fs::write(&path, bytes).unwrap();
        assert!(asset.verify_file(&path).await.is_err());
    }
    asset.size = MAX_PACKAGE + 1;
    assert!(asset.validate().is_err());
    asset.size = 0;
    assert!(asset.validate().is_err());
}
