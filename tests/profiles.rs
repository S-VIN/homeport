//! Settings of every released version import into this one: its migration
//! scripts bring each file in `tests/profiles/<version>.sqlite3` up to date,
//! and every setting and list row reads (AGENTS.md → «Совместимость»).
//!
//! At a release: `cargo test --test profiles -- --ignored`, then commit the
//! new `tests/profiles/<version>.sqlite3`.
use homeport_kernel::Host;
use std::path::{Path, PathBuf};

fn profiles() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profiles")
}

/// presets/client.sql, every plugin on, and tests/profiles/fill.sql.
async fn filled(dir: &Path) -> std::sync::Arc<Host> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut preset = std::fs::read_to_string(root.join("presets/client.sql")).unwrap();
    for p in homeport::catalog().iter().filter(|p| p.supported()) {
        preset += &format!(
            "INSERT OR REPLACE INTO kernel_plugins (id, enabled) VALUES ('{}', 1);\n",
            p.id
        );
    }
    preset += &std::fs::read_to_string(profiles().join("fill.sql")).unwrap();
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), preset).unwrap();
    Host::start_from(homeport::catalog(), dir, Some(file.path()))
        .await
        .unwrap()
}

/// Import strictly (an unreadable setting or row refuses the file) into a new
/// installation, then start with it.
async fn import(name: &str, bytes: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(homeport::catalog(), dir.path()).await.unwrap();
    let config = host
        .prepare_import(name.into(), bytes)
        .unwrap_or_else(|e| panic!("{name}: {}", e.message));
    host.import_configuration(config)
        .await
        .unwrap_or_else(|e| panic!("{name}: {}", e.message));
    let k = host.kernel();
    let snapshot = k.snapshot();
    assert!(
        !snapshot.get(&plugin_routing::RULES).is_empty(),
        "{name}: rules"
    );
    assert!(
        !snapshot.get(&plugin_dns::HOSTS).is_empty(),
        "{name}: DNS hosts"
    );
    assert!(
        !snapshot.get(&plugin_install_to_server::SERVERS).is_empty(),
        "{name}: servers to install to"
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_of_every_release_import() {
    let mut files: Vec<_> = std::fs::read_dir(profiles())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sqlite3"))
        .collect();
    files.sort();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        import(&name, &std::fs::read(&file).unwrap()).await;
    }
    // The profile of this version, as the next release will keep it.
    let dir = tempfile::tempdir().unwrap();
    let host = filled(dir.path()).await;
    let bytes = host.export_configuration().unwrap();
    host.shutdown().await;
    import("this version", &bytes).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run at a release"]
async fn write_the_profile_of_this_release() {
    let dir = tempfile::tempdir().unwrap();
    let host = filled(dir.path()).await;
    let file = profiles().join(format!("{}.sqlite3", env!("CARGO_PKG_VERSION")));
    host.export_configuration_to(&file).unwrap();
    host.shutdown().await;
}
