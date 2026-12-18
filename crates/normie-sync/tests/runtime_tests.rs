use normie_sync::runtime::{
    DEFAULT_SYNC_WORKER_THREADS, IOS_MAX_SYNC_WORKER_THREADS, SYNC_RUNTIME_THREAD_NAME,
    SyncRuntimeConfig, build_default_sync_runtime, build_sync_runtime,
    effective_worker_threads_for,
};

#[test]
fn runtime_config_defaults_and_caps_workers_on_ios() {
    let default_cfg = SyncRuntimeConfig::default();
    assert_eq!(default_cfg.worker_threads, DEFAULT_SYNC_WORKER_THREADS);
    assert_eq!(default_cfg.thread_name, SYNC_RUNTIME_THREAD_NAME);

    // Zero is clamped up to at least 1 worker on all platforms.
    assert_eq!(effective_worker_threads_for(0, "macos"), 1);
    assert_eq!(effective_worker_threads_for(0, "ios"), 1);

    // Larger requested worker counts are preserved on desktop, capped on iOS.
    assert_eq!(effective_worker_threads_for(6, "macos"), 6);
    assert_eq!(
        effective_worker_threads_for(6, "ios"),
        IOS_MAX_SYNC_WORKER_THREADS
    );
    assert_eq!(effective_worker_threads_for(1, "ios"), 1);
}

#[test]
fn builds_tokio_runtime_with_configured_worker_count() {
    let default_rt = build_default_sync_runtime().expect("default sync runtime");
    assert_eq!(
        default_rt.metrics().num_workers(),
        SyncRuntimeConfig::default().effective_worker_threads()
    );

    let cfg = SyncRuntimeConfig::default()
        .with_worker_threads(4)
        .with_thread_name("normie-sync-test");
    let custom_rt = build_sync_runtime(&cfg).expect("custom sync runtime");
    assert_eq!(
        custom_rt.metrics().num_workers(),
        cfg.effective_worker_threads()
    );

    let sum = custom_rt.block_on(async { 2 + 3 });
    assert_eq!(sum, 5);
}
