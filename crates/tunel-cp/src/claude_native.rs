//! The two Claude transcript facts the pick-up import reads: whether an id
//! is a plain path component, and the harness's own timestamp format.

pub fn component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `2026-08-14T13:22:46.236Z` in ms since the epoch, or `None` for anything
/// else. Strict about the shape: a time that cannot be read is not guessed.
pub fn timestamp_ms(raw: &str) -> Option<u64> {
    fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
        let y = if m <= 2 { y - 1 } else { y };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = (m + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }
    let raw = raw.strip_suffix('Z')?;
    let (date, time) = raw.split_once('T')?;
    let mut date = date.split('-');
    let y: i64 = date.next()?.parse().ok()?;
    let m: i64 = date.next()?.parse().ok()?;
    let d: i64 = date.next()?.parse().ok()?;
    if date.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (time, frac) = match time.split_once('.') {
        Some((t, f)) => (t, f),
        None => (time, ""),
    };
    let mut time = time.split(':');
    let hh: i64 = time.next()?.parse().ok()?;
    let mm: i64 = time.next()?.parse().ok()?;
    let ss: i64 = time.next()?.parse().ok()?;
    if time.next().is_some() || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Whatever precision the harness writes, read as milliseconds: padded when
    // it is coarser, truncated when it is finer.
    let mut ms = 0i64;
    for i in 0..3 {
        let digit = frac.as_bytes().get(i).copied().unwrap_or(b'0');
        if !digit.is_ascii_digit() {
            return None;
        }
        ms = ms * 10 + i64::from(digit - b'0');
    }
    let secs = days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss;
    u64::try_from(secs * 1_000 + ms).ok()
}
