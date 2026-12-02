//! Cell decoder for `PostgreSQL` rows.
//!
//! Maps each column's type name to a [`Cell`]; JSON shapes are owned by
//! [`encode`](crate::cell::encode). Type names are normalized to uppercase
//! because sqlx may return either case depending on the query context.
//! Integer types use size-specific Rust types (`i16`, `i32`, `i64`) because
//! sqlx enforces strict type matching for `PostgreSQL`. `TIMESTAMPTZ` is
//! parsed from its text form, offset included, into `Cell::DateTimeUtc`. `MONEY` arrives as text (sqlx uses
//! simple-query for parameterless statements) and is parsed locale-aware
//! into `Cell::Decimal`, like `NUMERIC`.

use std::str::FromStr;

use bigdecimal::BigDecimal;
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgRow, PgValueFormat};
use sqlx::types::time::{Date, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

use crate::prelude::*;

/// Parses a locale-formatted Postgres `MONEY` text value into a `BigDecimal`.
///
/// Strips currency symbol and grouping separators (everything except digits,
/// `.`, and `-`), then parses what remains. Tuned for the en_US.UTF-8
/// `lc_monetary` default — locales using `,` as decimal separator are not
/// supported.
fn parse_pg_money_text(text: &str) -> Option<BigDecimal> {
    let cleaned: String = text.chars().filter(|c| matches!(c, '0'..='9' | '.' | '-')).collect();
    BigDecimal::from_str(&cleaned).ok()
}

/// Parses a Postgres `TIMESTAMPTZ` text value, offset included, into UTC.
///
/// Reads `YYYY-MM-DD HH:MM:SS[.fraction]±HH[:MM[:SS]]`. sqlx's own text
/// decoder fails on whole seconds and ignores the offset. `None` for
/// anything else (`infinity`, `BC` dates, years past 9999), which callers
/// keep as text.
fn parse_pg_timestamptz_text(text: &str) -> Option<OffsetDateTime> {
    let (datetime, offset) = text.split_at(text.rfind(['+', '-']).filter(|&at| at > 10)?);
    let (date, time) = datetime.split_once(' ')?;

    let mut parts = date.split('-');
    let year = number(parts.next()?)?;
    let month = u8::try_from(number(parts.next()?)?).ok()?;
    let day = u8::try_from(number(parts.next()?)?).ok()?;
    if parts.next().is_some() {
        return None;
    }
    let date = Date::from_calendar_date(year, month.try_into().ok()?, day).ok()?;

    let (clock, fraction) = time.split_once('.').map_or((time, None), |(clock, f)| (clock, Some(f)));
    let [hour, minute, second] = fields(clock)?;
    let nano = match fraction {
        None => 0,
        Some(digits) => number(digits)? * 10_i32.pow(9 - u32::try_from(digits.len()).ok()?),
    };
    let time = Time::from_hms_nano(hour, minute, second, u32::try_from(nano).ok()?).ok()?;

    let negative = offset.starts_with('-');
    let mut zone = offset[1..].split(':');
    let mut field = || -> Option<i8> {
        let value = zone.next().map_or(Some(0), |part| i8::try_from(number(part)?).ok())?;
        Some(if negative { -value } else { value })
    };
    let offset = UtcOffset::from_hms(field()?, field()?, field()?).ok()?;
    if zone.next().is_some() {
        return None;
    }

    PrimitiveDateTime::new(date, time)
        .assume_offset(offset)
        .checked_to_offset(UtcOffset::UTC)
}

/// Reads the `HH:MM:SS` fields of a time.
fn fields(clock: &str) -> Option<[u8; 3]> {
    let mut parts = clock.split(':');
    let mut field = || u8::try_from(number(parts.next()?)?).ok();
    let fields = [field()?, field()?, field()?];
    parts.next().is_none().then_some(fields)
}

/// Reads an unsigned decimal of one to nine ASCII digits.
fn number(digits: &str) -> Option<i32> {
    if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

impl DecodeCell for PgRow {
    fn decode_cell(&self, idx: usize, type_name: &str) -> Option<Cell> {
        match type_name.to_ascii_uppercase().as_str() {
            "BOOL" => self.try_get(idx).ok().map(Cell::Bool),

            "INT8" => self.try_get(idx).ok().map(Cell::Int),

            "INT4" => self.try_get(idx).ok().map(|v: i32| Cell::Int(v.into())),

            "OID" => self.try_get(idx).ok().map(|v: Oid| Cell::UInt(v.0.into())),

            "INT2" => self.try_get(idx).ok().map(|v: i16| Cell::Int(v.into())),

            "NUMERIC" => self.try_get(idx).ok().map(Cell::Decimal),

            // dbmcp passes raw `&str` queries → sqlx uses Postgres' simple-query
            // (text) protocol, where `PgMoney` errors out (binary-only). Parse the
            // locale-formatted text form ($1,234.56, -$99.99) directly — assumes the
            // en_US.UTF-8 lc_monetary default (`$` symbol, `.` decimal).
            "MONEY" => text_value(self, idx).and_then(parse_pg_money_text).map(Cell::Decimal),

            "FLOAT4" => self.try_get(idx).ok().map(Cell::Float32),

            "FLOAT8" => self.try_get(idx).ok().map(Cell::Float64),

            "BYTEA" => self.try_get(idx).ok().map(Cell::Bytes),

            "JSON" | "JSONB" => self.try_get(idx).ok().map(Cell::Json),

            "DATE" => self.try_get(idx).ok().map(Cell::Date),

            "TIME" => self.try_get(idx).ok().map(Cell::Time),

            "TIMESTAMP" => self.try_get(idx).ok().map(Cell::DateTime),

            // sqlx's text decoder fails on whole seconds and drops the offset.
            "TIMESTAMPTZ" => text_value(self, idx)
                .and_then(parse_pg_timestamptz_text)
                .map(Cell::DateTimeUtc),

            _ => self.try_get(idx).ok().map(Cell::Text),
        }
        // UUID, arrays, `infinity`, BC dates, `NaN` numerics, …: keep the text form.
        .or_else(|| text_value(self, idx).map(|text| Cell::Text(text.to_owned())))
    }
}

/// Returns a text-format value's raw text; `None` for binary-format values.
fn text_value(row: &PgRow, idx: usize) -> Option<&str> {
    row.try_get_raw(idx)
        .ok()
        .filter(|v| v.format() == PgValueFormat::Text)
        .and_then(|v| v.as_str().ok())
}

#[cfg(test)]
mod tests {
    use super::{parse_pg_money_text, parse_pg_timestamptz_text};
    use bigdecimal::BigDecimal;
    use sqlx::types::time::{Date, PrimitiveDateTime, Time, UtcOffset};
    use std::str::FromStr;

    fn utc(text: &str) -> Option<String> {
        parse_pg_timestamptz_text(text).map(|v| {
            assert_eq!(v.offset(), UtcOffset::UTC);
            format!("{} {}", v.date(), v.time())
        })
    }

    #[test]
    fn timestamptz_whole_second_at_utc() {
        let expected = PrimitiveDateTime::new(
            Date::from_ordinal_date(2026, 110).expect("valid date"),
            Time::from_hms(12, 30, 0).expect("valid time"),
        )
        .assume_utc();
        assert_eq!(parse_pg_timestamptz_text("2026-04-20 12:30:00+00"), Some(expected));
    }

    #[test]
    fn timestamptz_offsets_shift_to_utc() {
        assert_eq!(utc("2026-04-20 14:30:00+02").as_deref(), Some("2026-04-20 12:30:00.0"));
        assert_eq!(
            utc("2026-04-20 07:00:00-05:30").as_deref(),
            Some("2026-04-20 12:30:00.0")
        );
        assert_eq!(
            utc("2026-04-20 05:30:15+05:30:15").as_deref(),
            Some("2026-04-20 0:00:00.0")
        );
        assert_eq!(utc("2026-01-01 00:30:00+01").as_deref(), Some("2025-12-31 23:30:00.0"));
    }

    #[test]
    fn timestamptz_fraction_scales_to_nanoseconds() {
        assert_eq!(
            utc("2026-04-20 12:30:00.5+00").as_deref(),
            Some("2026-04-20 12:30:00.5")
        );
        let v = parse_pg_timestamptz_text("2026-04-20 12:30:00.000006+00").expect("parses");
        assert_eq!(v.nanosecond(), 6_000);
    }

    #[test]
    fn timestamptz_outside_the_shape_is_none() {
        for text in [
            "infinity",
            "-infinity",
            "2026-01-01 00:00:00+00 BC",
            "10000-01-01 00:00:00+00",
            "2026-02-30 00:00:00+00",
            "2026-04-20 24:00:00+00",
            "2026-04-20 12:30:00",
            "2026-04-20T12:30:00+00",
            "2026-04-20 12:30:00.+00",
            "2026-04-20 12:30:00.1234567890+00",
            "2026-04-20 12:30:00+00:00:00:00",
            "2026-04-20 12:30:00+0a",
            "",
        ] {
            assert_eq!(parse_pg_timestamptz_text(text), None, "{text}");
        }
    }

    fn dec(s: &str) -> BigDecimal {
        BigDecimal::from_str(s).expect("valid decimal literal")
    }

    #[test]
    fn parses_plain_money() {
        assert_eq!(parse_pg_money_text("$123.45"), Some(dec("123.45")));
    }

    #[test]
    fn parses_money_with_thousand_separators() {
        // Postgres MONEY in en_US.UTF-8 emits grouping commas in output:
        // `$1,234,567.89`. The filter drops everything but digits/`.`/`-`,
        // so commas vanish before parsing.
        assert_eq!(parse_pg_money_text("$1,234.56"), Some(dec("1234.56")));
        assert_eq!(parse_pg_money_text("$1,234,567.89"), Some(dec("1234567.89")));
    }

    #[test]
    fn parses_zero_money() {
        assert_eq!(parse_pg_money_text("$0.00"), Some(dec("0")));
    }

    #[test]
    fn parses_negative_money_leading_minus_outside_symbol() {
        // Default en_US.UTF-8 form: `-$99.99`.
        assert_eq!(parse_pg_money_text("-$99.99"), Some(dec("-99.99")));
    }

    #[test]
    fn parses_negative_money_with_minus_after_symbol() {
        // Some locales render as `$-99.99`; filter retains `-` so the parse
        // still produces a negative value.
        assert_eq!(parse_pg_money_text("$-99.99"), Some(dec("-99.99")));
    }

    #[test]
    fn empty_string_returns_none() {
        assert!(parse_pg_money_text("").is_none());
    }

    #[test]
    fn unparseable_returns_none() {
        // After filtering: `..` — bigdecimal rejects this.
        assert!(parse_pg_money_text("$.").is_none());
        assert!(parse_pg_money_text("abc").is_none());
    }

    #[test]
    fn accounting_parens_misparsed_as_positive() {
        // Documents a known limitation: locales that wrap negatives in
        // parentheses ($99.99) lose the negative sign because the filter
        // strips `(` and `)`. Postgres en_US.UTF-8 default does not use
        // this form; if a deployment customises lc_monetary to one that
        // does, the wire form will be wrong. Test pins behaviour so any
        // future fix surfaces as an obvious diff.
        assert_eq!(parse_pg_money_text("($99.99)"), Some(dec("99.99")));
    }

    #[test]
    fn large_money_at_i64_max_cents() {
        // $92,233,720,368,547,758.07 — the maximum positive Postgres MONEY,
        // beyond f64's 15-digit safe range.
        assert_eq!(
            parse_pg_money_text("$92,233,720,368,547,758.07"),
            Some(dec("92233720368547758.07"))
        );
    }
}
