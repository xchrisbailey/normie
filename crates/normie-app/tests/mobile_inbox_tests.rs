use normie_app::app::{MailCheck, MailCheckOutcome, NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use normie_sync::sync_engine::AccountSyncStatus;
use rune::{App, Env, Haptic, ImpactStrength, TouchPhase};
use std::path::PathBuf;
use std::sync::Arc;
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
            "normie-app-mobile-test-{}-{id}",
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

#[test]
fn slice1_mobile_split_pill_strip_shows_all_splits_with_44pt_targets_and_tap_switches() {
    let (_tmp, mut rt) = mobile_runtime();

    assert!(
        rt.find("split-more-btn").is_none(),
        "mobile Split pill strip should scroll horizontally instead of collapsing into More"
    );

    for id in [
        "inbox",
        "important",
        "other",
        "newsletters",
        "vip",
        "snoozed",
    ] {
        let key = format!("split-tab-{id}");
        assert!(
            rt.find(&key).is_some(),
            "missing Split pill {key} in mobile strip"
        );
    }

    for key in [
        "split-tab-inbox",
        "split-tab-important",
        "tool-search-btn",
        "tool-compose-btn",
        "settings-open-btn",
    ] {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("missing presented rect for {key}"));
        assert!(
            rect[2] >= 43.9 && rect[3] >= 43.9,
            "mobile touch target {key} must be >= 44x44 pt, got {}x{}",
            rect[2],
            rect[3]
        );
    }

    let first = &rt.state.rows[0];
    let first_row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    let (row_rect, _) = rt.presented(&first_row_key).expect("first row presented");
    assert!(
        row_rect[3] >= 43.9,
        "mobile thread row height must be >= 44 pt, got {}",
        row_rect[3]
    );

    let _ = rt.take_haptics();
    rt.try_click("split-tab-newsletters")
        .expect("tap Newsletters Split pill");
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.active_split_id, "newsletters");
    assert!(
        !rt.state.rows.is_empty() && rt.state.rows.iter().all(|r| r.tags.newsletter),
        "Newsletters Split should show only newsletter threads"
    );
    let haptics = rt.take_haptics();
    assert!(
        haptics.contains(&Haptic::Selection),
        "tapping a Split pill should emit selection haptic, got {haptics:?}"
    );

    let warnings: Vec<_> = rt
        .overflow_warnings()
        .into_iter()
        .filter(|w| w.path != "root/split-measure-row")
        .collect();
    assert!(
        warnings.is_empty(),
        "unexpected layout overflow warnings on mobile: {warnings:?}"
    );
}

fn swipe_touch(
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
fn slice2_horizontal_swipe_switches_splits_without_blocking_vertical_scroll_or_tap() {
    let (_tmp, mut rt) = mobile_runtime();
    assert_eq!(rt.state.active_split_id, "inbox");
    let _ = rt.take_haptics();

    // 1. Swipe left on the top Split header area -> switches to "important", without opening Reader.
    let (top_rect, _) = rt.presented("top-bar-inner").expect("top-bar-inner");
    let top_y = top_rect[1] + top_rect[3] * 0.5;
    swipe_touch(&mut rt, 1, (240.0, top_y), (80.0, top_y), 0.1);
    assert_eq!(rt.state.active_split_id, "important");
    assert!(rt.state.reader.is_none());
    assert!(rt.take_haptics().contains(&Haptic::Selection));

    // 2. Swipe right on top-bar-inner -> previous Split ("inbox").
    swipe_touch(&mut rt, 2, (80.0, top_y), (260.0, top_y), 0.3);
    assert_eq!(rt.state.active_split_id, "inbox");
    assert!(rt.take_haptics().contains(&Haptic::Selection));

    // 3. Swipe right at leftmost Split clamps to "inbox" (no wrap to "snoozed").
    swipe_touch(&mut rt, 3, (80.0, top_y), (260.0, top_y), 0.5);
    assert_eq!(rt.state.active_split_id, "inbox");

    // 4. Swipe across an empty list area (below the single row in Newsletters) switches Splits.
    rt.try_click("split-tab-newsletters")
        .expect("switch to newsletters");
    rt.frame(1.0 / 60.0);
    let (nl_scroll, _) = rt
        .presented("inbox-scroll")
        .expect("inbox-scroll in newsletters");
    let empty_y = nl_scroll[1] + nl_scroll[3] - 80.0;
    let _ = rt.take_haptics();
    swipe_touch(&mut rt, 4, (320.0, empty_y), (140.0, empty_y + 4.0), 0.7);
    assert_eq!(rt.state.active_split_id, "vip");
    assert!(rt.take_haptics().contains(&Haptic::Selection));

    // 5. Return to "inbox", verify row swipe wins on row `inner-*`, and vertical swipe pans without switching Splits.
    let (strip_rect, _) = rt.presented("split-room").expect("split-room presented");
    let strip_y = strip_rect[1] + strip_rect[3] * 0.5;
    swipe_touch(&mut rt, 10, (60.0, strip_y), (320.0, strip_y), 0.8);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    rt.try_click("split-tab-inbox").expect("return to inbox");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_split_id, "inbox");
    assert!(!rt.state.rows.is_empty());

    let _ = rt.take_haptics();
    swipe_touch(&mut rt, 6, (200.0, 560.0), (204.0, 320.0), 1.1);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert_eq!(rt.state.active_split_id, "inbox");
    assert!(rt.state.reader.is_none());

    // 6. Tapping a visible thread row still opens the Reader.
    let (scroll_rect, _) = rt
        .presented("inbox-scroll")
        .expect("inbox-scroll presented");
    let visible_row = rt
        .state
        .rows
        .iter()
        .find(|r| {
            let key = format!("row-{}-{}", r.account_id, r.thread_key);
            rt.presented(&key).is_some_and(|(rect, _)| {
                rect[1] >= scroll_rect[1] + 5.0
                    && rect[1] + rect[3] <= scroll_rect[1] + scroll_rect[3] - 5.0
            })
        })
        .expect("a visible thread row after vertical scroll");
    let visible_key = format!("row-{}-{}", visible_row.account_id, visible_row.thread_key);
    let (row_rect, _) = rt.presented(&visible_key).expect("visible row presented");
    let cx = row_rect[0] + row_rect[2] * 0.5;
    let cy = row_rect[1] + row_rect[3] * 0.5;
    rt.touch(7, TouchPhase::Started, cx, cy, 4.0);
    rt.frame(1.0 / 60.0);
    rt.touch(7, TouchPhase::Ended, cx, cy, 4.03);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.reader.is_some(),
        "tapping a row should still open Reader"
    );
}

fn pull_down(
    rt: &mut rune::Runtime<NormieApp>,
    id: u64,
    start_y: f32,
    delta_y: f32,
    t0: f64,
    hold_and_check: impl FnOnce(&mut rune::Runtime<NormieApp>),
) {
    rt.touch(id, TouchPhase::Started, 196.0, start_y, t0);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let y = start_y + delta_y * (step as f32 / 6.0);
        rt.touch(id, TouchPhase::Moved, 196.0, y, t0 + 0.02 * step as f64);
        rt.frame(1.0 / 60.0);
    }
    rt.frame(1.0 / 60.0);
    hold_and_check(rt);
    rt.touch(id, TouchPhase::Ended, 196.0, start_y + delta_y, t0 + 0.16);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn slice3_pull_to_refresh_triggers_foreground_sync_with_visual_indicator_and_haptic() {
    let (_tmp, mut rt) = mobile_runtime();
    let sync_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = sync_calls.clone();
    rt.state.sync_requester = Some(Arc::new(move || {
        calls_ref.fetch_add(1, Ordering::Relaxed);
        vec!["fake:me@example.com".to_string()]
    }));
    let _ = rt.take_haptics();

    let (scroll_rect, _) = rt
        .presented("inbox-scroll")
        .expect("inbox-scroll presented");
    let start_y = scroll_rect[1] + 60.0;

    // 1. Short pull (+30pt) below threshold must NOT trigger sync.
    pull_down(&mut rt, 1, start_y, 30.0, 0.1, |_| {});
    assert_eq!(sync_calls.load(Ordering::Relaxed), 0);
    assert_eq!(rt.state.mail_check, MailCheck::Idle);

    // 2. Deliberate pull (+130pt) crosses threshold -> triggers foreground sync, haptic, indicator.
    pull_down(&mut rt, 2, start_y, 130.0, 1.0, |rt| {
        let (ind_rect, _) = rt
            .presented("pull-refresh-indicator")
            .expect("pull-refresh-indicator presented while pulling");
        assert!(
            ind_rect[3] >= 20.0,
            "pull-refresh-indicator should expand while pulling, got h={}",
            ind_rect[3]
        );
    });

    assert_eq!(sync_calls.load(Ordering::Relaxed), 1);
    assert!(
        matches!(rt.state.mail_check, MailCheck::Checking { .. }),
        "expected MailCheck::Checking, got {:?}",
        rt.state.mail_check
    );
    assert!(
        rt.take_haptics()
            .contains(&Haptic::Impact(ImpactStrength::Light)),
        "pull-to-refresh should emit light impact haptic"
    );

    let (ind_rect, _) = rt
        .presented("pull-refresh-indicator")
        .expect("pull-refresh-indicator while checking");
    assert!(
        ind_rect[3] >= 30.0,
        "indicator should stay visible while Checking, got h={}",
        ind_rect[3]
    );

    // Sync completes -> indicator collapses back to 0.
    rt.state
        .set_sync_status("fake:me@example.com", AccountSyncStatus::Idle);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.mail_check,
        MailCheck::Done {
            outcome: MailCheckOutcome::UpToDate,
            ..
        }
    ));
    let (ind_after, _) = rt
        .presented("pull-refresh-indicator")
        .expect("pull-refresh-indicator after completion");
    assert!(
        ind_after[3] <= 1.0,
        "indicator should collapse after sync completes, got h={}",
        ind_after[3]
    );

    // 3. Scroll the Split pill strip horizontally to reveal Snoozed, tap it, and pull-to-refresh on empty Split.
    let (strip_rect, _) = rt.presented("split-room").expect("split-room presented");
    let strip_y = strip_rect[1] + strip_rect[3] * 0.5;
    swipe_touch(&mut rt, 3, (340.0, strip_y), (60.0, strip_y), 2.0);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    rt.try_click("split-tab-snoozed")
        .expect("switch to snoozed");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.rows.is_empty());
    let (empty_scroll_rect, _) = rt.presented("inbox-scroll").expect("empty inbox-scroll");
    let empty_start_y = empty_scroll_rect[1] + 60.0;
    pull_down(&mut rt, 4, empty_start_y, 130.0, 3.0, |rt| {
        let (ind_rect, _) = rt
            .presented("pull-refresh-indicator")
            .expect("pull-refresh-indicator on empty split");
        assert!(
            ind_rect[3] >= 20.0,
            "empty split pull-refresh-indicator h={} (scroll_rect={empty_scroll_rect:?})",
            ind_rect[3]
        );
    });
    assert_eq!(
        sync_calls.load(Ordering::Relaxed),
        2,
        "pull-to-refresh must work on empty Splits via always_bounce_y"
    );
}

#[test]
fn slice4_status_bar_tap_scrolls_active_thread_list_to_top() {
    let (_tmp, mut rt) = mobile_runtime();
    let first = rt.state.rows[0].clone();
    let first_key = format!("row-{}-{}", first.account_id, first.thread_key);
    let (initial_rect, _) = rt
        .presented(&first_key)
        .expect("initial first row presented");
    let (scroll_rect, _) = rt
        .presented("inbox-scroll")
        .expect("inbox-scroll presented");

    // Scroll down with an upward vertical touch swipe.
    swipe_touch(&mut rt, 1, (196.0, 620.0), (196.0, 220.0), 0.1);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let scrolled_off = rt
        .presented(&first_key)
        .is_none_or(|(r, _)| r[1] + r[3] <= scroll_rect[1] + 1.0);
    assert!(
        scrolled_off,
        "first row should be scrolled off the top after upward swipe"
    );

    // Status-bar tap (`Event::ScrollToTop` -> `rt.scroll_to_top()`) glides back to top.
    assert!(
        rt.scroll_to_top(),
        "scroll_to_top should return true when list is scrolled down"
    );
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let (restored_rect, _) = rt
        .presented(&first_key)
        .expect("first row should be presented again after scroll_to_top");
    assert!(
        (restored_rect[1] - initial_rect[1]).abs() < 1.5,
        "first row y should return to initial {}, got {}",
        initial_rect[1],
        restored_rect[1]
    );
    assert!(
        !rt.scroll_to_top(),
        "scroll_to_top should return false when already at top"
    );
}
