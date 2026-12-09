//! Natural-language date/time parsing and formatting for `Snooze`, `Reminder`, and `Send Later`
//! (`src/core/when.ts` parity).

use chrono::{
    DateTime, Datelike, Duration as ChronoDuration, Local, NaiveDate, NaiveTime, TimeZone,
    Timelike, Weekday,
};

const DAYS: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];

const SHORT_DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const FULL_DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A day with no time given defaults to the start of the working day (8:00 AM).
const MORNING_HOUR: u32 = 8;

/// A preset schedule choice shown in `WhenPicker` before anything is typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhenSuggestion {
    pub label: &'static str,
    pub at_ms: i64,
}

fn weekday_sun0(wd: Weekday) -> i64 {
    i64::from(wd.num_days_from_sunday())
}

fn day_index(w: &str) -> Option<usize> {
    if w.len() < 3 {
        return None;
    }
    DAYS.iter().position(|d| d.starts_with(w))
}

fn month_index(w: &str) -> Option<u32> {
    if w.len() < 3 {
        return None;
    }
    MONTHS
        .iter()
        .position(|m| m.starts_with(w))
        .map(|i| i as u32 + 1)
}

fn normalize_input(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.trim().to_ascii_lowercase().chars().collect();
    let mut prev_space = false;
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if ch == ',' {
            continue;
        } else if ch == '.' {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_digit = i + 1 < chars.len() && chars[i + 1].is_ascii_digit();
            if prev_digit && next_digit {
                out.push('.');
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// Parses `"9"`, `"9am"`, `"9:30"`, `"21:15"`, `"8 pm"`, `"noon"`, `"midnight"`,
/// `"morning"`, `"afternoon"`, `"evening"`, `"night"` -> `(hour, minute)`.
fn parse_time(s: &str) -> Option<(u32, u32)> {
    let s = s.trim();
    match s {
        "noon" => return Some((12, 0)),
        "midnight" => return Some((0, 0)),
        "morning" => return Some((8, 0)),
        "afternoon" => return Some((14, 0)),
        "evening" => return Some((18, 0)),
        "night" => return Some((20, 0)),
        _ => {}
    }

    let (num_part, ap) = if let Some(rest) = s.strip_suffix("am") {
        (rest.trim(), Some('a'))
    } else if let Some(rest) = s.strip_suffix("pm") {
        (rest.trim(), Some('p'))
    } else if let Some(rest) = s.strip_suffix('a') {
        if rest
            .trim()
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit())
        {
            (rest.trim(), Some('a'))
        } else {
            return None;
        }
    } else if let Some(rest) = s.strip_suffix('p') {
        if rest
            .trim()
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit())
        {
            (rest.trim(), Some('p'))
        } else {
            return None;
        }
    } else {
        (s, None)
    };

    let (hour_str, min_str, has_colon) = match num_part.split_once(':') {
        Some((h, m)) => (h, Some(m), true),
        None => (num_part, None, false),
    };

    if hour_str.is_empty() || hour_str.len() > 2 || !hour_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut h: u32 = hour_str.parse().ok()?;
    let min: u32 = match min_str {
        Some(ms) => {
            if ms.len() != 2 || !ms.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            ms.parse().ok()?
        }
        None => 0,
    };

    if min > 59 || h > 23 {
        return None;
    }
    if let Some(ap_ch) = ap {
        if !(1..=12).contains(&h) {
            return None;
        }
        if ap_ch == 'p' && h != 12 {
            h += 12;
        } else if ap_ch == 'a' && h == 12 {
            h = 0;
        }
    } else if !has_colon && (1..=6).contains(&h) {
        // Bare small number is afternoon ("at 3" -> 3pm); 7-12 stay as said.
        h += 12;
    }
    Some((h, min))
}

fn strip_ordinal(w: &str) -> &str {
    for suffix in ["st", "nd", "rd", "th"] {
        if let Some(stem) = w.strip_suffix(suffix)
            && !stem.is_empty()
            && stem.len() <= 2
            && stem.bytes().all(|b| b.is_ascii_digit())
        {
            return stem;
        }
    }
    w
}

fn is_day_of_month_token(w: &str) -> bool {
    let stem = strip_ordinal(w);
    (1..=2).contains(&stem.len()) && stem.bytes().all(|b| b.is_ascii_digit())
}

struct SplitTime<'a> {
    day: &'a str,
    time: Option<(u32, u32)>,
    bad: bool,
}

fn split_time(s: &str) -> SplitTime<'_> {
    let tokens: Vec<(usize, &str)> = {
        let mut out = Vec::new();
        let mut start = None;
        for (idx, ch) in s.char_indices() {
            if ch.is_whitespace() {
                if let Some(st) = start.take() {
                    out.push((st, &s[st..idx]));
                }
            } else if start.is_none() {
                start = Some(idx);
            }
        }
        if let Some(st) = start {
            out.push((st, &s[st..]));
        }
        out
    };

    if tokens.len() < 2 {
        return SplitTime {
            day: s,
            time: None,
            bad: false,
        };
    }

    // Try taking trailing 1 or 2 tokens as a time expression (e.g. "9am", "8 pm", "noon", "morning").
    let candidates: &[usize] = if tokens.len() >= 3 { &[2, 1] } else { &[1] };
    for &take in candidates {
        let split_idx = tokens.len() - take;
        let time_start = tokens[split_idx].0;
        let time_text = &s[time_start..];
        if take == 2 {
            let first = tokens[split_idx].1;
            let second = tokens[split_idx + 1].1;
            if !first.bytes().all(|b| b.is_ascii_digit() || b == b':')
                || !matches!(second, "am" | "pm" | "a" | "p")
            {
                continue;
            }
        }

        // Preserve "this evening" / "this afternoon" as full named phrases.
        if take == 1
            && split_idx == 1
            && tokens[0].1 == "this"
            && matches!(time_text, "evening" | "afternoon")
        {
            continue;
        }

        let Some(parsed_time) = parse_time(time_text) else {
            continue;
        };

        let mut day_end_idx = split_idx;
        let mut has_at_kw = false;
        if day_end_idx > 0 && tokens[day_end_idx - 1].1 == "at" {
            has_at_kw = true;
            day_end_idx -= 1;
        }
        if day_end_idx == 0 {
            // Something like "at 3" -> day is "at" (handled as standalone time with "at")
            return SplitTime {
                day: "at",
                time: Some(parsed_time),
                bad: false,
            };
        }

        let day_end_byte = tokens[day_end_idx - 1].0 + tokens[day_end_idx - 1].1.len();
        let day_text = s[..day_end_byte].trim();
        let last_word = tokens[day_end_idx - 1].1;
        let prev_word = if day_end_idx >= 2 {
            tokens[day_end_idx - 2].1
        } else {
            ""
        };

        // "dec 3 8am": number before time is day of month.
        let day_of_month = is_day_of_month_token(last_word) && month_index(prev_word).is_some();
        // "dec 3" is a date, not December at 3.
        let bare_digits_time =
            !time_text.is_empty() && time_text.bytes().all(|b| b.is_ascii_digit());
        let date_number = bare_digits_time && month_index(last_word).is_some() && !has_at_kw;
        let last_all_digits =
            !last_word.is_empty() && last_word.bytes().all(|b| b.is_ascii_digit());

        if !date_number && (!last_all_digits || day_of_month) {
            return SplitTime {
                day: day_text,
                time: Some(parsed_time),
                bad: false,
            };
        }
    }

    // Detect malformed trailing time after "at" (e.g. "tomorrow at 13pm")
    if let Some((idx, _)) = tokens
        .iter()
        .enumerate()
        .rev()
        .find(|(_, (_, t))| *t == "at")
        && idx + 1 < tokens.len()
    {
        return SplitTime {
            day: s,
            time: None,
            bad: true,
        };
    }

    SplitTime {
        day: s,
        time: None,
        bad: false,
    }
}

fn parse_relative<Tz: TimeZone>(s: &str, now: &DateTime<Tz>) -> Option<DateTime<Tz>> {
    let rest = s.strip_prefix("in ").unwrap_or(s).trim();
    let split_pos = rest.find(|c: char| !c.is_ascii_digit() && c != '.');
    let (amount_str, unit_raw) = match split_pos {
        Some(0) => {
            // Maybe "a week" or "an hour"
            let (word, tail) = rest.split_once(' ')?;
            (word, tail.trim())
        }
        Some(pos) => (&rest[..pos], rest[pos..].trim()),
        None => return None,
    };

    let n: f64 = match amount_str {
        "a" | "an" => 1.0,
        other => other.parse().ok()?,
    };
    if !n.is_finite() || n <= 0.0 {
        return None;
    }

    let unit_ms: f64 = match unit_raw {
        "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
        "d" | "day" | "days" => 86_400_000.0,
        "w" | "wk" | "wks" | "week" | "weeks" => 7.0 * 86_400_000.0,
        _ => return None,
    };

    let delta_ms = (n * unit_ms).round() as i64;
    let dt = now.clone() + ChronoDuration::milliseconds(delta_ms);
    (dt > *now).then_some(dt)
}

fn at_date_time<Tz: TimeZone>(
    tz: &Tz,
    date: NaiveDate,
    hour: u32,
    minute: u32,
) -> Option<DateTime<Tz>> {
    let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
    let ndt = date.and_time(time);
    tz.from_local_datetime(&ndt)
        .single()
        .or_else(|| tz.from_local_datetime(&ndt).earliest())
}

fn parse_iso<Tz: TimeZone>(s: &str, now: &DateTime<Tz>) -> Option<DateTime<Tz>> {
    let (date_part, time_part) = match s.split_once(' ') {
        Some((d, t)) => (d, Some(t.trim())),
        None => (s, None),
    };
    let mut parts = date_part.split('-');
    let y_str = parts.next()?;
    let m_str = parts.next()?;
    let d_str = parts.next()?;
    if parts.next().is_some()
        || y_str.len() != 4
        || !(1..=2).contains(&m_str.len())
        || !(1..=2).contains(&d_str.len())
    {
        return None;
    }
    let year: i32 = y_str.parse().ok()?;
    let month: u32 = m_str.parse().ok()?;
    let day: u32 = d_str.parse().ok()?;
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let (h, m) = match time_part {
        Some(t) => parse_time(t.strip_prefix("at ").unwrap_or(t).trim())?,
        None => (MORNING_HOUR, 0),
    };
    let dt = at_date_time(&now.timezone(), date, h, m)?;
    (dt > *now).then_some(dt)
}

fn parse_month_day(day: &str) -> Option<(u32, u32)> {
    let parts: Vec<&str> = day.split_whitespace().collect();
    if parts.len() == 2 {
        if let Some(m) = month_index(parts[0])
            && is_day_of_month_token(parts[1])
        {
            let d: u32 = strip_ordinal(parts[1]).parse().ok()?;
            return Some((m, d));
        }
        if is_day_of_month_token(parts[0])
            && let Some(m) = month_index(parts[1])
        {
            let d: u32 = strip_ordinal(parts[0]).parse().ok()?;
            return Some((m, d));
        }
    } else if parts.len() == 1
        && let Some((m_str, d_str)) = parts[0].split_once('/')
        && (1..=2).contains(&m_str.len())
        && (1..=2).contains(&d_str.len())
        && m_str.bytes().all(|b| b.is_ascii_digit())
        && d_str.bytes().all(|b| b.is_ascii_digit())
    {
        let m: u32 = m_str.parse().ok()?;
        let d: u32 = d_str.parse().ok()?;
        return Some((m, d));
    }
    None
}

/// Parses natural-language schedule expressions (e.g. `"tomorrow 9"`, `"in 2 hours"`, `"dec 3 8am"`).
///
/// Results are always strictly after `now`; returns `None` if unparseable or in the past.
pub fn parse_when<Tz: TimeZone>(text: &str, now: &DateTime<Tz>) -> Option<DateTime<Tz>> {
    let s = normalize_input(text);
    if s.is_empty() {
        return None;
    }
    let future = |dt: Option<DateTime<Tz>>| dt.filter(|d| d > now);

    if let Some(rel) = parse_relative(&s, now) {
        return Some(rel);
    }

    if s.len() >= 8 && s.as_bytes()[0..4].iter().all(u8::is_ascii_digit) && s.as_bytes()[4] == b'-'
    {
        return parse_iso(&s, now);
    }

    let split = split_time(&s);
    if split.bad {
        return None;
    }
    let alone = if split.time.is_none() {
        parse_time(split.day)
    } else {
        None
    };
    let day = if alone.is_some() { "" } else { split.day };
    let time = alone.or(split.time);

    if day.is_empty() || day == "today" || day == "at" {
        let (h, m) = time.or_else(|| if day == "today" { None } else { parse_time(&s) })?;
        let today = now.date_naive();
        let d = at_date_time(&now.timezone(), today, h, m)?;
        if day == "today" {
            return future(Some(d));
        }
        if d > *now {
            return Some(d);
        }
        let tomorrow = today + ChronoDuration::days(1);
        return at_date_time(&now.timezone(), tomorrow, h, m);
    }

    let today = now.date_naive();
    let tz = now.timezone();
    let (def_h, def_m) = time.unwrap_or((MORNING_HOUR, 0));

    let named: Option<DateTime<Tz>> = match day {
        "tomorrow" => {
            let d = today + ChronoDuration::days(1);
            at_date_time(&tz, d, def_h, def_m)
        }
        "tonight" => {
            let (h, m) = time.unwrap_or((20, 0));
            at_date_time(&tz, today, h, m)
        }
        "this evening" => {
            let (h, m) = time.unwrap_or((18, 0));
            at_date_time(&tz, today, h, m)
        }
        "this afternoon" => {
            let (h, m) = time.unwrap_or((14, 0));
            at_date_time(&tz, today, h, m)
        }
        "later today" | "later" => Some(now.clone() + ChronoDuration::hours(3)),
        "next week" => {
            let wd = weekday_sun0(now.weekday());
            let mut ahead = (8 - wd) % 7;
            if ahead == 0 {
                ahead = 7;
            }
            at_date_time(&tz, today + ChronoDuration::days(ahead), def_h, def_m)
        }
        "weekend" | "this weekend" => {
            let (h, m) = time.unwrap_or((9, 0));
            let wd = weekday_sun0(now.weekday());
            let mut ahead = (6 - wd + 7) % 7;
            if ahead == 0 {
                ahead = 7;
            }
            at_date_time(&tz, today + ChronoDuration::days(ahead), h, m)
        }
        "next month" => {
            let (ny, nm) = if today.month() == 12 {
                (today.year() + 1, 1)
            } else {
                (today.year(), today.month() + 1)
            };
            let first = NaiveDate::from_ymd_opt(ny, nm, 1)?;
            at_date_time(&tz, first, def_h, def_m)
        }
        _ => None,
    };
    if named.is_some() {
        return future(named);
    }

    // Weekdays: "monday", "next fri", "on tuesday" -> next occurrence after today.
    let wd_word = day
        .strip_prefix("next ")
        .or_else(|| day.strip_prefix("on "))
        .unwrap_or(day);
    if !wd_word.contains(' ')
        && let Some(target_wd) = day_index(wd_word)
    {
        let mut ahead = (target_wd as i64 - weekday_sun0(now.weekday()) + 7) % 7;
        if ahead == 0 {
            ahead = 7;
        }
        return future(at_date_time(
            &tz,
            today + ChronoDuration::days(ahead),
            def_h,
            def_m,
        ));
    }

    // Dates: "dec 3", "3 dec", "december 3rd", "12/3".
    if let Some((month, date_num)) = parse_month_day(day)
        && (1..=12).contains(&month)
        && date_num >= 1
    {
        let target_date = NaiveDate::from_ymd_opt(today.year(), month, date_num)?;
        let mut d = at_date_time(&tz, target_date, def_h, def_m)?;
        if d <= *now {
            let next_year_date = NaiveDate::from_ymd_opt(today.year() + 1, month, date_num)?;
            d = at_date_time(&tz, next_year_date, def_h, def_m)?;
        }
        return Some(d);
    }

    None
}

/// Parses `text` relative to `now_ms` (epoch milliseconds) in the local timezone.
pub fn parse_when_ms(text: &str, now_ms: i64) -> Option<i64> {
    let now = Local.timestamp_millis_opt(now_ms).single()?;
    parse_when(text, &now).map(|dt| dt.timestamp_millis())
}

/// Returns preset `WhenPicker` suggestions strictly after `now`.
pub fn suggestions<Tz: TimeZone>(now: &DateTime<Tz>) -> Vec<(&'static str, DateTime<Tz>)> {
    let mut out: Vec<(&'static str, DateTime<Tz>)> = Vec::new();
    let mut push = |label: &'static str, text: &str| {
        if let Some(dt) = parse_when(text, now)
            && !out
                .iter()
                .any(|(_, existing)| existing.timestamp_millis() == dt.timestamp_millis())
        {
            out.push((label, dt));
        }
    };

    if now.hour() < 17 {
        push("Later today", "later today");
    }
    if now.hour() < 19 {
        push("This evening", "tonight");
    }
    push("Tomorrow", "tomorrow");
    let wd = weekday_sun0(now.weekday());
    if (1..=4).contains(&wd) {
        push("This weekend", "this weekend");
    }
    push("Next week", "next week");
    out
}

/// Returns preset `WhenPicker` suggestions relative to `now_ms` in the local timezone.
pub fn suggestions_ms(now_ms: i64) -> Vec<WhenSuggestion> {
    let Some(now) = Local.timestamp_millis_opt(now_ms).single() else {
        return Vec::new();
    };
    suggestions(&now)
        .into_iter()
        .map(|(label, dt)| WhenSuggestion {
            label,
            at_ms: dt.timestamp_millis(),
        })
        .collect()
}

fn format_clock_time<Tz: TimeZone>(at: &DateTime<Tz>, hour12: bool) -> String {
    let h = at.hour();
    let m = at.minute();
    if !hour12 {
        return format!("{h}:{m:02}");
    }
    let suffix = if h < 12 { "AM" } else { "PM" };
    let h12 = match h % 12 {
        0 => 12,
        other => other,
    };
    format!("{h12}:{m:02} {suffix}")
}

/// Formats `at` relative to `now` (e.g. `"Today, 3:30 PM"`, `"Tomorrow, 8:00 AM"`, `"Fri, Dec 4, 9:00 AM"`).
pub fn describe_when<Tz: TimeZone>(at: &DateTime<Tz>, now: &DateTime<Tz>, hour12: bool) -> String {
    let time = format_clock_time(at, hour12);
    let days = at
        .date_naive()
        .signed_duration_since(now.date_naive())
        .num_days();
    if days == 0 {
        return format!("Today, {time}");
    }
    if days == 1 {
        return format!("Tomorrow, {time}");
    }
    let wd = weekday_sun0(at.weekday()) as usize;
    if (2..7).contains(&days) {
        return format!("{}, {time}", FULL_DAYS[wd]);
    }
    let short_wd = SHORT_DAYS[wd];
    let short_mon = SHORT_MONTHS[(at.month() - 1) as usize];
    if at.year() != now.year() {
        format!(
            "{short_wd}, {short_mon} {}, {}, {time}",
            at.day(),
            at.year()
        )
    } else {
        format!("{short_wd}, {short_mon} {}, {time}", at.day())
    }
}

/// Formats `at_ms` relative to `now_ms` in the local timezone.
pub fn describe_when_ms(at_ms: i64, now_ms: i64, hour12: bool) -> String {
    let (Some(at), Some(now)) = (
        Local.timestamp_millis_opt(at_ms).single(),
        Local.timestamp_millis_opt(now_ms).single(),
    ) else {
        return String::new();
    };
    describe_when(&at, &now, hour12)
}
