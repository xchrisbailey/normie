use tear_run::test::{BatchConfig, BatchReport, SingleTest};
use tear_run::{HostCommand, LinkHost, ProcessLink};
use tempfile::TempDir;

fn run_model(
    test_id: &str,
    runs: usize,
    bug: Option<&str>,
) -> (BatchReport, SingleTest<ProcessLink>, TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cmd = HostCommand::new(env!("CARGO_BIN_EXE_normie-tear")).ring2_only();
    let mut test = SingleTest::new(LinkHost::new(ProcessLink::new(cmd))).with_data_dir(tmp.path());
    let cfg = BatchConfig {
        test: Some(test_id.to_owned()),
        seed: 1,
        runs,
        bug: bug.map(str::to_owned),
        ..BatchConfig::default()
    };
    let report = test.run(&cfg);
    (report, test, tmp)
}

fn assert_passes(test_id: &str, runs: usize) {
    let (report, _, _tmp) = run_model(test_id, runs, None);
    assert!(
        report.is_ok(),
        "model `{test_id}` failed: {:?} (replay: {:?})",
        report.failure,
        report.last_replay_token
    );
}

fn assert_catches_bug_and_replays(test_id: &str, runs: usize, bug: &str) {
    let (report, mut test, _tmp) = run_model(test_id, runs, Some(bug));
    assert!(
        !report.is_ok(),
        "expected model `{test_id}` to catch planted bug `{bug}` in {runs} runs"
    );
    let token = report
        .last_replay_token
        .as_deref()
        .expect("failed run should produce a replay token");

    let cfg = BatchConfig {
        test: Some(test_id.to_owned()),
        seed: 1,
        runs: 1,
        bug: Some(bug.to_owned()),
        ..BatchConfig::default()
    };
    let replay = test
        .replay(&cfg, token, false)
        .expect("replay token should decode and run");
    assert!(
        replay.report.failure.is_some(),
        "replaying `{token}` for `{test_id}` with bug `{bug}` should reproduce failure"
    );
}

#[test]
fn triage_sync_model_passes() {
    assert_passes("triage-sync", 25);
}

#[test]
fn triage_sync_model_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("triage-sync", 25, "skip-undo-cancel");
}

#[test]
fn outbox_scheduler_model_passes() {
    assert_passes("outbox-scheduler", 40);
}

#[test]
fn outbox_scheduler_model_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("outbox-scheduler", 25, "double-send");
}

#[test]
fn draft_sync_model_passes() {
    assert_passes("draft-sync", 25);
}

#[test]
fn draft_sync_model_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("draft-sync", 25, "orphan-server-draft");
}
