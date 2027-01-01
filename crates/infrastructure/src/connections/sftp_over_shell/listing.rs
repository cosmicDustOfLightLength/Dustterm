//! Reads the output of `ls -ln`.

use std::collections::HashMap;

use russh_sftp::protocol::FileAttributes;

const SECONDS_PER_DAY: i64 = 86_400;
/// `ls` leaves the year out for dates of the last months; a clock may also be a little ahead.
const FUTURE_SECONDS: i64 = SECONDS_PER_DAY;

pub(super) struct Line {
    pub(super) attributes: FileAttributes,
    /// Everything behind the date: the name, and for a link also ` -> ` and its target.
    label: Vec<u8>,
    is_link: bool,
}

/// The lines of files. A number alone on the first line is the time now.
pub(super) fn parse(output: &[u8]) -> Vec<Line> {
    let mut now = None;
    let mut lines = Vec::new();
    for line in output.split(|byte| *byte == b'\n') {
        if let Some(parsed) = parse_line(line, now) {
            lines.push(parsed);
        } else if lines.is_empty()
            && let Some(seconds) = number(line)
        {
            now = i64::try_from(seconds).ok();
        }
    }
    lines
}

/// Puts the names of the shell and the lines of `ls` together. Returns the files and the names
/// whose line is not certain.
pub(super) fn join(output: &[u8]) -> (Vec<(String, FileAttributes)>, Vec<String>) {
    let mut names = Vec::new();
    let mut rest = output;
    while let Some(end) = rest.iter().position(|byte| *byte == 0) {
        let name = &rest[..end];
        rest = &rest[end + 1..];
        if name.is_empty() {
            break;
        }
        if name != b"." && name != b".." {
            names.push(name);
        }
    }
    let mut lines: HashMap<Vec<u8>, Vec<FileAttributes>> = HashMap::new();
    for line in parse(rest) {
        let end = if line.is_link {
            // The name itself may contain an arrow; then the line stays without a name below.
            find(&line.label, b" -> ").unwrap_or(line.label.len())
        } else {
            line.label.len()
        };
        lines
            .entry(line.label[..end].to_vec())
            .or_default()
            .push(line.attributes);
    }
    let (mut files, mut unclear) = (Vec::new(), Vec::new());
    for name in names {
        let text = String::from_utf8_lossy(name).into_owned();
        match lines.get(name).map(Vec::as_slice) {
            Some([attributes]) => files.push((text, attributes.clone())),
            // A pattern without matches stays as it is.
            None if name == b"*" || name == b".*" => {}
            _ => unclear.push(text),
        }
    }
    (files, unclear)
}

/// The output for `names`, one part for each, with a zero byte after each part. The first part has
/// only the time now. A file that is gone has an empty part.
pub(super) fn parse_each(output: &[u8], names: &[String]) -> Vec<(String, FileAttributes)> {
    let mut parts = output.split(|byte| *byte == 0);
    let now = parts.next().unwrap_or_default();
    names
        .iter()
        .zip(parts)
        .filter_map(|(name, part)| {
            let line = parse(&[now, part].concat()).into_iter().next()?;
            Some((name.clone(), line.attributes))
        })
        .collect()
}

fn find(text: &[u8], part: &[u8]) -> Option<usize> {
    text.windows(part.len()).position(|window| window == part)
}

fn number(text: &[u8]) -> Option<u64> {
    std::str::from_utf8(text).ok()?.trim().parse().ok()
}

struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn next(&mut self) -> Option<&'a str> {
        let start = self.0.iter().position(|byte| *byte != b' ')?;
        let text = &self.0[start..];
        let end = text
            .iter()
            .position(|byte| *byte == b' ')
            .unwrap_or(text.len());
        self.0 = &text[end..];
        std::str::from_utf8(&text[..end]).ok()
    }
}

fn parse_line(line: &[u8], now: Option<i64>) -> Option<Line> {
    let mut fields = Fields(line);
    let mode = parse_mode(fields.next()?)?;
    let _links: u64 = fields.next()?.parse().ok()?;
    let uid = fields.next()?.parse().ok()?;
    let gid = fields.next()?.parse().ok()?;
    let size = fields.next()?;
    let size = match size.parse() {
        Ok(size) => size,
        // A device has two numbers in place of the size, with or without a space between them.
        Err(_) if size.ends_with(',') => {
            fields.next()?;
            0
        }
        Err(_) if size.contains(',') => 0,
        Err(_) => return None,
    };
    let first = fields.next()?;
    let modified = if first.contains('-') {
        parse_full_date(first, fields.next()?, fields.next()?)?
    } else {
        parse_short_date(first, fields.next()?, fields.next()?, now)?
    };
    let mut attributes = FileAttributes::empty();
    attributes.size = Some(size);
    attributes.uid = Some(uid);
    attributes.gid = Some(gid);
    attributes.permissions = Some(mode);
    let modified = u32::try_from(modified.max(0)).unwrap_or(u32::MAX);
    attributes.atime = Some(modified);
    attributes.mtime = Some(modified);
    Some(Line {
        attributes,
        label: fields.0.strip_prefix(b" ").unwrap_or(fields.0).to_vec(),
        is_link: mode & 0o170_000 == 0o120_000,
    })
}

/// `drwxr-xr-x`, with or without a mark behind it.
fn parse_mode(text: &str) -> Option<u32> {
    let text = text.as_bytes();
    if text.len() < 10 {
        return None;
    }
    let mut mode = match text[0] {
        b'-' => 0o100_000,
        b'd' => 0o040_000,
        b'l' => 0o120_000,
        b'c' => 0o020_000,
        b'b' => 0o060_000,
        b'p' => 0o010_000,
        b's' => 0o140_000,
        _ => return None,
    };
    for (index, letter) in text[1..10].iter().enumerate() {
        let bit = 0o400 >> index;
        let special = 0o4000 >> (index / 3);
        mode |= match letter {
            b'-' => 0,
            b'r' | b'w' | b'x' => bit,
            b's' | b't' => bit | special,
            b'S' | b'T' => special,
            _ => return None,
        };
    }
    Some(mode)
}

/// `2027-01-01`, `17:24:12` or `17:24:12.000000000`, `+0000`.
fn parse_full_date(date: &str, time: &str, zone: &str) -> Option<i64> {
    let mut parts = date.splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    let (sign, zone) = match zone.split_at_checked(1)? {
        ("+", zone) => (1, zone),
        ("-", zone) => (-1, zone),
        _ => return None,
    };
    let zone: i64 = zone.parse().ok()?;
    let offset = sign * (zone / 100 * 3600 + zone % 100 * 60);
    Some(days_since_1970(year, month, day)? * SECONDS_PER_DAY + parse_time(time)? - offset)
}

/// `Jan 1 17:24` or `Jan 1 2024`.
fn parse_short_date(month: &str, day: &str, rest: &str, now: Option<i64>) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.iter().position(|name| *name == month)? as i64 + 1;
    let day = day.parse().ok()?;
    if !rest.contains(':') {
        return Some(days_since_1970(rest.parse().ok()?, month, day)? * SECONDS_PER_DAY);
    }
    let now = now?;
    let time = parse_time(rest)?;
    let this_year = 1970 + now / (365 * SECONDS_PER_DAY + SECONDS_PER_DAY / 4);
    (this_year - 1..=this_year + 1)
        .rev()
        .filter_map(|year| Some(days_since_1970(year, month, day)? * SECONDS_PER_DAY + time))
        .find(|seconds| *seconds <= now + FUTURE_SECONDS)
}

fn parse_time(time: &str) -> Option<i64> {
    let mut parts = time.split(['.', ':']);
    let hours: i64 = parts.next()?.parse().ok()?;
    let minutes: i64 = parts.next()?.parse().ok()?;
    let seconds: i64 = parts.next().map_or(Ok(0), str::parse).ok()?;
    Some(hours * 3600 + minutes * 60 + seconds)
}

fn days_since_1970(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(1900..3000).contains(&year) {
        return None;
    }
    // March starts the year here, so the leap day comes last.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let leap_days = year / 4 - year / 100 + year / 400;
    Some(year * 365 + leap_days + (month * 153 + 2) / 5 + day - 1 - 719_468)
}
