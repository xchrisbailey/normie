use normie_ios::{bootstrap_fake_app, resolve_ios_user_data_dir, set_user_data_dir};
use rune::Env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempIosDir {
    dir: PathBuf,
}

impl TempIosDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self { dir }
    }
}

impl Drop for TempIosDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn ios_bootstrap_seeds_fake_inbox_and_renders_at_iphone_safe_area() {
    let tmp = TempIosDir::new("normie-ios-bootstrap");
    set_user_data_dir(tmp.dir.clone());
    assert_eq!(resolve_ios_user_data_dir().unwrap(), tmp.dir);

    let app = bootstrap_fake_app(&tmp.dir).expect("bootstrap_fake_app should succeed");
    assert!(tmp.dir.join("normie-fake.sqlite").is_file());

    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.rows.len() >= 10, "expected seeded fake threads");
    assert_eq!(rt.state.accounts.len(), 1);
    assert_eq!(rt.state.accounts[0].email, "me@example.com");

    let first = &rt.state.rows[0];
    assert_eq!(first.subject, "The Normie Weekly");
    let first_key = format!("row-{}-{}", first.account_id, first.thread_key);
    assert!(
        rt.find(&first_key).is_some(),
        "expected first fake thread row {first_key} in rendered element tree"
    );

    let (top_rect, _) = rt.presented("top-bar-inner").expect("top-bar-inner rect");
    assert!(
        top_rect[1] >= 59.0,
        "top-bar-inner y={} must clear top safe area 59",
        top_rect[1]
    );
    let (scroll_rect, _) = rt.presented("inbox-scroll").expect("inbox-scroll rect");
    assert!(
        scroll_rect[1] + scroll_rect[3] <= 852.0 - 34.0,
        "inbox-scroll bottom={} must clear bottom safe area 34",
        scroll_rect[1] + scroll_rect[3]
    );
}
