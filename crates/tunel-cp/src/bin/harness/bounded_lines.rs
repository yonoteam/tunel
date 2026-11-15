//! A byte bound before JSON parsing or line-sized allocation. LF and CRLF
//! delimiters do not count against the payload cap. Ordinary EOF preserves a
//! final unterminated line; an overflow ends iteration until a caller that
//! identified a history RPC explicitly completes its bounded discard.
use std::io::{self, BufRead};

pub const MAX_HARNESS_LINE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_HISTORY_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
pub const PREFIX_BYTES: usize = 128;

#[derive(Debug, PartialEq)]
pub enum BoundedLine {
    Complete(String),
    TooLong { observed_at_least: usize },
}

pub fn bounded_lines<R: BufRead>(reader: R, limit: usize) -> BoundedLines<R> {
    BoundedLines {
        reader,
        limit,
        ended: false,
        observed: 0,
        utf8: Utf8::default(),
        delimited: false,
    }
}

pub struct BoundedLines<R> {
    reader: R,
    limit: usize,
    ended: bool,
    observed: usize,
    utf8: Utf8,
    delimited: bool,
}

impl<R: BufRead> BoundedLines<R> {
    /// Observe only the small opening prefix, including a short first pipe
    /// write. This lets the supervisor bound a writer stalled just after its
    /// history header, before either a newline or the ordinary cap arrives.
    pub fn next_observed(
        &mut self,
        mut prefix: impl FnMut(&[u8]),
    ) -> Option<io::Result<BoundedLine>> {
        if self.ended {
            return None;
        }
        self.observed = 0;
        self.utf8 = Utf8::default();
        self.delimited = false;
        let result = self.read_line(&mut prefix);
        match result {
            Ok(None) => {
                self.ended = true;
                None
            }
            Ok(Some(line)) => Some(Ok(line)),
            Err(err) => {
                self.ended = true;
                Some(Err(err))
            }
        }
    }

    fn read_line(&mut self, prefix: &mut impl FnMut(&[u8])) -> io::Result<Option<BoundedLine>> {
        let mut bytes = Vec::new();
        loop {
            let buf = self.reader.fill_buf()?;
            if buf.is_empty() {
                self.ended = true;
                if bytes.is_empty() {
                    return Ok(None);
                }
                self.utf8.finish()?;
                if bytes.len() > self.limit {
                    return Ok(Some(BoundedLine::TooLong {
                        observed_at_least: bytes.len(),
                    }));
                }
                return String::from_utf8(bytes)
                    .map(|s| Some(BoundedLine::Complete(s)))
                    .map_err(invalid);
            }
            // One byte of lookahead, except CR may be the first half of CRLF.
            let room = if bytes.len() == self.limit + 1 {
                1
            } else {
                self.limit + 1 - bytes.len()
            };
            let n = buf
                .iter()
                .take(room)
                .position(|b| *b == b'\n')
                .map_or(buf.len().min(room), |i| i + 1);
            let newline = buf[n - 1] == b'\n';
            self.utf8.feed(&buf[..n])?;
            bytes.reserve_exact(n);
            bytes.extend_from_slice(&buf[..n]);
            self.reader.consume(n);
            self.observed += n;
            if bytes.len() <= PREFIX_BYTES || bytes.len() - n < PREFIX_BYTES {
                prefix(&bytes[..bytes.len().min(PREFIX_BYTES)]);
            }
            if newline {
                self.delimited = true;
                self.utf8.finish()?;
                bytes.pop();
                if bytes.last() == Some(&b'\r') {
                    bytes.pop();
                }
                if bytes.len() <= self.limit {
                    return String::from_utf8(bytes)
                        .map(|s| Some(BoundedLine::Complete(s)))
                        .map_err(invalid);
                }
            }
            if bytes.len() > self.limit
                && !(bytes.len() == self.limit + 1 && bytes.last() == Some(&b'\r') && !newline)
            {
                self.ended = true;
                return Ok(Some(BoundedLine::TooLong {
                    observed_at_least: bytes.len(),
                }));
            }
        }
    }

    /// Only a caller that positively identified an outstanding history reply
    /// may resume after overflow. No payload is retained during this drain.
    /// The group supervisor independently closes a stalled writer's pipe.
    pub fn drain_history(&mut self) -> io::Result<()> {
        loop {
            let buf = self.reader.fill_buf()?;
            if buf.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unterminated history response",
                ));
            }
            let n = buf
                .iter()
                .position(|b| *b == b'\n')
                .map_or(buf.len(), |i| i + 1)
                .min(MAX_HISTORY_RESPONSE_BYTES.saturating_sub(self.observed) + 1);
            self.observed += n;
            if self.observed > MAX_HISTORY_RESPONSE_BYTES {
                return Err(io::Error::other("history response exceeds drain cap"));
            }
            let newline = buf[n - 1] == b'\n';
            self.utf8.feed(&buf[..n])?;
            self.reader.consume(n);
            if newline {
                self.utf8.finish()?;
                self.ended = false;
                return Ok(());
            }
        }
    }

    pub fn was_delimited(&self) -> bool {
        self.delimited
    }
}

impl<R: BufRead> Iterator for BoundedLines<R> {
    type Item = io::Result<BoundedLine>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_observed(|_| {})
    }
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// Incremental UTF-8 validation keeps at most an unfinished scalar. Invalid
/// bytes in a discarded history page must not be hidden by a successful retry.
#[derive(Default)]
struct Utf8 {
    tail: Vec<u8>,
}
impl Utf8 {
    fn feed(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !self.tail.is_empty() && !bytes.is_empty() {
            self.tail.push(bytes[0]);
            bytes = &bytes[1..];
            match std::str::from_utf8(&self.tail) {
                Ok(_) => self.tail.clear(),
                Err(e) if e.error_len().is_none() => {}
                Err(e) => return Err(invalid(e)),
            }
        }
        match std::str::from_utf8(bytes) {
            Ok(_) => Ok(()),
            Err(e) if e.error_len().is_none() => {
                self.tail.extend_from_slice(&bytes[e.valid_up_to()..]);
                Ok(())
            }
            Err(e) => Err(invalid(e)),
        }
    }
    fn finish(&self) -> io::Result<()> {
        if self.tail.is_empty() {
            Ok(())
        } else {
            Err(invalid("incomplete UTF-8 scalar"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor, Read};

    #[test]
    fn empty_eof_crlf_and_invalid_utf8() {
        assert!(bounded_lines(&b""[..], 8).next().is_none());
        let got: Vec<_> = bounded_lines(&b"\nhi\r\nlast\r"[..], 8).collect();
        assert_eq!(
            got.into_iter().map(Result::unwrap).collect::<Vec<_>>(),
            vec![
                BoundedLine::Complete("".into()),
                BoundedLine::Complete("hi".into()),
                BoundedLine::Complete("last\r".into())
            ]
        );
        assert_eq!(
            bounded_lines(&b"abc\xff\n"[..], 8)
                .next()
                .unwrap()
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn exactly_sixteen_mib_plus_delimiter_is_accepted() {
        for suffix in [b"\n".as_slice(), b"\r\n", b""] {
            let input = Cursor::new(vec![b'a'; MAX_HARNESS_LINE_BYTES]).chain(suffix);
            let line = bounded_lines(BufReader::new(input), MAX_HARNESS_LINE_BYTES)
                .next()
                .unwrap()
                .unwrap();
            assert!(
                matches!(line, BoundedLine::Complete(ref text) if text.len() == MAX_HARNESS_LINE_BYTES)
            );
        }
    }

    #[test]
    fn one_byte_over_is_terminal_without_reading_the_remainder() {
        struct AtMost {
            left: usize,
        }
        impl Read for AtMost {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                assert!(
                    self.left > 0,
                    "reader tried to read the oversized remainder"
                );
                let n = out.len().min(self.left);
                out[..n].fill(b'a');
                self.left -= n;
                Ok(n)
            }
        }
        let mut lines = bounded_lines(
            BufReader::with_capacity(
                1,
                AtMost {
                    left: MAX_HARNESS_LINE_BYTES + 1,
                },
            ),
            MAX_HARNESS_LINE_BYTES,
        );
        assert_eq!(
            lines.next().unwrap().unwrap(),
            BoundedLine::TooLong {
                observed_at_least: MAX_HARNESS_LINE_BYTES + 1
            }
        );
        assert!(lines.next().is_none());
    }

    #[test]
    fn a_history_drain_accepts_exactly_the_total_cap_then_resumes() {
        let input = io::repeat(b'x')
            .take((MAX_HISTORY_RESPONSE_BYTES - 1) as u64)
            .chain(&b"\nnext\n"[..]);
        let mut lines = bounded_lines(BufReader::new(input), MAX_HARNESS_LINE_BYTES);
        assert!(matches!(
            lines.next().unwrap().unwrap(),
            BoundedLine::TooLong { .. }
        ));
        lines.drain_history().unwrap();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            BoundedLine::Complete("next".into())
        );
    }

    #[test]
    fn a_history_drain_refuses_one_byte_above_its_total_cap() {
        let input = io::repeat(b'x')
            .take(MAX_HISTORY_RESPONSE_BYTES as u64)
            .chain(&b"\n"[..]);
        let mut lines = bounded_lines(BufReader::new(input), MAX_HARNESS_LINE_BYTES);
        assert!(matches!(
            lines.next().unwrap().unwrap(),
            BoundedLine::TooLong { .. }
        ));
        assert!(lines.drain_history().is_err());
        assert!(lines.next().is_none());
    }

    #[test]
    fn fragmented_utf8_and_invalid_discarded_history_are_checked() {
        let text = "\u{1f642}";
        let mut lines = bounded_lines(BufReader::with_capacity(1, text.as_bytes()), 4);
        assert_eq!(
            lines.next().unwrap().unwrap(),
            BoundedLine::Complete(text.into())
        );
        let mut lines = bounded_lines(BufReader::with_capacity(1, &b"xx\xf0\x9f\x99\x82\n"[..]), 2);
        assert!(matches!(
            lines.next().unwrap().unwrap(),
            BoundedLine::TooLong { .. }
        ));
        lines.drain_history().unwrap();
        for invalid in [&b"xxx\xff\n"[..], &b"xxx\xf0\n"[..], &b"xxx\xf0"[..]] {
            let mut lines = bounded_lines(BufReader::with_capacity(1, invalid), 2);
            assert!(matches!(
                lines.next().unwrap().unwrap(),
                BoundedLine::TooLong { .. }
            ));
            assert!(lines.drain_history().is_err());
        }
    }
}
