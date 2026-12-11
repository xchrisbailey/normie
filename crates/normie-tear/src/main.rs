fn main() -> std::io::Result<()> {
    tear_host::serve_tests(vec![
        Box::new(normie_tear::triage_sync::TriageSyncTest),
        Box::new(normie_tear::outbox_scheduler::OutboxSchedulerTest),
        Box::new(normie_tear::draft_sync::DraftSyncTest),
    ])
}
