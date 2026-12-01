use chrono::{DateTime, Datelike, Utc};

use crate::prs::{ChecksSummary, PrItem, PrState};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn relative_when(timestamp: &str, now: DateTime<Utc>) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(timestamp) else {
        return String::new();
    };
    let then = parsed.with_timezone(&Utc);
    let age = now.signed_duration_since(then);
    let minutes = age.num_minutes();
    if minutes < 1 {
        return "just now".to_string();
    }
    if minutes < 60 {
        return plural(minutes, "minute");
    }
    let hours = age.num_hours();
    if hours < 24 {
        return plural(hours, "hour");
    }
    let days = age.num_days();
    if days < 7 {
        return plural(days, "day");
    }
    if days < 30 {
        return plural(days / 7, "week");
    }
    let month = MONTHS[then.month0() as usize];
    if then.year() == now.year() {
        format!("on {month} {}", then.day())
    } else {
        format!("on {month} {}, {}", then.day(), then.year())
    }
}

fn plural(count: i64, unit: &str) -> String {
    if count == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{count} {unit}s ago")
    }
}

pub fn state_glyph(pr: &PrItem) -> char {
    match (pr.state, pr.is_draft) {
        (PrState::Merged, _) => '✓',
        (PrState::Closed, _) => '✗',
        (PrState::Open, true) => '◌',
        (PrState::Open, false) => '⇅',
    }
}

pub fn checks_text(checks: &ChecksSummary) -> String {
    if checks.total == 0 {
        return String::new();
    }
    let glyph = if checks.failing > 0 {
        '✗'
    } else if checks.pending > 0 {
        '●'
    } else {
        '✓'
    };
    format!("{glyph} {}/{}", checks.passed, checks.total)
}

pub fn meta_line(pr: &PrItem, now: DateTime<Utc>) -> String {
    let (verb, stamp) = match pr.state {
        PrState::Merged => ("merged", pr.merged_at.as_deref().unwrap_or(&pr.created_at)),
        PrState::Closed => ("closed", pr.closed_at.as_deref().unwrap_or(&pr.created_at)),
        PrState::Open => ("opened", pr.created_at.as_str()),
    };
    let mut line = format!(
        "#{} · {} {verb} {}",
        pr.number,
        pr.author,
        relative_when(stamp, now)
    );
    let checks = checks_text(&pr.checks);
    if !checks.is_empty() {
        line.push_str(" · ");
        line.push_str(&checks);
    }
    line
}
