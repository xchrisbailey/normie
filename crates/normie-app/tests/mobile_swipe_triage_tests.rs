use normie_app::app::{NormieApp, app_spec};
use normie_app::ui::when_picker::WhenPickerMode;
use normie_core::config::{Appearance, ColorMode};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{App, Env, Haptic, HapticOutcome, ImpactStrength, TouchPhase};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-app-swipe-test-{}-{id}", std::process::id()));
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

fn mobile_runtime() -> (
    TempDir,
    Store,
    Arc<Mutex<Vec<String>>>,
    rune::Runtime<NormieApp>,
) {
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
    let store_check = store.clone();
    let replayed = Arc::new(Mutex::new(Vec::<String>::new()));
    let replayed_cb = Arc::clone(&replayed);

    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile NormieApp")
                .with_app_handle(handle)
                .with_replay_requester(Arc::new(move |acct_id| {
                    replayed_cb.lock().unwrap().push(acct_id.to_string());
                }))
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    (tmp, store_check, replayed, rt)
}

fn swipe_touch(
    rt: &mut rune::Runtime<NormieApp>,
    id: u64,
    start: (f32, f32),
    end: (f32, f32),
    t0: f64,
    release: bool,
) {
    rt.touch(id, TouchPhase::Started, start.0, start.1, t0);
    rt.frame(1.0 / 60.0);
    for step in 1..=4 {
        let frac = step as f32 / 4.0;
        let x = start.0 + (end.0 - start.0) * frac;
        let y = start.1 + (end.1 - start.1) * frac;
        rt.touch(id, TouchPhase::Moved, x, y, t0 + 0.02 * f64::from(step));
        rt.frame(1.0 / 60.0);
    }
    if release {
        rt.touch(id, TouchPhase::Ended, end.0, end.1, t0 + 0.12);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn slice1_row_swipe_right_marks_done_emits_haptics_and_undo_restores_thread() {
    let (_tmp, store, replayed, mut rt) = mobile_runtime();
    let initial_count = rt.state.rows.len();
    assert!(initial_count >= 5);

    // Swipe the 2nd row (index 1, not selected index 0) to verify per-row targeting.
    let target = rt.state.rows[1].clone();
    let inner_key = format!("inner-{}-{}", target.account_id, target.thread_key);
    let done_bg_key = format!("swipe-done-bg-{}-{}", target.account_id, target.thread_key);
    let (inner_rect, _) = rt
        .presented(&inner_key)
        .expect("target row inner rect should be presented");
    let row_y = inner_rect[1] + inner_rect[3] * 0.5;

    let _ = rt.take_haptics();

    // 1. Short swipe right (+40 pt) below commit threshold snaps back without committing.
    swipe_touch(&mut rt, 1, (60.0, row_y), (100.0, row_y), 0.1, true);
    assert_eq!(rt.state.rows.len(), initial_count);
    assert_eq!(rt.state.active_split_id, "inbox");
    assert!(rt.find("toasts-region").is_none());
    assert!(replayed.lock().unwrap().is_empty());
    let (snapped_rect, _) = rt.presented(&inner_key).expect("row still present");
    assert!(
        (snapped_rect[0] - inner_rect[0]).abs() < 1.0,
        "short swipe should snap back to x={}, got {}",
        inner_rect[0],
        snapped_rect[0]
    );

    // 2. Deliberate swipe right (+180 pt) reveals green Done backing while dragging,
    //    crosses threshold with haptic, and on release commits Done with Undo toast.
    let _ = rt.take_haptics();
    swipe_touch(&mut rt, 2, (40.0, row_y), (220.0, row_y), 0.5, false);

    let (moved_rect, _) = rt
        .presented(&inner_key)
        .expect("inner row visible while dragging right");
    assert!(
        moved_rect[0] > inner_rect[0] + 100.0,
        "inner row should translate right while swiping: start={}, moved={}",
        inner_rect[0],
        moved_rect[0]
    );
    assert!(
        rt.presented(&done_bg_key).is_some(),
        "green Done backing should appear during right swipe"
    );
    let drag_haptics = rt.take_haptics();
    assert!(
        drag_haptics.contains(&Haptic::Impact(ImpactStrength::Light)),
        "crossing right-swipe Done threshold should emit Impact(Light), got {drag_haptics:?}"
    );

    // Release -> commits Done, removes row optimistically, persists to SQLite, triggers replay, shows Undo toast.
    rt.touch(2, TouchPhase::Ended, 220.0, row_y, 0.65);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.active_split_id, "inbox");
    assert_eq!(rt.state.rows.len(), initial_count - 1);
    assert!(
        !rt.state.rows.iter().any(|r| r.key == target.key),
        "swiped Thread should be removed from Inbox list"
    );
    assert!(
        !store
            .unified_inbox(100)
            .unwrap()
            .iter()
            .any(|r| r.key == target.key),
        "swiped Thread should be marked Done in SQLite"
    );
    assert_eq!(
        replayed.lock().unwrap().as_slice(),
        std::slice::from_ref(&target.account_id)
    );

    let commit_haptics = rt.take_haptics();
    assert!(
        commit_haptics.contains(&Haptic::Notify(HapticOutcome::Success)),
        "committing Done should emit Notify(Success), got {commit_haptics:?}"
    );

    assert!(
        rt.find("toasts-region").is_some(),
        "Undo toast should appear after swipe Done"
    );
    let toast_id = rt.state.toasts.last().expect("toast entry").id;
    let undo_btn_key = format!("toast-undo-{toast_id}");
    let (undo_rect, _) = rt
        .presented(&undo_btn_key)
        .expect("Undo button should be presented on toast");
    assert!(
        undo_rect[2] >= 43.9 && undo_rect[3] >= 43.9,
        "mobile toast Undo button must be >= 44x44 pt, got {}x{}",
        undo_rect[2],
        undo_rect[3]
    );

    assert_eq!(rt.state.pending_status().count, 1);

    // 3. Tapping Undo restores the Thread in both UI and SQLite and dismisses the Undo toast.
    rt.try_click(&undo_btn_key).expect("tap toast Undo button");
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.rows.len(), initial_count);
    assert!(
        rt.state.rows.iter().any(|r| r.key == target.key),
        "Undo should restore Thread to Inbox list"
    );
    assert!(
        store
            .unified_inbox(100)
            .unwrap()
            .iter()
            .any(|r| r.key == target.key),
        "Undo should restore Thread in SQLite"
    );
    assert!(
        rt.find(&undo_btn_key).is_none(),
        "Undo toast should dismiss after Undo is tapped"
    );
    assert_eq!(rt.state.pending_status().count, 0);
    let warnings: Vec<_> = rt
        .overflow_warnings()
        .into_iter()
        .filter(|w| w.path != "root/split-measure-row")
        .collect();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings: {warnings:?}"
    );
}

#[test]
fn slice2_row_swipe_left_reveals_snooze_and_more_menu_with_44pt_targets() {
    let (_tmp, store, replayed, mut rt) = mobile_runtime();
    let initial_count = rt.state.rows.len();
    assert!(initial_count >= 6);

    let assert_44pt = |rt: &rune::Runtime<NormieApp>, key: &str| {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("expected presented rect for {key}"));
        assert!(
            rect[2] >= 43.9 && rect[3] >= 43.9,
            "mobile target {key} must be >= 44x44 pt, got {}x{}",
            rect[2],
            rect[3]
        );
        rect
    };

    let assert_no_overflow = |rt: &rune::Runtime<NormieApp>, stage: &str| {
        let warnings: Vec<_> = rt
            .overflow_warnings()
            .into_iter()
            .filter(|w| w.path != "root/split-measure-row")
            .collect();
        assert!(
            warnings.is_empty(),
            "unexpected overflow warnings at {stage}: {warnings:?}"
        );
    };

    // 1. Partial swipe left (-110 pt) on row 1 snaps open Snooze + More tray (>= 44 pt targets).
    let target1 = rt.state.rows[1].clone();
    let inner1 = format!("inner-{}-{}", target1.account_id, target1.thread_key);
    let snooze_btn1 = format!("row-snooze-{}-{}", target1.account_id, target1.thread_key);
    let more_btn1 = format!("row-more-{}-{}", target1.account_id, target1.thread_key);
    let (rect1, _) = rt.presented(&inner1).expect("row 1 inner presented");
    let y1 = rect1[1] + rect1[3] * 0.5;

    let _ = rt.take_haptics();
    swipe_touch(&mut rt, 1, (320.0, y1), (210.0, y1), 0.1, true);

    assert_eq!(rt.state.active_split_id, "inbox");
    assert!(rt.state.row_swipe.is_revealed_for(&target1.key));
    let (moved1, _) = rt.presented(&inner1).expect("row 1 shifted left");
    assert!(
        moved1[0] <= rect1[0] - 100.0,
        "row 1 should stay snapped left, start={}, now={}",
        rect1[0],
        moved1[0]
    );
    assert_44pt(&rt, &snooze_btn1);
    assert_44pt(&rt, &more_btn1);
    assert!(
        rt.take_haptics()
            .contains(&Haptic::Impact(ImpactStrength::Light)),
        "crossing left-swipe reveal threshold should emit Impact(Light)"
    );

    // 2. Tap revealed Snooze button -> opens WhenPicker in Snooze mode for target1, fits 393x852, picks preset.
    rt.try_click(&snooze_btn1).expect("tap Snooze action");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.when_picker.open);
    assert_eq!(
        rt.state.when_picker.mode,
        WhenPickerMode::Snooze {
            thread_key: target1.key.clone()
        }
    );
    assert!(rt.find("when-picker-modal").is_some());
    assert_44pt(&rt, "when-picker-close-btn");
    assert_44pt(&rt, "when-picker-choice-0");
    assert_no_overflow(&rt, "when-picker");

    let _ = rt.take_haptics();
    rt.try_click("when-picker-choice-0")
        .expect("tap first Snooze preset");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.when_picker.open);
    assert_eq!(rt.state.rows.len(), initial_count - 1);
    assert!(!rt.state.rows.iter().any(|r| r.key == target1.key));
    assert!(store.next_snooze_wake_at().unwrap().is_some());
    assert!(
        rt.take_haptics()
            .contains(&Haptic::Notify(HapticOutcome::Success)),
        "committing Snooze preset should emit Notify(Success)"
    );

    // 3. Full swipe left (-240 pt) directly opens Snooze WhenPicker; Close button dismisses it.
    let target2 = rt.state.rows[0].clone();
    let inner2 = format!("inner-{}-{}", target2.account_id, target2.thread_key);
    let (rect2, _) = rt.presented(&inner2).expect("row 0 inner presented");
    let y2 = rect2[1] + rect2[3] * 0.5;
    let _ = rt.take_haptics();
    swipe_touch(&mut rt, 2, (340.0, y2), (100.0, y2), 0.5, true);
    assert!(rt.state.when_picker.open);
    assert_eq!(
        rt.state.when_picker.mode,
        WhenPickerMode::Snooze {
            thread_key: target2.key.clone()
        }
    );
    let full_haptics = rt.take_haptics();
    assert!(
        full_haptics.contains(&Haptic::Impact(ImpactStrength::Light))
            && full_haptics.contains(&Haptic::Impact(ImpactStrength::Medium)),
        "full left swipe should emit threshold + open haptics, got {full_haptics:?}"
    );
    rt.try_click("when-picker-close-btn")
        .expect("close WhenPicker");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.when_picker.open);

    // 4. Swipe left -> More -> Mark Unread/Read.
    let was_unread = target2.unread;
    let more_btn2 = format!("row-more-{}-{}", target2.account_id, target2.thread_key);
    swipe_touch(&mut rt, 3, (320.0, y2), (210.0, y2), 1.0, true);
    rt.try_click(&more_btn2).expect("tap More button");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("swipe-more-menu").is_some());
    for key in [
        "swipe-more-label",
        "swipe-more-delete",
        "swipe-more-toggle-read",
        "swipe-more-cancel",
    ] {
        assert_44pt(&rt, key);
    }
    assert_no_overflow(&rt, "swipe-more-menu");

    let _ = rt.take_haptics();
    rt.try_click("swipe-more-toggle-read")
        .expect("tap Mark Read/Unread");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("swipe-more-menu").is_none());
    let updated2 = rt
        .state
        .rows
        .iter()
        .find(|r| r.key == target2.key)
        .expect("target2 still in Inbox");
    assert_ne!(updated2.unread, was_unread);
    assert!(
        rt.take_haptics()
            .contains(&Haptic::Notify(HapticOutcome::Success))
    );

    // 5. Swipe left -> More -> Label -> opens LabelPicker fitting 393x852 and applies "Travel".
    let (rect2b, _) = rt.presented(&inner2).expect("target2 rect");
    let y2b = rect2b[1] + rect2b[3] * 0.5;
    swipe_touch(&mut rt, 4, (320.0, y2b), (210.0, y2b), 1.5, true);
    rt.try_click(&more_btn2).expect("tap More for Label");
    rt.frame(1.0 / 60.0);
    rt.try_click("swipe-more-label").expect("tap Label");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.label_picker.open);
    assert!(rt.find("label-picker-modal").is_some());
    assert_44pt(&rt, "label-picker-item-Travel");
    assert_no_overflow(&rt, "label-picker");

    let _ = rt.take_haptics();
    rt.try_click("label-picker-item-Travel")
        .expect("apply Travel label");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.label_picker.open);
    let labeled2 = rt
        .state
        .rows
        .iter()
        .find(|r| r.key == target2.key)
        .expect("target2 after label");
    assert!(labeled2.tags.labels.iter().any(|l| l == "Travel"));
    assert!(
        rt.take_haptics()
            .contains(&Haptic::Notify(HapticOutcome::Success))
    );

    // 6. Swipe left -> More -> Delete -> removes Thread, shows Undo toast, and Undo restores it.
    let count_before_del = rt.state.rows.len();
    swipe_touch(&mut rt, 5, (320.0, y2b), (210.0, y2b), 2.0, true);
    rt.try_click(&more_btn2).expect("tap More for Delete");
    rt.frame(1.0 / 60.0);
    let _ = rt.take_haptics();
    rt.try_click("swipe-more-delete").expect("tap Delete");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows.len(), count_before_del - 1);
    assert!(!rt.state.rows.iter().any(|r| r.key == target2.key));
    assert!(
        rt.take_haptics()
            .contains(&Haptic::Notify(HapticOutcome::Success))
    );
    let del_toast_id = rt.state.toasts.last().expect("Delete undo toast").id;
    let del_undo_key = format!("toast-undo-{del_toast_id}");
    assert_44pt(&rt, &del_undo_key);
    rt.try_click(&del_undo_key).expect("Undo Delete");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows.len(), count_before_del);
    assert!(rt.state.rows.iter().any(|r| r.key == target2.key));
    assert!(!replayed.lock().unwrap().is_empty());
}

#[test]
fn slice3_row_swipe_preserves_split_swipe_vertical_scroll_and_tap() {
    let (_tmp, _store, _replayed, mut rt) = mobile_runtime();
    assert_eq!(rt.state.active_split_id, "inbox");

    // 1. Horizontal swipe on top-bar-inner switches Splits ("inbox" -> "important" -> "inbox").
    let (top_rect, _) = rt.presented("top-bar-inner").expect("top-bar-inner");
    let top_y = top_rect[1] + top_rect[3] * 0.5;
    swipe_touch(&mut rt, 1, (240.0, top_y), (80.0, top_y), 0.1, true);
    assert_eq!(rt.state.active_split_id, "important");

    swipe_touch(&mut rt, 2, (80.0, top_y), (240.0, top_y), 0.3, true);
    assert_eq!(rt.state.active_split_id, "inbox");

    // 2. Horizontal swipe in empty area below rows (Newsletters Split has 1 row) switches Splits.
    rt.try_click("split-tab-newsletters")
        .expect("switch to newsletters");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows.len(), 1);
    let (scroll_rect, _) = rt.presented("inbox-scroll").expect("inbox-scroll");
    let empty_y = scroll_rect[1] + scroll_rect[3] - 80.0;
    swipe_touch(&mut rt, 3, (320.0, empty_y), (120.0, empty_y), 0.5, true);
    assert_eq!(
        rt.state.active_split_id, "vip",
        "horizontal swipe in empty area below rows should switch Splits"
    );

    // Horizontal swipe on completely empty Split (vip) switches back to newsletters.
    swipe_touch(&mut rt, 4, (80.0, empty_y), (280.0, empty_y), 0.7, true);
    assert_eq!(rt.state.active_split_id, "newsletters");

    let (strip_rect, _) = rt.presented("split-room").expect("split-room presented");
    let strip_y = strip_rect[1] + strip_rect[3] * 0.5;
    swipe_touch(&mut rt, 10, (60.0, strip_y), (320.0, strip_y), 0.8, true);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    rt.try_click("split-tab-inbox").expect("return to inbox");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_split_id, "inbox");

    // 3. Vertical scroll starting on a row pans vertically without triggering row swipe or Split switch.
    let first = rt.state.rows[0].clone();
    let first_key = format!("row-{}-{}", first.account_id, first.thread_key);
    let (first_rect, _) = rt.presented(&first_key).expect("first row presented");
    swipe_touch(&mut rt, 5, (196.0, 620.0), (198.0, 240.0), 0.9, true);
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert_eq!(rt.state.active_split_id, "inbox");
    assert!(rt.state.row_swipe.active_key.is_none());
    let scrolled_off = rt
        .presented(&first_key)
        .is_none_or(|(r, _)| r[1] + r[3] <= scroll_rect[1] + 1.0);
    assert!(scrolled_off, "list should scroll vertically");
    assert!(rt.scroll_to_top());
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let _ = first_rect;

    // 4. Swiping row 0 open, then swiping row 1 open resets row 0.
    //    Tapping revealed row 1 closes its tray without opening Reader; tapping again opens Reader.
    let r0 = rt.state.rows[0].clone();
    let r1 = rt.state.rows[1].clone();
    let (rect0, _) = rt
        .presented(&format!("inner-{}-{}", r0.account_id, r0.thread_key))
        .expect("r0 presented");
    let (rect1, _) = rt
        .presented(&format!("inner-{}-{}", r1.account_id, r1.thread_key))
        .expect("r1 presented");
    let y0 = rect0[1] + rect0[3] * 0.5;
    let y1 = rect1[1] + rect1[3] * 0.5;

    swipe_touch(&mut rt, 6, (320.0, y0), (210.0, y0), 1.5, true);
    assert!(rt.state.row_swipe.is_revealed_for(&r0.key));

    swipe_touch(&mut rt, 7, (320.0, y1), (210.0, y1), 1.8, true);
    assert!(!rt.state.row_swipe.is_revealed_for(&r0.key));
    assert!(rt.state.row_swipe.is_revealed_for(&r1.key));

    // Tap revealed row 1 -> closes swipe tray, does NOT open Reader.
    let inner1 = format!("inner-{}-{}", r1.account_id, r1.thread_key);
    rt.try_click(&inner1).expect("tap revealed row 1");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.row_swipe.is_revealed_for(&r1.key));
    assert!(rt.state.reader.is_none());

    // Tap closed row 1 -> opens Reader.
    rt.try_click(&inner1).expect("tap closed row 1");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.reader.is_some());
}
