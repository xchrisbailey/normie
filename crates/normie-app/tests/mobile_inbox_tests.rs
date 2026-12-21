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

    // 0. At rest and during ambient background sync, pull-refresh-indicator stays collapsed/invisible.
    let (ind_rest, ind_rest_op) = rt
        .presented("pull-refresh-indicator")
        .expect("pull-refresh-indicator at rest");
    assert!(
        ind_rest[3] <= 0.5 && ind_rest_op <= 0.01,
        "pull-refresh-indicator must be hidden at rest, got h={}, op={ind_rest_op}",
        ind_rest[3]
    );
    rt.state
        .set_sync_status("fake:me@example.com", AccountSyncStatus::Syncing);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let (ind_ambient, ind_ambient_op) = rt
        .presented("pull-refresh-indicator")
        .expect("pull-refresh-indicator during ambient sync");
    assert!(
        ind_ambient[3] <= 0.5 && ind_ambient_op <= 0.01,
        "ambient sync without pull must not expand pull-refresh-indicator, got h={}, op={ind_ambient_op}",
        ind_ambient[3]
    );
    rt.state
        .set_sync_status("fake:me@example.com", AccountSyncStatus::Idle);
    rt.frame(1.0 / 60.0);

    // 1. Short pull (+30pt) below threshold must NOT trigger sync, shows "Pull to sync", and rebounds cleanly.
    pull_down(&mut rt, 1, start_y, 30.0, 0.1, |rt| {
        let (spin_rect, _) = rt
            .presented("pull-refresh-spinner")
            .expect("pull-refresh-spinner while pulling");
        assert!(
            spin_rect[2] >= 15.0 && spin_rect[3] >= 15.0,
            "spinner must be >= 15x15pt, got {spin_rect:?}"
        );
        let (lbl_rect, _) = rt
            .presented("pull-refresh-label")
            .expect("pull-refresh-label while pulling");
        assert!(
            lbl_rect[2] > 20.0,
            "pull-refresh-label must lay out with non-zero width, got {lbl_rect:?}"
        );
        assert_eq!(rt.state.pull_refresh.label.get().as_ref(), "Pull to sync");
    });
    assert_eq!(sync_calls.load(Ordering::Relaxed), 0);
    assert_eq!(rt.state.mail_check, MailCheck::Idle);
    let (ind_short, ind_short_op) = rt
        .presented("pull-refresh-indicator")
        .expect("pull-refresh-indicator after short pull release");
    assert!(
        ind_short[3] <= 0.5 && ind_short_op <= 0.01,
        "short pull should rebound back to hidden, got h={}, op={ind_short_op}",
        ind_short[3]
    );

    // 2. Deliberate pull (+130pt) crosses threshold -> triggers foreground sync, haptic, spinner + "Syncing…".
    pull_down(&mut rt, 2, start_y, 130.0, 1.0, |rt| {
        let (ind_rect, _) = rt
            .presented("pull-refresh-indicator")
            .expect("pull-refresh-indicator presented while pulling");
        assert!(
            ind_rect[3] >= 20.0,
            "pull-refresh-indicator should expand while pulling, got h={}",
            ind_rect[3]
        );
        let (spin_rect, _) = rt
            .presented("pull-refresh-spinner")
            .expect("pull-refresh-spinner presented while pulling");
        assert!(
            spin_rect[2] >= 15.0 && spin_rect[3] >= 15.0,
            "spinner must be >= 15x15pt, got {spin_rect:?}"
        );
        let (lbl_rect, _) = rt
            .presented("pull-refresh-label")
            .expect("pull-refresh-label presented while pulling");
        assert!(
            lbl_rect[2] > 20.0,
            "pull-refresh-label must have non-zero width, got {lbl_rect:?}"
        );
        assert_eq!(rt.state.pull_refresh.label.get().as_ref(), "Syncing…");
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

    let (ind_rect, ind_op) = rt
        .presented("pull-refresh-indicator")
        .expect("pull-refresh-indicator while checking");
    assert!(
        ind_rect[3] >= 36.0 && ind_op >= 0.99,
        "indicator should stay visible while Checking, got h={}, op={ind_op}",
        ind_rect[3]
    );
    let (lbl_checking, _) = rt
        .presented("pull-refresh-label")
        .expect("pull-refresh-label while checking");
    assert!(
        lbl_checking[2] > 20.0,
        "pull-refresh-label must stay visible while checking, got {lbl_checking:?}"
    );
    assert_eq!(rt.state.pull_refresh.label.get().as_ref(), "Syncing…");

    // Sync completes -> indicator glides smoothly shut and spin loop detaches cleanly.
    rt.state
        .set_sync_status("fake:me@example.com", AccountSyncStatus::Idle);
    let mut settled = false;
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            settled = true;
            break;
        }
    }
    assert!(
        settled,
        "runtime should reach idle after collapse (no leaked spin loop)"
    );
    assert!(matches!(
        rt.state.mail_check,
        MailCheck::Done {
            outcome: MailCheckOutcome::UpToDate,
            ..
        }
    ));
    let (ind_after, ind_after_op) = rt
        .presented("pull-refresh-indicator")
        .expect("pull-refresh-indicator after completion");
    assert!(
        ind_after[3] <= 0.5 && ind_after_op <= 0.01,
        "indicator should collapse after sync completes, got h={}, op={ind_after_op}",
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
        let (lbl_rect, _) = rt
            .presented("pull-refresh-label")
            .expect("pull-refresh-label on empty split");
        assert!(
            lbl_rect[2] > 20.0,
            "empty split pull-refresh-label must have non-zero width, got {lbl_rect:?}"
        );
    });
    assert_eq!(
        sync_calls.load(Ordering::Relaxed),
        2,
        "pull-to-refresh must work on empty Splits via always_bounce_y"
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

fn duo_assert_no_overflow(rt: &rune::Runtime<NormieApp>, ctx: &str) {
    let warnings: Vec<_> = rt
        .overflow_warnings()
        .into_iter()
        .filter(|w| w.path != "root/split-measure-row")
        .collect();
    assert!(
        warnings.is_empty(),
        "unexpected layout overflow warnings ({ctx}): {warnings:?}"
    );
}

#[test]
fn iphone_duo_outer_rail_unfolded_two_pane_and_live_fold_transitions() {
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

    // 1. Closed outer passport display (466x678) with 80pt right status rail.
    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init duo NormieApp")
                .with_app_handle(handle)
        })
        .headless_runtime((466.0, 678.0), Env::new(true, 3.0));
    let outer_safe = [0.0, 80.0, 20.0, 0.0];
    rt.set_safe_area(outer_safe);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert!(
        rt.find("two-pane-inbox").is_none(),
        "closed outer display must use single-pane layout"
    );
    let usable_outer_w = 466.0 - outer_safe[1];
    let (top_inner, _) = rt.presented("top-bar-inner").expect("top-bar-inner");
    assert!(
        top_inner[0] + top_inner[2] <= usable_outer_w + 0.5,
        "outer top-bar-inner {top_inner:?} encroached on right rail (usable_w={usable_outer_w})"
    );
    let (scroll_rect, _) = rt.presented("inbox-scroll").expect("inbox-scroll");
    assert!(
        scroll_rect[0] + scroll_rect[2] <= usable_outer_w + 0.5
            && (466.0 - (scroll_rect[0] + scroll_rect[2])) <= outer_safe[1] + 6.5,
        "outer inbox-scroll {scroll_rect:?} should use tightened edge_pad next to rail"
    );
    duo_assert_no_overflow(&rt, "duo outer inbox");

    // Full-screen Search on outer display with keyboard raised.
    let kb_h = 290.0;
    let kb_top = 678.0 - kb_h;
    rt.try_click("tool-search-btn").unwrap();
    rt.set_keyboard_inset(kb_h);
    rt.frame(1.0 / 60.0);
    let (search_rect, _) = rt.presented("search-modal").expect("search-modal");
    assert!(
        search_rect[2] >= usable_outer_w - 1.0
            && search_rect[1] <= 8.5
            && search_rect[1] + search_rect[3] >= kb_top - 1.0,
        "outer search-modal should fill usable viewport above keyboard: {search_rect:?}"
    );
    duo_assert_no_overflow(&rt, "duo outer search");
    rt.state.close_search(None);
    rt.invalidate();
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    // Full-screen Add Account on outer display with keyboard raised.
    rt.state
        .open_add_account(normie_app::ui::add_account::AddAccountMode::Icloud);
    rt.set_keyboard_inset(kb_h);
    rt.frame(1.0 / 60.0);
    let (acct_rect, _) = rt
        .presented("add-account-modal")
        .expect("add-account-modal");
    let (submit_rect, _) = rt
        .presented("add-account-submit")
        .expect("add-account-submit");
    assert!(
        acct_rect[2] >= usable_outer_w - 1.0
            && acct_rect[1] <= 8.5
            && acct_rect[1] + acct_rect[3] >= kb_top - 1.0,
        "outer add-account-modal should fill usable viewport above keyboard: {acct_rect:?}"
    );
    assert!(
        submit_rect[3] >= 44.0,
        "add-account-submit must stay >= 44pt, got {submit_rect:?}"
    );
    duo_assert_no_overflow(&rt, "duo outer add-account");
    rt.try_click("add-account-cancel").unwrap();
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    // Full-width bottom sheets for WhenPicker and LabelPicker on outer display.
    let first_key = rt.state.rows[0].key.clone();
    assert!(rt.state.open_snooze_picker_for_key(&first_key, None));
    rt.set_keyboard_inset(kb_h);
    rt.frame(1.0 / 60.0);
    let (when_rect, _) = rt
        .presented("when-picker-modal")
        .expect("when-picker-modal");
    assert!(
        when_rect[2] >= usable_outer_w - 1.0
            && when_rect[1] >= 8.0
            && when_rect[1] + when_rect[3] <= kb_top + 0.5
            && when_rect[1] + when_rect[3] >= kb_top - 1.5,
        "outer when-picker-modal should dock full-width above keyboard: {when_rect:?}"
    );
    duo_assert_no_overflow(&rt, "duo outer when-picker");
    rt.try_click("when-picker-close-btn").unwrap();
    rt.frame(1.0 / 60.0);

    assert!(rt.state.open_label_picker(None));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let (lbl_rect, _) = rt
        .presented("label-picker-modal")
        .expect("label-picker-modal");
    assert!(
        lbl_rect[2] >= usable_outer_w - 1.0
            && lbl_rect[1] >= 8.0
            && lbl_rect[1] + lbl_rect[3] <= kb_top + 0.5
            && lbl_rect[1] + lbl_rect[3] >= kb_top - 1.5,
        "outer label-picker-modal should dock full-width above keyboard: {lbl_rect:?}"
    );
    duo_assert_no_overflow(&rt, "duo outer label-picker");
    rt.try_click("label-picker-close-btn").unwrap();
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    // 2. Unfolded portrait (626x890): wide touch single-pane, 44pt Add Account, Column width in Settings.
    rt.set_viewport((626.0, 890.0), 3.0);
    rt.set_safe_area([24.0, 0.0, 24.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("two-pane-inbox").is_none(),
        "unfolded 626pt portrait stays single-pane"
    );
    rt.try_click("settings-open-btn").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("settings-width").is_some(),
        "unfolded Settings should expose Column width control"
    );
    duo_assert_no_overflow(&rt, "duo unfolded portrait settings");
    rt.try_click("settings-close-btn").unwrap();
    rt.frame(1.0 / 60.0);

    rt.state
        .open_add_account(normie_app::ui::add_account::AddAccountMode::Icloud);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let (wide_submit, _) = rt
        .presented("add-account-submit")
        .expect("wide touch add-account-submit");
    assert!(
        wide_submit[3] >= 44.0,
        "wide touch add-account-submit must stay >= 44pt, got {wide_submit:?}"
    );
    duo_assert_no_overflow(&rt, "duo unfolded portrait add-account");
    rt.try_click("add-account-cancel").unwrap();
    rt.frame(1.0 / 60.0);

    // 3. Unfolded landscape (890x626): two-pane Inbox + Reader and live fold/unfold transitions.
    rt.set_viewport((890.0, 626.0), 3.0);
    rt.set_safe_area([24.0, 0.0, 24.0, 0.0]);
    rt.frame(1.0 / 60.0);

    let (left_pane, _) = rt
        .presented("two-pane-inbox")
        .expect("two-pane-inbox in unfolded landscape");
    let (empty_right, _) = rt
        .presented("two-pane-reader-empty")
        .expect("two-pane-reader-empty before thread selection");
    assert!(
        left_pane[0] + left_pane[2] <= empty_right[0] + 0.5,
        "two-pane left {left_pane:?} and right {empty_right:?} must not overlap"
    );
    duo_assert_no_overflow(&rt, "duo two-pane empty reader");

    let first = rt.state.rows[0].clone();
    let row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    rt.try_click(&row_key).expect("select thread in two-pane");
    rt.frame(1.0 / 60.0);

    assert!(
        rt.state.reader.is_some(),
        "reader should open in right pane"
    );
    assert!(
        rt.presented("inbox-scroll").is_some() && rt.presented("reader-root").is_some(),
        "both inbox-scroll and reader-root must be visible side-by-side"
    );
    let (right_pane, _) = rt
        .presented("two-pane-reader")
        .expect("two-pane-reader presented");
    assert!(
        left_pane[0] + left_pane[2] <= right_pane[0] + 0.5,
        "two-pane inbox {left_pane:?} and reader {right_pane:?} overlapped"
    );
    for key in [
        "reader-done",
        "reader-snooze",
        "reader-reply",
        "reader-more",
    ] {
        let (btn_rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("missing two-pane reader button {key}"));
        assert!(
            btn_rect[3] >= 44.0,
            "two-pane reader button {key} height {} < 44pt",
            btn_rect[3]
        );
    }
    duo_assert_no_overflow(&rt, "duo two-pane open reader");

    // Live fold back to outer display -> single-pane Reader preserves open thread.
    rt.set_viewport((466.0, 678.0), 3.0);
    rt.set_safe_area(outer_safe);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("two-pane-inbox").is_none() && rt.presented("reader-root").is_some(),
        "folding should collapse to single-pane Reader keeping open thread"
    );
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.key.as_str()),
        Some(first.key.as_str())
    );
    duo_assert_no_overflow(&rt, "duo folded reader");

    // Live unfold back to landscape -> restores two-pane Inbox + Reader.
    rt.set_viewport((890.0, 626.0), 3.0);
    rt.set_safe_area([24.0, 0.0, 24.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.presented("two-pane-inbox").is_some() && rt.presented("two-pane-reader").is_some(),
        "unfolding should restore two-pane Inbox + Reader"
    );

    // Unfolded Composer keeps comfortable <= 720pt measure and >= 44pt targets.
    rt.try_click("tool-compose-btn").unwrap();
    rt.frame(1.0 / 60.0);
    let (comp_modal, _) = rt.presented("composer-modal").expect("unfolded composer");
    let (comp_send, _) = rt
        .presented("composer-send-btn")
        .expect("unfolded composer-send-btn");
    assert!(
        comp_modal[2] <= 720.5 && comp_send[3] >= 44.0,
        "unfolded composer should cap width <= 720pt and keep 44pt targets: modal={comp_modal:?}, send={comp_send:?}"
    );
    duo_assert_no_overflow(&rt, "duo unfolded composer");
    rt.try_click("composer-close-btn").unwrap();
    rt.frame(1.0 / 60.0);
}
