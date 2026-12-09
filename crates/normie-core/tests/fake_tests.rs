use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use std::path::PathBuf;

#[test]
fn seed_fake_store_populates_empty_store_and_is_idempotent() {
    let path: PathBuf =
        std::env::temp_dir().join(format!("normie-fake-test-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);

    let store = Store::open(&path).unwrap();
    let seeded = seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();
    assert!(seeded);

    let rows = store.unified_inbox(100).unwrap();
    assert!(
        rows.len() >= 10,
        "expected >= 10 fake threads, got {}",
        rows.len()
    );
    assert!(rows.iter().any(|r| r.unread));
    assert!(rows.iter().any(|r| r.tags.newsletter));
    assert!(rows.iter().any(|r| r.count > 1));
    assert_eq!(rows[0].subject, "The Normie Weekly");

    // Second call must be a no-op when accounts already exist
    let seeded_again = seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();
    assert!(!seeded_again);
    let rows_after = store.unified_inbox(100).unwrap();
    assert_eq!(rows_after.len(), rows.len());

    store.close().unwrap();
    let s = path.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{s}-wal"));
    let _ = std::fs::remove_file(format!("{s}-shm"));
}
