//! One OPL object record written with its metadata (`osmium cat -f opl`),
//! split into its fields for the checks that read values out of it.
//!
//! osmium writes the fields in one fixed order (`v d c t i u T`, then `x y`,
//! `N` or `M`), so another layout is an error, never a field read as absent.
//! What osmium does not tell apart stays so here: an absent version,
//! changeset, uid or user reads as 0 or empty, and an absent timestamp as
//! the epoch does, as `None`.

use crate::opl_compare::parse_key;
use crate::verify_change_listing::parse_iso_seconds;

/// A record's fields, the strings still escaped as OPL writes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row<'a> {
    /// Node 0, way 1, relation 2.
    pub kind: usize,
    pub id: i64,
    pub version: i64,
    pub visible: bool,
    pub changeset: i64,
    /// Seconds since the epoch, `None` for osmium's invalid timestamp.
    pub timestamp: Option<i64>,
    pub uid: i64,
    pub user: &'a [u8],
    pub tags: &'a [u8],
    /// A node's `(longitude, latitude)` at 1e-7 degrees, `None` for the
    /// location osmium calls undefined. Always `None` for a way or relation.
    pub location: Option<(i64, i64)>,
    /// A way's refs or a relation's members, empty for a node.
    pub list: &'a [u8],
}

impl<'a> Row<'a> {
    pub(crate) fn parse(line: &'a [u8]) -> Result<Self, String> {
        let bad = |why: &str| {
            format!(
                "OPL record {:?}: {why}",
                String::from_utf8_lossy(&line[..line.len().min(160)])
            )
        };
        let (kind, id) = parse_key(line).map_err(bad)?;
        let mut fields = line.split(|&b| b == b' ').skip(1);
        let mut field = |letter: u8| {
            fields
                .next()
                .and_then(|f| f.strip_prefix(&[letter]))
                .ok_or_else(|| bad(&format!("no {:?} field in its place", char::from(letter))))
        };
        let number = |name: &str, text: &[u8]| {
            std::str::from_utf8(text)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or_else(|| bad(&format!("{name} is not an integer")))
        };
        let version = number("version", field(b'v')?)?;
        let visible = match field(b'd')? {
            b"V" => true,
            b"D" => false,
            _ => return Err(bad("visibility is neither V nor D")),
        };
        let changeset = number("changeset", field(b'c')?)?;
        let timestamp = match field(b't')? {
            b"" => None,
            text => Some(
                std::str::from_utf8(text)
                    .ok()
                    .and_then(parse_iso_seconds)
                    .ok_or_else(|| bad("a timestamp that is not ISO"))?,
            )
            .filter(|&t| t != 0),
        };
        let uid = number("uid", field(b'i')?)?;
        let user = field(b'u')?;
        let tags = field(b'T')?;
        let mut location = None;
        let mut list = &b""[..];
        match kind {
            0 => {
                let (x, y) = (field(b'x')?, field(b'y')?);
                if !(x.is_empty() && y.is_empty()) {
                    let axis = |text| e7(text).ok_or_else(|| bad("a coordinate it cannot read"));
                    location = Some((axis(x)?, axis(y)?));
                }
            }
            1 => list = field(b'N')?,
            _ => list = field(b'M')?,
        }
        if fields.next().is_some() {
            return Err(bad("a field after its last"));
        }
        Ok(Self {
            kind,
            id,
            version,
            visible,
            changeset,
            timestamp,
            uid,
            user,
            tags,
            location,
            list,
        })
    }
}

/// A decimal of at most seven places, as osmium writes a coordinate, in
/// units of 1e-7.
fn e7(text: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(text).ok()?;
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !plain(whole) || !plain(fraction) || fraction.len() > 7 {
        return None;
    }
    let whole: i64 = whole.parse().ok()?;
    let fraction: i64 = format!("{fraction:0<7}").parse().ok()?;
    Some(sign * (whole.checked_mul(10_000_000)? + fraction))
}

/// An OPL string with its `%<hex>%` escapes resolved.
pub(crate) fn unescape(text: &[u8]) -> Result<String, String> {
    let bad = || {
        format!(
            "OPL string {:?} does not unescape",
            String::from_utf8_lossy(text)
        )
    };
    let mut rest = std::str::from_utf8(text).map_err(|_| bad())?;
    let mut out = String::new();
    while let Some((plain, escaped)) = rest.split_once('%') {
        out.push_str(plain);
        let (hex, after) = escaped.split_once('%').ok_or_else(bad)?;
        let point = u32::from_str_radix(hex, 16).map_err(|_| bad())?;
        out.push(char::from_u32(point).ok_or_else(bad)?);
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_record_is_read_field_by_field() {
        let node = Row::parse(
            b"n-7 v3 dD c9 t2020-01-01T00:00:01Z i4 ua%20%b Tk=v x-0.0000012 y51.5000000",
        )
        .unwrap();
        assert_eq!((node.kind, node.id, node.version), (0, -7, 3));
        assert!(!node.visible);
        assert_eq!((node.changeset, node.uid), (9, 4));
        assert_eq!(node.timestamp, Some(1_577_836_801));
        assert_eq!((node.user, node.tags), (&b"a%20%b"[..], &b"k=v"[..]));
        assert_eq!(node.location, Some((-12, 515_000_000)));

        // osmium's undefined location, its invalid timestamp and an epoch.
        let bare = Row::parse(b"n1 v0 dV c0 t i0 u T x y").unwrap();
        assert_eq!((bare.location, bare.timestamp), (None, None));
        let epoch = Row::parse(b"w1 v1 dV c0 t1970-01-01T00:00:00Z i0 u T Nn1,n2").unwrap();
        assert_eq!((epoch.timestamp, epoch.list), (None, &b"n1,n2"[..]));
        assert_eq!(
            Row::parse(b"r1 v1 dV c0 t i0 u T M").unwrap().list,
            &b""[..]
        );
    }

    #[test]
    fn another_layout_is_refused() {
        for (line, why) in [
            (&b"n1 dV c0 t i0 u T x1 y1"[..], "no 'v' field"),
            (b"n1 v1 dX c0 t i0 u T x1 y1", "neither V nor D"),
            (b"n1 v1 dV c0 t2020 i0 u T x1 y1", "not ISO"),
            (b"n1 v1 dV c0 t i0 u T x1", "no 'y' field"),
            (b"n1 v1 dV c0 t i0 u T x1.00000001 y1", "cannot read"),
            (b"n1 v1 dV c0 t i0 u T x y1", "cannot read"),
            (b"w1 v1 dV c0 t i0 u T M", "no 'N' field"),
            (b"w1 v1 dV c0 t i0 u T N x", "after its last"),
        ] {
            crate::test_support::refused(Row::parse(line), why);
        }
    }

    #[test]
    fn escapes_resolve() {
        assert_eq!(unescape(b"a%2c%b%20%%1f600%").unwrap(), "a,b \u{1f600}");
        for text in [&b"a%2c"[..], b"%zz%", b"%110000%"] {
            crate::test_support::refused(unescape(text), "does not unescape");
        }
    }
}
