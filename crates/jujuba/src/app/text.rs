//! The wording that the app's rows and messages share.

use jiff::{
    Span, Unit,
    fmt::friendly::{Designator, Spacing, SpanPrinter},
    tz::TimeZone,
};

/// `count` and `noun`, in the plural unless `count` is 1, such as `1 commit` or `2 commits`.
pub(crate) fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// How long ago `then` was at `now`, as a person says it, such as `5 minutes ago` or `3 months ago`.
pub(crate) fn age_text(then: jiff::Timestamp, now: jiff::Timestamp) -> String {
    const PRINTER: SpanPrinter = SpanPrinter::new()
        .designator(Designator::Verbose)
        .spacing(Spacing::BetweenUnitsAndDesignators);

    let age = age(then, now);

    if age.is_zero() {
        "just now".to_owned()
    } else {
        PRINTER.span_to_string(&age)
    }
}

/// How long before `now` `then` was, as a negative span of whole units of the largest unit that fits, from minutes to
/// years, or an empty span within the first minute and for a time after `now`. The [`age_text`] changes exactly when
/// it changes.
pub(crate) fn age(then: jiff::Timestamp, now: jiff::Timestamp) -> Span {
    if then >= now {
        return Span::new();
    }

    // The calendar units need a time zone, and the age reads the same in any.
    let (then, now) = (
        then.to_zoned_datetime(TimeZone::UTC),
        now.to_zoned_datetime(TimeZone::UTC),
    );
    let Ok(age) = now.until((Unit::Year, &then)) else {
        return Span::new();
    };

    match (age.get_years(), age.get_months(), age.get_days(), age.get_hours()) {
        (0, 0, 0, 0) => Span::new().minutes(age.get_minutes()),
        (0, 0, 0, hours) => Span::new().hours(hours),
        (0, 0, days, _) => Span::new().days(days),
        (0, months, ..) => Span::new().months(months),
        (years, ..) => Span::new().years(years),
    }
}
