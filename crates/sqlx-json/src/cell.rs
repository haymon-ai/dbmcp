//! Backend-neutral column values and their JSON shapes.
//!
//! Each backend adapter decodes a column into a [`Cell`]; [`encode`] then
//! applies the one JSON shape rule for that cell kind, so the same kind of
//! value produces the same JSON on every backend.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use bigdecimal::{BigDecimal, ToPrimitive};
use serde_json::Value;
use sqlx::types::time::{Date, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

/// A single decoded, non-`NULL` column value, independent of its backend.
#[derive(Debug)]
pub enum Cell {
    Bool(bool),
    Int(i64),
    /// Unsigned integer that may exceed `i64::MAX`.
    UInt(u64),
    Float32(f32),
    Float64(f64),
    /// Exact fixed-point or arbitrary-precision numeric.
    Decimal(BigDecimal),
    Text(String),
    Bytes(Vec<u8>),
    /// Already-parsed JSON document.
    Json(Value),
    Date(Date),
    /// Time of day without a zone.
    Time(Time),
    /// Date and time without a zone.
    DateTime(PrimitiveDateTime),
    /// Date and time at an offset, encoded in UTC.
    DateTimeUtc(OffsetDateTime),
}

/// Unsigned integers beyond `i64::MAX` become strings; non-finite floats
/// become `null`; decimals follow `bigdecimal_to_json`; bytes are
/// base64-encoded; temporal values are ISO 8601 strings, with a `Z` suffix
/// only for UTC date-times.
pub(crate) fn encode(cell: Cell) -> Value {
    match cell {
        Cell::Bool(v) => Value::Bool(v),
        Cell::Int(v) => Value::from(v),
        Cell::UInt(v) => i64::try_from(v).map_or_else(|_| Value::String(v.to_string()), Value::from),
        Cell::Float32(v) => Value::from(v),
        Cell::Float64(v) => Value::from(v),
        Cell::Decimal(v) => bigdecimal_to_json(&v),
        Cell::Text(v) => Value::String(v),
        Cell::Bytes(v) => Value::String(BASE64.encode(v)),
        Cell::Json(v) => v,
        Cell::Date(v) => Value::String(date(v)),
        Cell::Time(v) => Value::String(time(v)),
        Cell::DateTime(v) => Value::String(format!("{}T{}", date(v.date()), time(v.time()))),
        Cell::DateTimeUtc(v) => {
            let v = v.to_offset(UtcOffset::UTC);
            Value::String(format!("{}T{}Z", date(v.date()), time(v.time())))
        }
    }
}

/// Writes a date as `YYYY-MM-DD`, signing years outside `0..=9999`.
fn date(v: Date) -> String {
    let (year, month, day) = (v.year(), u8::from(v.month()), v.day());
    if (0..=9999).contains(&year) {
        format!("{year:04}-{month:02}-{day:02}")
    } else {
        format!("{year:+05}-{month:02}-{day:02}")
    }
}

/// Writes a time as `HH:MM:SS`, with milli-, micro-, or nanosecond digits when set.
fn time(v: Time) -> String {
    let (hour, minute, second, nano) = (v.hour(), v.minute(), v.second(), v.nanosecond());
    let fraction = if nano == 0 {
        String::new()
    } else if nano % 1_000_000 == 0 {
        format!(".{:03}", nano / 1_000_000)
    } else if nano % 1_000 == 0 {
        format!(".{:06}", nano / 1_000)
    } else {
        format!(".{nano:09}")
    };
    format!("{hour:02}:{minute:02}:{second:02}{fraction}")
}

/// Maximum significant decimal digits that round-trip through `f64`.
///
/// IEEE 754 binary64 holds 15–17 decimal digits depending on value; 15 is
/// the conservative bound that guarantees a clean round-trip for every
/// value. Beyond this, the canonical decimal string is the only lossless
/// JSON shape.
const F64_SAFE_DIGITS: u64 = 15;

/// Converts a `BigDecimal` to the canonical JSON shape for numeric values.
///
/// Integer-valued decimals that fit in `i64` emit as integer JSON numbers.
/// Other values emit as `Value::Number` when their canonical decimal form
/// has at most `F64_SAFE_DIGITS` digits, else as `Value::String` carrying
/// the decimal text.
fn bigdecimal_to_json(value: &BigDecimal) -> Value {
    let normalized = value.normalized();

    if normalized.is_integer()
        && let Some(as_i64) = normalized.to_i64()
    {
        return Value::from(as_i64);
    }

    // `digits()` counts mantissa only — for negative scale (e.g. `1e30` =
    // mantissa 1, scale -29) add the trailing zeros so huge values don't
    // slip past the gate and emit as lossy JSON numbers.
    let scale = normalized.fractional_digit_count();
    let canonical_digits = normalized.digits() + scale.min(0).unsigned_abs();
    if canonical_digits <= F64_SAFE_DIGITS
        && let Some(as_f64) = normalized.to_f64()
        // Underflow guard: tiny non-zero values (≈ |v| < 5e-324) clamp to
        // 0.0 in f64. The integer fast-path above already returned for
        // true zero, so reaching this branch with `as_f64 == 0.0` means
        // the value was non-zero and silently lost — fall through to the
        // canonical-string form instead of emitting JSON `0`.
        && as_f64 != 0.0
        && let Some(num) = serde_json::Number::from_f64(as_f64)
    {
        return Value::from(num);
    }

    // `Display` (uses scientific form past internal thresholds) keeps the
    // output bounded for pathological NUMERICs; `to_plain_string` would
    // expand 1e131072 to a 131-KB string per row.
    Value::String(normalized.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::assert_matches;
    use std::str::FromStr;

    pub(crate) fn dec(s: &str) -> BigDecimal {
        BigDecimal::from_str(s).expect("valid decimal literal")
    }

    #[test]
    fn bigdecimal_to_json_gives_the_exact_value() {
        let string = |s: &str| Value::String(s.to_owned());
        let cases = [
            ("0.5", Value::from(0.5)),
            ("42", Value::from(42)),
            ("-1.25", Value::from(-1.25)),
            ("1.20", Value::from(1.2)),
            ("1.2", Value::from(1.2)),
            // The binary form of 0.1 is approximate, but shortest round-trip
            // serialization (ryu) matches the database value.
            ("0.1", Value::from(0.1)),
            ("0.10", Value::from(0.1)),
            ("0.30", Value::from(0.3)),
            ("0", Value::from(0)),
            ("0.0", Value::from(0)),
            ("0.0000", Value::from(0)),
            // BigDecimal normalises -0 to 0; emit as integer zero so the wire
            // form does not leak a meaningless minus sign.
            ("-0", Value::from(0)),
            ("-0.000", Value::from(0)),
            ("123456789012345", Value::from(123_456_789_012_345_i64)),
            (&i64::MAX.to_string(), Value::from(i64::MAX)),
            (&i64::MIN.to_string(), Value::from(i64::MIN)),
            // Normalizes to the whole number 123000, so the integer fast path applies.
            ("1.23e5", Value::from(123_000)),
            (
                "12345678901234567890.1234567890",
                string("12345678901234567890.123456789"),
            ),
            // i64::MAX + 1: is_integer() is true but to_i64() returns None;
            // the digit gate (19 > 15) routes to string.
            ("9223372036854775808", string("9223372036854775808")),
            ("1234567890123456789012345", string("1234567890123456789012345")),
        ];
        for (input, expected) in cases {
            assert_eq!(bigdecimal_to_json(&dec(input)), expected, "{input}");
        }
    }

    #[test]
    fn bigdecimal_to_json_picks_number_or_string_by_digits() {
        assert_matches!(bigdecimal_to_json(&dec("12345678901234.5")), Value::Number(_));
        let strings = [
            "99999999999999999999.99",
            "12345678901234.56",
            "0.123456789012345678",
            // 1 followed by 30 zeros (DECIMAL(38,0)). Mantissa has 1 digit but
            // magnitude exceeds 2^53, so canonical form must emit as string —
            // `Display` writes scientific form past its zero-threshold.
            "1000000000000000000000000000000",
        ];
        for input in strings {
            assert_matches!(bigdecimal_to_json(&dec(input)), Value::String(_), "{input}");
        }
    }

    #[test]
    fn small_decimal_with_many_significant_digits_is_string() {
        let v = bigdecimal_to_json(&dec("0.123456789012345678901234567890"));
        let Value::String(s) = v else {
            panic!("expected string for high-precision small decimal");
        };
        assert!(s.starts_with("0.12345678901234567890"));
    }

    #[test]
    fn tiny_fractions_within_f64_range_are_numbers() {
        // One digit, and f64 represents the magnitude, so the digit rule emits a number.
        // 1e-300 is within f64's normal range (~2.2e-308 min): the underflow guard must not trigger.
        for (input, expected) in [("1e-30", 1e-30), ("1e-300", 1e-300)] {
            let v = bigdecimal_to_json(&dec(input));
            let Value::Number(n) = v else {
                panic!("{input} must emit as JSON number, got {v:?}");
            };
            let f = n.as_f64().expect("number is f64");
            assert!((f / expected - 1.0).abs() < 1e-10, "round-trip preserved: {f}");
        }
    }

    #[test]
    fn f64_underflow_falls_back_to_string() {
        // Below the f64 denormal floor (~5e-324): `to_f64` rounds to 0.0,
        // which would silently lose the value.
        let v = bigdecimal_to_json(&dec("1e-1000"));
        let Value::String(s) = v else {
            panic!("expected string for f64-underflow tiny fraction, got {v:?}");
        };
        // BigDecimal::Display emits scientific form for extreme exponents.
        let lower = s.to_ascii_lowercase();
        assert!(
            lower.contains("e-1000") || lower.starts_with("0.0"),
            "must preserve magnitude: {s}"
        );

        let v = bigdecimal_to_json(&dec("-1e-500"));
        let Value::String(s) = v else {
            panic!("expected string for negative-tiny underflow, got {v:?}");
        };
        assert!(s.starts_with('-'), "negative sign preserved: {s}");
    }

    #[test]
    fn encode_bool_int() {
        assert_eq!(encode(Cell::Bool(true)), Value::Bool(true));
        assert_eq!(encode(Cell::Int(-7)), Value::from(-7));
    }

    #[test]
    fn encode_uint_within_i64_is_number() {
        assert_eq!(encode(Cell::UInt(42)), Value::from(42));
        assert_eq!(encode(Cell::UInt(i64::MAX as u64)), Value::from(i64::MAX));
    }

    #[test]
    fn encode_uint_beyond_i64_is_string() {
        assert_eq!(encode(Cell::UInt(u64::MAX)), Value::String(u64::MAX.to_string()));
    }

    #[test]
    fn encode_floats() {
        assert_eq!(encode(Cell::Float32(1.5)), Value::from(1.5_f32));
        assert_eq!(encode(Cell::Float64(2.25)), Value::from(2.25));
    }

    #[test]
    fn encode_non_finite_float_is_null() {
        assert_eq!(encode(Cell::Float32(f32::NAN)), Value::Null);
        assert_eq!(encode(Cell::Float64(f64::INFINITY)), Value::Null);
        assert_eq!(encode(Cell::Float64(f64::NAN)), Value::Null);
    }

    #[test]
    fn encode_decimal_uses_shape_rule() {
        assert_eq!(encode(Cell::Decimal(dec("1.20"))), Value::from(1.2));
        assert_eq!(
            encode(Cell::Decimal(dec("12345678901234567890.5"))),
            Value::String("12345678901234567890.5".to_string())
        );
    }

    #[test]
    fn encode_text_and_json() {
        assert_eq!(encode(Cell::Text("abc".to_string())), Value::from("abc"));
        let doc = serde_json::json!({"a": [1, null]});
        assert_eq!(encode(Cell::Json(doc.clone())), doc);
    }

    #[test]
    fn encode_bytes_is_base64() {
        assert_eq!(encode(Cell::Bytes(b"hello".to_vec())), Value::from("aGVsbG8="));
        assert_eq!(encode(Cell::Bytes(vec![0xff, 0x00])), Value::from("/wA="));
    }

    #[test]
    fn encode_temporal() {
        let date = Date::from_ordinal_date(2026, 2).expect("valid date");
        let time = Time::from_hms_micro(3, 4, 5, 6).expect("valid time");
        let datetime = PrimitiveDateTime::new(date, time);

        assert_eq!(encode(Cell::Date(date)), Value::from("2026-01-02"));
        assert_eq!(encode(Cell::Time(time)), Value::from("03:04:05.000006"));
        assert_eq!(
            encode(Cell::DateTime(datetime)),
            Value::from("2026-01-02T03:04:05.000006")
        );
        assert_eq!(
            encode(Cell::DateTimeUtc(datetime.assume_utc())),
            Value::from("2026-01-02T03:04:05.000006Z")
        );
    }

    #[test]
    fn encode_time_fraction_digits() {
        let at = |nano| Time::from_hms_nano(3, 4, 5, nano).expect("valid time");
        assert_eq!(encode(Cell::Time(at(0))), Value::from("03:04:05"));
        assert_eq!(encode(Cell::Time(at(500_000_000))), Value::from("03:04:05.500"));
        assert_eq!(encode(Cell::Time(at(7))), Value::from("03:04:05.000000007"));
    }

    #[test]
    fn encode_date_outside_four_digit_years_is_signed() {
        let date = Date::from_ordinal_date(-1, 1).expect("valid date");
        assert_eq!(encode(Cell::Date(date)), Value::from("-0001-01-01"));
    }

    #[test]
    fn encode_offset_datetime_as_utc() {
        let date = Date::from_ordinal_date(2026, 1).expect("valid date");
        let time = Time::from_hms(1, 30, 0).expect("valid time");
        let offset = UtcOffset::from_hms(2, 0, 0).expect("valid offset");
        let at = PrimitiveDateTime::new(date, time).assume_offset(offset);
        assert_eq!(encode(Cell::DateTimeUtc(at)), Value::from("2025-12-31T23:30:00Z"));
    }
}
