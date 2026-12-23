//! A GEOMETRY value as the text SQL writes it in. DuckDB hands it over as
//! WKB (ISO, with Z and M in the type code); this is its WKT, spelled the way
//! DuckDB's own cast to VARCHAR spells it.

use std::fmt::Write as _;

/// WKB past this is not spelled out: a cell of megabytes helps nobody, and a
/// result may hold a hundred thousand of them.
const MAX_BYTES: usize = 256 << 10;
/// How deep collections may nest. Real ones are one or two deep; the bytes
/// may be anyone's.
const MAX_DEPTH: usize = 16;

/// `wkb` as WKT; `None` when it is malformed, of a kind this does not know,
/// or too long to show.
pub(super) fn from_wkb(wkb: &[u8]) -> Option<String> {
    if wkb.len() > MAX_BYTES {
        return None;
    }
    let mut reader = Reader {
        bytes: wkb,
        big_endian: false,
    };
    let mut out = String::with_capacity(wkb.len());
    reader.geometry(&mut out, Tag::Written, 0)?;
    reader.bytes.is_empty().then_some(out)
}

/// Whether a geometry's kind is written before its coordinates: the parts of
/// a `MULTI…` leave it out.
#[derive(Clone, Copy, PartialEq)]
enum Tag {
    Written,
    LeftOut,
}

struct Reader<'a> {
    bytes: &'a [u8],
    /// Of the geometry being read: each one says its own.
    big_endian: bool,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (taken, rest) = self.bytes.split_first_chunk::<N>()?;
        self.bytes = rest;
        Some(*taken)
    }

    fn count(&mut self) -> Option<u32> {
        let bytes = self.take()?;
        Some(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    fn number(&mut self) -> Option<f64> {
        let bytes = self.take()?;
        Some(if self.big_endian {
            f64::from_be_bytes(bytes)
        } else {
            f64::from_le_bytes(bytes)
        })
    }

    fn geometry(&mut self, out: &mut String, tag: Tag, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.big_endian = match self.take::<1>()? {
            [0] => true,
            [1] => false,
            _ => return None,
        };
        let code = self.count()?;
        let (suffix, size) = match code / 1000 {
            0 => ("", 2),
            1 => (" Z", 3),
            2 => (" M", 3),
            3 => (" ZM", 4),
            _ => return None,
        };
        let name = match code % 1000 {
            1 => "POINT",
            2 => "LINESTRING",
            3 => "POLYGON",
            4 => "MULTIPOINT",
            5 => "MULTILINESTRING",
            6 => "MULTIPOLYGON",
            7 => "GEOMETRYCOLLECTION",
            _ => return None,
        };
        if tag == Tag::Written {
            out.push_str(name);
            out.push_str(suffix);
            out.push(' ');
        }
        match code % 1000 {
            1 => {
                let mut point = [0.; 4];
                for value in &mut point[..size] {
                    *value = self.number()?;
                }
                let point = &point[..size];
                if point.iter().all(|value| value.is_nan()) {
                    out.push_str("EMPTY");
                } else if tag == Tag::Written {
                    out.push('(');
                    coordinate(out, point);
                    out.push(')');
                } else {
                    coordinate(out, point);
                }
                Some(())
            }
            2 => self.points(out, size),
            3 => self.list(out, |reader, out| reader.points(out, size)),
            4..=6 => self.list(out, |reader, out| {
                reader.geometry(out, Tag::LeftOut, depth + 1)
            }),
            _ => self.list(out, |reader, out| {
                reader.geometry(out, Tag::Written, depth + 1)
            }),
        }
    }

    fn points(&mut self, out: &mut String, size: usize) -> Option<()> {
        self.list(out, |reader, out| {
            let mut point = [0.; 4];
            for value in &mut point[..size] {
                *value = reader.number()?;
            }
            coordinate(out, &point[..size]);
            Some(())
        })
    }

    /// A counted list in parentheses. A count the bytes do not bear out ends
    /// at the first item that is not there.
    fn list(
        &mut self,
        out: &mut String,
        mut item: impl FnMut(&mut Self, &mut String) -> Option<()>,
    ) -> Option<()> {
        let count = self.count()?;
        if count == 0 {
            out.push_str("EMPTY");
            return Some(());
        }
        out.push('(');
        for ix in 0..count {
            if ix > 0 {
                out.push_str(", ");
            }
            item(self, out)?;
        }
        out.push(')');
        Some(())
    }
}

fn coordinate(out: &mut String, values: &[f64]) {
    for (ix, value) in values.iter().enumerate() {
        if ix > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{value}");
    }
}

#[cfg(test)]
mod tests {
    use super::from_wkb;
    use duckdb::types::Value;
    use duckdb::Connection;

    fn wkb(conn: &Connection, text: &str) -> Vec<u8> {
        let value: Value = conn
            .query_row(&format!("SELECT '{text}'::GEOMETRY"), [], |row| row.get(0))
            .unwrap();
        match value {
            Value::Geometry(bytes) => bytes,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn every_kind_reads_as_duckdb_writes_it() {
        let conn = Connection::open_in_memory().unwrap();
        for text in [
            "POINT (1 2.5)",
            "POINT EMPTY",
            "POINT Z (1 2 3)",
            "POINT M (1 2 3)",
            "POINT ZM (1 2 3 4)",
            "LINESTRING (0 0, -1.25 100)",
            "LINESTRING EMPTY",
            "LINESTRING Z (0 0 1, 1 1 2)",
            "POLYGON ((0 0, 1 0, 1 1, 0 0), (0.1 0.1, 0.2 0.1, 0.2 0.2, 0.1 0.1))",
            "POLYGON EMPTY",
            "MULTIPOINT (1 2, 3 4)",
            "MULTILINESTRING ((0 0, 1 1), (2 2, 3 3))",
            "MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)), ((5 5, 6 5, 6 6, 5 5)))",
            "GEOMETRYCOLLECTION (POINT (1 2), LINESTRING (0 0, 1 1))",
            "GEOMETRYCOLLECTION EMPTY",
        ] {
            let bytes = wkb(&conn, text);
            assert_eq!(from_wkb(&bytes).as_deref(), Some(text));
            let theirs: String = conn
                .query_row(&format!("SELECT '{text}'::GEOMETRY::VARCHAR"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(theirs, text);
        }
    }

    /// Digits may be spelled another way than DuckDB's; the value may not
    /// change.
    #[test]
    fn a_number_reads_back_as_itself() {
        let conn = Connection::open_in_memory().unwrap();
        let bytes = wkb(&conn, "LINESTRING (1e21 1e-7, 0.1 100000000000000000)");
        assert_eq!(wkb(&conn, &from_wkb(&bytes).unwrap()), bytes);
    }

    #[test]
    fn bytes_that_are_no_geometry_are_refused() {
        let conn = Connection::open_in_memory().unwrap();
        let whole = wkb(&conn, "POLYGON ((0 0, 1 0, 1 1, 0 0))");
        for end in 0..whole.len() {
            assert_eq!(from_wkb(&whole[..end]), None, "{end}");
        }
        let mut longer = whole.clone();
        longer.push(0);
        assert_eq!(from_wkb(&longer), None);
        // A count of four billion, with nothing behind it.
        assert_eq!(from_wkb(&[1, 2, 0, 0, 0, 255, 255, 255, 255]), None);
        // Collections all the way down.
        let nested: Vec<u8> = [1, 7, 0, 0, 0, 1, 0, 0, 0].repeat(10_000);
        assert_eq!(from_wkb(&nested), None);
        // The same point from a big-endian writer.
        let mut big = vec![0, 0, 0, 0, 1];
        big.extend(1f64.to_be_bytes());
        big.extend(2f64.to_be_bytes());
        assert_eq!(from_wkb(&big).as_deref(), Some("POINT (1 2)"));
    }
}
