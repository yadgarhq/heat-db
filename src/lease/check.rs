//! The request checks every verb shares, run before a connection is taken, so
//! a bad request costs the pool nothing. Each refusal is the one the heatdb/v1
//! message documents (ADR-1621): `INVALID_ARGUMENT`.

use tonic::Status;

/// The longest holder name, in BYTES (heatdb/v1).
pub const MAX_HOLDER_BYTES: usize = 128; // ADR-0569-EXCEPTION(CB): a contract bound stated in heatdb/v1, not a knob.

/// The TTL bounds, in seconds: heat's `lease.ttlSeconds` knob range (heatdb/v1).
pub const TTL_SECONDS: std::ops::RangeInclusive<i32> = 30..=3600; // ADR-0569-EXCEPTION(CB): a contract bound stated in heatdb/v1, not a knob.

/// Refuse an empty holder, or one over [`MAX_HOLDER_BYTES`].
pub fn holder(holder: &str) -> Result<(), Status> {
    if holder.is_empty() || holder.len() > MAX_HOLDER_BYTES {
        return Err(Status::invalid_argument(format!(
            "holder must be 1 to {MAX_HOLDER_BYTES} bytes, and is {}",
            holder.len()
        )));
    }
    Ok(())
}

/// Refuse a TTL outside [`TTL_SECONDS`].
pub fn ttl(ttl_seconds: i32) -> Result<(), Status> {
    if !TTL_SECONDS.contains(&ttl_seconds) {
        return Err(Status::invalid_argument(format!(
            "ttl_seconds must be {} to {}, and is {ttl_seconds}",
            TTL_SECONDS.start(),
            TTL_SECONDS.end()
        )));
    }
    Ok(())
}

/// `None` for an empty `completed_date` (the recorded date does not change);
/// the date itself when it is a valid `YYYY-MM-DD`; a refusal otherwise.
pub fn completed_date(date: &str) -> Result<Option<&str>, Status> {
    if date.is_empty() {
        return Ok(None);
    }
    if valid_date(date) {
        return Ok(Some(date));
    }
    Err(Status::invalid_argument(format!(
        "completed_date must be empty or a valid UTC date YYYY-MM-DD, and is {date:?}"
    )))
}

/// Whether `s` is exactly `YYYY-MM-DD`, a real Gregorian date, year 0001 to
/// 9999 (the range a MariaDB `DATE` stores).
fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !digits(0..4) || !digits(5..7) {
        return false;
    }
    if !digits(8..10) {
        return false;
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year >= 1 && (1..=days).contains(&day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_holder_is_one_to_128_bytes() {
        holder("heat-7d9f-abcde").expect("a pod name");
        holder(&"a".repeat(128)).expect("128 bytes");
        for bad in [String::new(), "a".repeat(129), "é".repeat(65)] {
            let err = holder(&bad).expect_err("out of range");
            assert_eq!(err.code(), tonic::Code::InvalidArgument);
        }
    }

    #[test]
    fn a_ttl_is_30_to_3600_seconds() {
        for ok in [30, 60, 3600] {
            ttl(ok).expect("in range");
        }
        for bad in [i32::MIN, -1, 0, 29, 3601, i32::MAX] {
            assert_eq!(ttl(bad).unwrap_err().code(), tonic::Code::InvalidArgument);
        }
    }

    #[test]
    fn an_empty_date_records_nothing() {
        assert_eq!(completed_date("").expect("empty is allowed"), None);
    }

    #[test]
    fn a_valid_date_is_kept() {
        for ok in [
            "2026-12-26",
            "2024-02-29",
            "2000-02-29",
            "0001-01-01",
            "9999-12-31",
        ] {
            assert_eq!(completed_date(ok).expect(ok), Some(ok));
        }
    }

    #[test]
    fn an_invalid_date_is_refused() {
        for bad in [
            "2026-13-01",
            "2026-00-10",
            "2026-02-30",
            "2025-02-29",
            "1900-02-29",
            "0000-01-01",
            "2026-1-01",
            "2026/12/26",
            "26-12-2026",
            "2026-12-26T00:00:00Z",
            " 2026-12-26",
            "2026-12-2a",
            "+026-12-26",
            "２０２６-12-26",
        ] {
            let err = completed_date(bad).expect_err(bad);
            assert_eq!(err.code(), tonic::Code::InvalidArgument, "{bad}");
        }
    }
}
