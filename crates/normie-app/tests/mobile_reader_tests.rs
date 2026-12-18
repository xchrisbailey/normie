use normie_app::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{App, Env, TouchPhase};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-app-mobile-reader-test-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn mobile_runtime() -> (TempDir, rune::Runtime<NormieApp>) {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile NormieApp")
                .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    (tmp, rt)
}

fn touch_swipe(
    rt: &mut rune::Runtime<NormieApp>,
    id: u64,
    start: (f32, f32),
    end: (f32, f32),
    t0: f64,
) {
    rt.touch(id, TouchPhase::Started, start.0, start.1, t0);
    rt.frame(1.0 / 60.0);
    let mid_x = start.0 + (end.0 - start.0) * 0.5;
    let mid_y = start.1 + (end.1 - start.1) * 0.5;
    rt.touch(id, TouchPhase::Moved, mid_x, mid_y, t0 + 0.02);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Moved, end.0, end.1, t0 + 0.04);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Ended, end.0, end.1, t0 + 0.06);
    rt.frame(1.0 / 60.0);
}

#[test]
fn mobile_tap_thread_pushes_full_screen_reader_with_safe_areas_and_44pt_targets() {
    let (_tmp, mut rt) = mobile_runtime();

    let first = rt.state.rows[0].clone();
    let row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    rt.try_click(&row_key).expect("tap first thread row");
    rt.frame(1.0 / 60.0);

    assert!(
        rt.state.reader.is_some(),
        "tapping Thread row must push Reader"
    );
    assert_eq!(rt.native_views().len(), 1, "Reader must mount NativeView");

    for key in [
        "reader-bar",
        "reader-back",
        "reader-subject",
        "images-bar",
        "load-images-btn",
        "always-images-btn",
        "reader-webview",
        "reader-bottom-bar",
        "reader-done",
        "reader-snooze",
        "reader-reply",
        "reader-more",
    ] {
        assert!(
            rt.find(key).is_some(),
            "missing mobile Reader element {key}"
        );
    }

    for key in [
        "reader-back",
        "load-images-btn",
        "always-images-btn",
        "reader-done",
        "reader-snooze",
        "reader-reply",
        "reader-more",
    ] {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("missing presented rect for {key}"));
        assert!(
            rect[2] >= 43.9 && rect[3] >= 43.9,
            "mobile Reader target {key} must be >= 44x44 pt, got {}x{}",
            rect[2],
            rect[3]
        );
    }

    let (back_rect, _) = rt.presented("reader-back").expect("reader-back rect");
    assert!(
        back_rect[1] >= 59.0,
        "reader-back y={} must clear top safe area 59",
        back_rect[1]
    );

    let (done_rect, _) = rt.presented("reader-done").expect("reader-done rect");
    assert!(
        done_rect[1] + done_rect[3] <= 852.0 - 34.0,
        "reader-done bottom={} must clear bottom safe area 34",
        done_rect[1] + done_rect[3]
    );

    let warnings = rt.overflow_warnings();
    assert!(
        warnings.is_empty(),
        "unexpected mobile Reader overflow warnings: {warnings:?}"
    );
}

#[test]
fn mobile_reader_edge_swipe_back_and_triage_bar_actions_work() {
    let (_tmp, mut rt) = mobile_runtime();

    let first = rt.state.rows[0].clone();
    let first_key = first.key.clone();
    let row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    rt.try_click(&row_key).expect("tap first thread row");
    rt.frame(1.0 / 60.0);

    // 1. Tap-to-load remote images
    assert!(
        rt.state
            .reader
            .as_ref()
            .unwrap()
            .has_blocked_remote_images(),
        "seeded newsletter should start with blocked remote images"
    );
    rt.try_click("load-images-btn")
        .expect("tap load-images-btn");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .reader
            .as_ref()
            .unwrap()
            .has_blocked_remote_images(),
        "tapping load-images-btn must unlock remote images"
    );

    // 2. Left-edge swipe back closes Reader
    touch_swipe(&mut rt, 1, (8.0, 320.0), (140.0, 322.0), 0.1);
    assert!(
        rt.state.reader.is_none(),
        "left-edge swipe right must close Reader back to Inbox"
    );
    assert!(rt.find("inbox-scroll").is_some());

    // 3. Re-open Thread and test bottom triage bar: More -> Star, Snooze, Reply, Done
    rt.try_click(&row_key).expect("re-open first thread row");
    rt.frame(1.0 / 60.0);

    rt.try_click("reader-more").expect("tap More");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("reader-more-sheet").is_some(),
        "More sheet must open"
    );
    assert!(
        rt.native_views().is_empty(),
        "More sheet must unmount NativeView on iOS"
    );
    for btn in [
        "reader-more-reply-all",
        "reader-more-forward",
        "reader-more-star",
        "reader-more-read",
        "reader-more-label",
        "reader-more-mute",
        "reader-more-delete",
        "reader-more-cancel",
    ] {
        let (rect, _) = rt
            .presented(btn)
            .unwrap_or_else(|| panic!("missing More sheet button {btn}"));
        assert!(rect[3] >= 43.9, "{btn} height {} < 44", rect[3]);
    }
    rt.try_click("reader-more-star").expect("tap Star in More");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("reader-more-sheet").is_none());
    assert!(rt.state.rows[0].starred);
    assert_eq!(rt.native_views().len(), 1);

    // Snooze picker from bottom bar
    rt.try_click("reader-snooze").expect("tap Snooze");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.when_picker.open);
    assert!(rt.native_views().is_empty());
    let (wp_rect, _) = rt
        .presented("when-picker-modal")
        .expect("when-picker-modal");
    assert!(
        wp_rect[2] <= 393.0,
        "when-picker-modal width {} exceeds 393pt viewport",
        wp_rect[2]
    );
    rt.try_click("when-picker-close-btn")
        .expect("close when picker");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.when_picker.open);
    assert_eq!(rt.native_views().len(), 1);

    // Reply from bottom bar
    rt.try_click("reader-reply").expect("tap Reply");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.composer.is_some());
    assert!(rt.native_views().is_empty());
    rt.try_click("composer-close-btn").expect("close composer");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.composer.is_none());
    assert_eq!(rt.native_views().len(), 1);

    // Done from bottom bar
    rt.try_click("reader-done").expect("tap Done");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state.rows.iter().any(|r| r.key == first_key),
        "Done in Reader must archive the active Thread"
    );
}
