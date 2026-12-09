use chrono::{Datelike, FixedOffset, TimeZone, Timelike};
use normie_core::when::{describe_when, parse_when, suggestions};

fn now_fixture() -> chrono::DateTime<FixedOffset> {
    // Friday 27 Nov 2026, 10:30 UTC+0.
    let tz = FixedOffset::east_opt(0).unwrap();
    tz.with_ymd_and_hms(2026, 11, 27, 10, 30, 0).unwrap()
}

fn when_fmt(input: &str) -> Option<String> {
    let now = now_fixture();
    parse_when(input, &now).map(|d| {
        format!(
            "{}-{}-{} {}:{:02}",
            d.year(),
            d.month(),
            d.day(),
            d.hour(),
            d.minute()
        )
    })
}

#[test]
fn parses_relative_times() {
    assert_eq!(
        when_fmt("in 20 minutes").as_deref(),
        Some("2026-11-27 10:50")
    );
    assert_eq!(when_fmt("2h").as_deref(), Some("2026-11-27 12:30"));
    assert_eq!(when_fmt("in 2 hours").as_deref(), Some("2026-11-27 12:30"));
    assert_eq!(
        when_fmt("in 1.5 hours").as_deref(),
        Some("2026-11-27 12:00")
    );
    assert_eq!(when_fmt("in 3 days").as_deref(), Some("2026-11-30 10:30"));
    assert_eq!(when_fmt("a week").as_deref(), Some("2026-12-4 10:30"));
}

#[test]
fn parses_named_days_and_weekdays_with_optional_times() {
    assert_eq!(when_fmt("later today").as_deref(), Some("2026-11-27 13:30"));
    assert_eq!(when_fmt("tomorrow").as_deref(), Some("2026-11-28 8:00"));
    assert_eq!(
        when_fmt("tomorrow morning").as_deref(),
        Some("2026-11-28 8:00")
    );
    assert_eq!(when_fmt("tomorrow 9").as_deref(), Some("2026-11-28 9:00"));
    assert_eq!(
        when_fmt("Tomorrow at 2:15pm").as_deref(),
        Some("2026-11-28 14:15")
    );
    assert_eq!(when_fmt("tonight").as_deref(), Some("2026-11-27 20:00"));
    assert_eq!(
        when_fmt("this evening").as_deref(),
        Some("2026-11-27 18:00")
    );
    assert_eq!(
        when_fmt("this afternoon").as_deref(),
        Some("2026-11-27 14:00")
    );
    assert_eq!(when_fmt("monday").as_deref(), Some("2026-11-30 8:00"));
    assert_eq!(when_fmt("fri 9am").as_deref(), Some("2026-12-4 9:00"));
    assert_eq!(when_fmt("next week").as_deref(), Some("2026-11-30 8:00"));
    assert_eq!(when_fmt("this weekend").as_deref(), Some("2026-11-28 9:00"));
    assert_eq!(when_fmt("next month").as_deref(), Some("2026-12-1 8:00"));
}

#[test]
fn parses_standalone_time_as_next_occurrence() {
    assert_eq!(when_fmt("14:30").as_deref(), Some("2026-11-27 14:30"));
    assert_eq!(when_fmt("9am").as_deref(), Some("2026-11-28 9:00"));
    assert_eq!(when_fmt("at 3").as_deref(), Some("2026-11-27 15:00"));
    assert_eq!(when_fmt("noon").as_deref(), Some("2026-11-27 12:00"));
}

#[test]
fn parses_human_and_iso_dates_rolling_past_dates_into_next_year() {
    assert_eq!(when_fmt("dec 3").as_deref(), Some("2026-12-3 8:00"));
    assert_eq!(when_fmt("dec 3 8am").as_deref(), Some("2026-12-3 8:00"));
    assert_eq!(
        when_fmt("dec 3 at 14:00").as_deref(),
        Some("2026-12-3 14:00")
    );
    assert_eq!(
        when_fmt("3 december 8pm").as_deref(),
        Some("2026-12-3 20:00")
    );
    assert_eq!(
        when_fmt("december 3rd at 9").as_deref(),
        Some("2026-12-3 9:00")
    );
    assert_eq!(when_fmt("jan 5").as_deref(), Some("2027-1-5 8:00"));
    assert_eq!(when_fmt("12/24").as_deref(), Some("2026-12-24 8:00"));
    assert_eq!(
        when_fmt("2027-02-01 10:00").as_deref(),
        Some("2027-2-1 10:00")
    );
}

#[test]
fn refuses_nonsense_and_past_times() {
    for s in [
        "",
        "whenever",
        "feb 30",
        "today 9am",
        "25:00",
        "tomorrow at 13pm",
        "2026-11-01",
        "blursday",
    ] {
        assert_eq!(when_fmt(s), None, "expected None for {s:?}");
    }
}

#[test]
fn suggests_presets_in_the_future_and_describes_them() {
    let now = now_fixture();
    let list = suggestions(&now);
    let labels: Vec<&str> = list.iter().map(|(l, _)| *l).collect();
    assert_eq!(
        labels,
        vec!["Later today", "This evening", "Tomorrow", "Next week"]
    );
    assert!(list.iter().all(|(_, dt)| dt > &now));

    let today_afternoon = parse_when("15:30", &now).unwrap();
    assert_eq!(describe_when(&today_afternoon, &now, false), "Today, 15:30");
    assert_eq!(
        describe_when(&today_afternoon, &now, true),
        "Today, 3:30 PM"
    );

    let tomorrow = parse_when("tomorrow 9am", &now).unwrap();
    assert_eq!(describe_when(&tomorrow, &now, true), "Tomorrow, 9:00 AM");

    let next_week = parse_when("monday", &now).unwrap();
    assert_eq!(describe_when(&next_week, &now, true), "Monday, 8:00 AM");

    let later_date = parse_when("dec 4 9am", &now).unwrap();
    assert_eq!(
        describe_when(&later_date, &now, true),
        "Fri, Dec 4, 9:00 AM"
    );

    let next_year = parse_when("jan 5 8am", &now).unwrap();
    assert_eq!(
        describe_when(&next_year, &now, true),
        "Tue, Jan 5, 2027, 8:00 AM"
    );
}
