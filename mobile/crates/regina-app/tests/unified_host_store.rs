//! Integration tests for the unified host store (`core_hosts`) shared between
//! `regina-app` and `regina-core`.

use regina_app::core_hosts::{
    CoreMachineRec, merge_app_hosts_into_core, read_store, store_path, sync_remove_from_core, sync_rename_to_core,
    sync_upsert_to_core, write_store_atomic,
};
use regina_app::mock::MockBackend;
use regina_app::pairing::PairingInfo;
use regina_app::AppCore;
use serde_json::json;
use std::path::PathBuf;

const PIN: &str = "5c1b7f0e2a9d4c3b8e6f1a0d9c8b7a6f5e4d3c2b1a09f8e7d6c5b4a392817060";
const TOKEN: &str = "unified-store-secret-token-0123456789abcdef";

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("regina-app-unified-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn migration_merges_legacy_hosts_and_machines_without_loss_or_duplicates() {
    let state = scratch("migrate");
    let path = store_path(&state);

    // 1. Existing regina-core machines.json has vm-ft and vm-0xbow.
    let existing = vec![
        CoreMachineRec {
            name: "vm-ft".into(),
            target: "pe@vm-ft".into(),
            id: "core-vm-ft".into(),
            ..Default::default()
        },
        CoreMachineRec {
            name: "vm-0xbow".into(),
            target: "pe@vm-0xbow".into(),
            id: "core-0xbow".into(),
            ..Default::default()
        },
    ];
    write_store_atomic(&path, &existing).unwrap();

    // 2. Existing desktop app has hosts.json + keychain secrets with "This computer" + "louisxivbien".
    let legacy_hosts_json = json!({
        "version": 1,
        "next_id": 3,
        "hosts": [
            {
                "id": "h1",
                "name": "This computer",
                "address": "",
                "port": 0,
                "local_socket": "/run/user/1000/regina-core/default.sock"
            },
            {
                "id": "h2",
                "name": "louisxivbien",
                "address": "192.168.0.7",
                "port": 4433,
                "quic_candidates": ["192.168.0.7:4433"],
                "tcp_address": "192.168.0.7:4434",
                "core_id": "core-louis"
            }
        ]
    })
    .to_string();
    let legacy_secrets_json = json!({
        "h2": { "token": TOKEN, "cert": PIN }
    })
    .to_string();

    let mut app = AppCore::new(Box::new(MockBackend::default()));
    app.load(Some(&legacy_hosts_json), Some(&legacy_secrets_json));

    // 3. Merge app hosts into regina-core's machines.json and reconcile back.
    let current = read_store(&path).unwrap();
    let (merged, changed) = merge_app_hosts_into_core(current, app.paired());
    assert!(changed);
    write_store_atomic(&path, &merged).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(!state.join("machines.json.tmp").exists());

    // Reconcile into AppCore: app now has This computer + louisxivbien + vm-ft + vm-0xbow!
    let synced = read_store(&path).unwrap();
    assert_eq!(synced.len(), 3, "machines.json has vm-ft, vm-0xbow, louisxivbien (no local socket)");
    assert!(app.sync_from_core_machines(&synced));
    let names: Vec<&str> = app.paired().iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, vec!["This computer", "louisxivbien", "vm-ft", "vm-0xbow"]);

    // Token preserved in louisxivbien and NEVER leaked in hosts_file() or Debug.
    let louis = app.paired().iter().find(|h| h.name == "louisxivbien").unwrap();
    assert_eq!(louis.token, TOKEN);
    assert_eq!(louis.cert_sha256, PIN);
    assert!(!app.hosts_file().contains(TOKEN), "hosts_file() leaked token");
    assert!(!format!("{louis:?}").contains(TOKEN), "HostConfig Debug leaked token");
    assert!(!format!("{synced:?}").contains(TOKEN), "CoreMachineRec Debug leaked token");

    // Re-running migration/reconcile is idempotent (zero duplicates).
    let (merged2, changed2) = merge_app_hosts_into_core(synced.clone(), app.paired());
    assert!(!changed2);
    assert_eq!(merged2.len(), 3);
    assert!(!app.sync_from_core_machines(&merged2));

    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn bidirectional_add_rename_remove_stays_in_sync() {
    let state = scratch("bidir");
    let path = store_path(&state);
    let mut app = AppCore::new(Box::new(MockBackend::default()));
    app.load(None, None);

    // 1. Pair a host in the app -> syncs to regina-core's machines.json.
    let outcome = app
        .pair(
            PairingInfo {
                name: "studio".into(),
                address: "192.168.0.9".into(),
                port: 4433,
                cert_sha256: PIN.into(),
                token: TOKEN.into(),
                tcp_address: "192.168.0.9:4434".into(),
                quic: vec!["192.168.0.9:4433".into()],
                tcp: vec!["192.168.0.9:4434".into()],
                core_id: "core-studio".into(),
            },
            false,
        )
        .unwrap();
    let studio_id = match outcome {
        regina_app::core::PairOutcome::Added(id) => id,
        other => panic!("expected Added, got {other:?}"),
    };
    let studio = app.paired().iter().find(|h| h.id == studio_id).unwrap().clone();
    sync_upsert_to_core(&state, None, &studio, false).unwrap();

    let on_disk = read_store(&path).unwrap();
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].name, "studio");
    assert_eq!(on_disk[0].quic_addr.as_deref(), Some("192.168.0.9:4433"));
    assert_eq!(on_disk[0].quic_token.as_deref(), Some(TOKEN));

    // 2. Rename in app -> updated in machines.json.
    app.rename_host(&studio_id, "studio-main").unwrap();
    let renamed = app.paired().iter().find(|h| h.id == studio_id).unwrap().clone();
    sync_rename_to_core(&state, None, "studio", &renamed).unwrap();
    assert_eq!(read_store(&path).unwrap()[0].name, "studio-main");

    // 3. Simulate `rgn machine add` adding another machine directly to machines.json.
    let mut disk = read_store(&path).unwrap();
    disk.push(CoreMachineRec {
        name: "buildbox".into(),
        target: "pe@buildbox".into(),
        id: "core-build".into(),
        ..Default::default()
    });
    write_store_atomic(&path, &disk).unwrap();

    // App reconciles from machines.json -> sees buildbox immediately.
    assert!(app.sync_from_core_machines(&read_store(&path).unwrap()));
    assert!(app.paired().iter().any(|h| h.name == "buildbox" && h.ssh_target == "pe@buildbox"));

    // 4. Remove studio-main from app -> removed from machines.json.
    app.remove_host(&studio_id).unwrap();
    sync_remove_from_core(&state, None, &renamed).unwrap();
    let after_rm = read_store(&path).unwrap();
    assert_eq!(after_rm.len(), 1);
    assert_eq!(after_rm[0].name, "buildbox");

    // 5. Simulate `rgn machine rm buildbox` -> AppCore drops buildbox on reconcile.
    write_store_atomic(&path, &[]).unwrap();
    assert!(app.sync_from_core_machines(&read_store(&path).unwrap()));
    assert!(app.paired().is_empty());

    let _ = std::fs::remove_dir_all(&state);
}
