//! Implicit conversion of a string literal to the type of the value it is
//! compared with, or explicitly cast to.
//!
//! `e = '2020-01-01'` with `e` a datetime2 column compares dates, not
//! strings: SQL Server converts the string to the other operand's type (data
//! type precedence), and PostgreSQL resolves the untyped literal to it. So
//! the literal stands for the value it converts to, and collation plays no
//! part. The value only counts as known where the conversion below models
//! the engine; everything else stays dialect-specific (unknown across
//! dialects), never "equal".
//!
//! Checked on SQL Server 2022 and PostgreSQL 18 (2026-10-26):
//! - A comparison converts the literal to the type, not to the column's
//!   precision: a datetime2(0) or time(0) column against `'… 10:00:00.4'`
//!   does not match 10:00:00 on either engine. SQL Server reads it as
//!   datetime2(7) / time(7); PostgreSQL rounds it to microseconds, half to
//!   even (`'… 23:59:59.9999999'` becomes 10000-01-01 00:00:00).
//! - SQL Server converts to `datetime` and `smalldatetime` themselves:
//!   milliseconds round to 1/300 s, seconds round to minutes, more than three
//!   fractional digits fail. A `yyyy-mm-dd` literal (also with one-digit
//!   month, day or hour, and with a time after a space) is read as
//!   year-day-month for them under DATEFORMAT dmy, ydm and dym. Every
//!   accepted form of date and datetime2, one-digit fields included, reads
//!   the same under all six DATEFORMATs, and so do `yyyymmdd[ h:mm]` and
//!   `yyyy-mm-ddThh:mm:ss` for every type (`…T9:00:00` fails).
//!   eval/literal/dateformat.sql is the probe.
//! - SQL Server converts to the column's decimal(p, s), rounding (`'1.005'`
//!   equals 1.01 in decimal(10,2)); PostgreSQL compares the exact numeric
//!   value, so there it does not.
//! - Integers: both accept a sign and leading zeros and fail past the
//!   type's range. bit: SQL Server reads `'true'`/`'false'` in any case and
//!   `'0'`/`'1'`; boolean: PostgreSQL reads those and more spellings.
//! - uniqueidentifier and uuid: case and braces do not matter on either.
//! - A cast to a type with a precision or scale rounds to it on both.
//!
//! Db2 for i (fact V33, IBM i 7.4 and 7.6 Db2 for i SQL Reference, "Date
//! strings" and "Timestamp strings"; no system has run the probes yet): only
//! DATE and TIMESTAMP(p) are modelled, and only for a CAST or an assignment
//! (a comparison is not). A date string is read in the ISO form
//! `yyyy-mm-dd`; a timestamp string in the ISO form `yyyy-mm-dd hh:mm:ss.n…`
//! or the IBM SQL form `yyyy-mm-dd-hh.mm.ss.n…`, with 0 to 12 fraction
//! digits, padded with zeros to the precision and truncated past it. Neither
//! accepts T-SQL's compact `yyyymmdd`: a date string is ISO, USA, EUR, JIS,
//! the job's format or the 7-digit Julian `yyyyddd`, and a timestamp string
//! without separators has 14 to 26 digits. Only the two-digit fields of these
//! forms with at most the target's fraction digits are modelled, under
//! `ASM-FACT-V33` (that an assignment reads the string as the cast does).

use sqldiff_syntax::Dialect;

use super::ast::Type;
use super::term::{a, n, Term};

/// What a string literal converts to when it meets a value of a declared
/// type: the facts `Ty` leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// An integer type with its range.
    Int {
        lo: i128,
        hi: i128,
    },
    /// T-SQL bit.
    Bit,
    /// PostgreSQL boolean.
    Bool,
    /// decimal / numeric (precision, scale) when declared.
    Exact {
        p: Option<u32>,
        s: Option<u32>,
    },
    Date,
    /// datetime2(p) / timestamp(p); the digits matter for casts only.
    Timestamp {
        digits: u32,
    },
    Time {
        digits: u32,
    },
    /// T-SQL datetime (1/300 s, from 1753).
    Datetime,
    /// T-SQL smalldatetime (minutes, 1900 to 2079-06-06).
    Smalldatetime,
    Uuid,
}

impl Target {
    /// The target for a declared type (base name upper case, synonyms
    /// folded as in `catalog::types::canonical`).
    pub fn of(base: &str, args: &[u32], d: Dialect) -> Option<Target> {
        let int = |bits: u32| Target::Int {
            lo: -(1i128 << (bits - 1)),
            hi: (1i128 << (bits - 1)) - 1,
        };
        let digits = |default: u32| args.first().copied().unwrap_or(default);
        Some(match (d, base) {
            (Dialect::Db2i, "DATE") => Target::Date,
            (Dialect::Db2i, "TIMESTAMP") => Target::Timestamp { digits: digits(6) },
            (Dialect::Db2i, _) => return None,
            (_, "INTEGER" | "INT" | "INT4") => int(32),
            (_, "SMALLINT" | "INT2") => int(16),
            (_, "BIGINT" | "INT8") => int(64),
            (Dialect::Tsql, "TINYINT") => Target::Int { lo: 0, hi: 255 },
            (Dialect::Tsql, "BIT") => Target::Bit,
            (Dialect::Postgres, "BOOLEAN" | "BOOL") => Target::Bool,
            (_, "DECIMAL" | "NUMERIC" | "DEC") => {
                let (p, s) = match (d, args) {
                    // T-SQL defaults to (18, 0); PostgreSQL to unconstrained.
                    (Dialect::Tsql, []) => (Some(18), Some(0)),
                    (_, [p]) => (Some(*p), Some(0)),
                    (_, [p, s, ..]) => (Some(*p), Some(*s)),
                    _ => (None, None),
                };
                Target::Exact { p, s }
            }
            (_, "DATE") => Target::Date,
            (Dialect::Tsql, "DATETIME2") => Target::Timestamp { digits: digits(7) },
            (Dialect::Tsql, "TIME") => Target::Time { digits: digits(7) },
            (Dialect::Tsql, "DATETIME") => Target::Datetime,
            (Dialect::Tsql, "SMALLDATETIME") => Target::Smalldatetime,
            (Dialect::Tsql, "UNIQUEIDENTIFIER") => Target::Uuid,
            (Dialect::Postgres, "TIMESTAMP") => Target::Timestamp { digits: digits(6) },
            (Dialect::Postgres, "TIME" | "TIME WITHOUT TIME ZONE") => {
                Target::Time { digits: digits(6) }
            }
            (Dialect::Postgres, "UUID") => Target::Uuid,
            _ => return None,
        })
    }

    /// The target of a type written in a statement (CAST, DECLARE).
    pub fn of_type(t: &Type, d: Dialect) -> Option<Target> {
        let args: Option<Vec<u32>> = t.args.iter().map(|x| x.parse().ok()).collect();
        let base = crate::catalog::types::canonical(&t.name.to_uppercase()).to_string();
        Target::of(&base, &args?, d)
    }

    pub fn name(&self) -> &'static str {
        match self {
            Target::Int { .. } => "int",
            Target::Bit => "bit",
            Target::Bool => "bool",
            Target::Exact { .. } => "exact",
            Target::Date => "date",
            Target::Timestamp { .. } => "timestamp",
            Target::Time { .. } => "time",
            Target::Datetime => "datetime",
            Target::Smalldatetime => "smalldatetime",
            Target::Uuid => "uuid",
        }
    }
}

/// The value a literal converts to, as a term, and the assumption it rests
/// on, if any. None when the conversion is not modelled for certain (it may
/// round, fail or depend on settings).
///
/// `cast`: an explicit CAST, which rounds to the target's precision and
/// scale; a comparison does not (see the module notes).
pub fn convert(
    s: &str,
    t: Target,
    d: Dialect,
    cast: bool,
) -> Option<(Term, Option<(&'static str, &'static str)>)> {
    if d == Dialect::Db2i {
        return db2i(s, t, cast);
    }
    let tval = |kind: &str, v: String| n("tval", vec![a(kind), a(v)]);
    match t {
        Target::Int { lo, hi } => {
            let v = integer(s)?;
            (lo..=hi)
                .contains(&v)
                .then(|| (n("num", vec![a(v.to_string())]), None))
        }
        Target::Bit => {
            let v = match s.to_ascii_lowercase().as_str() {
                "1" | "true" => "1",
                "0" | "false" => "0",
                _ => return None,
            };
            Some((n("num", vec![a(v)]), None))
        }
        Target::Bool => {
            let v = match s.to_ascii_lowercase().as_str() {
                "true" | "t" | "yes" | "y" | "on" | "1" => "TRUE",
                "false" | "f" | "no" | "n" | "off" | "0" => "FALSE",
                _ => return None,
            };
            Some((n("bool", vec![a(v)]), None))
        }
        Target::Exact { p, s: scale } => {
            let (neg, int, frac) = decimal(s)?;
            // SQL Server converts to the declared (p, s), and so does a cast
            // on PostgreSQL: only a value that fits stays unchanged.
            if d == Dialect::Tsql || cast {
                if let (Some(p), Some(sc)) = (p, scale) {
                    if frac.len() as u32 > sc || int.len() as u32 > p.saturating_sub(sc) {
                        return None;
                    }
                } else if d == Dialect::Tsql {
                    return None;
                }
            }
            let mut v = if int.is_empty() { "0".to_string() } else { int };
            if !frac.is_empty() {
                v = format!("{v}.{frac}");
            }
            if neg && v != "0" {
                v = format!("-{v}");
            }
            Some((n("num", vec![a(v)]), None))
        }
        Target::Uuid => {
            let g = s
                .strip_prefix('{')
                .and_then(|x| x.strip_suffix('}'))
                .unwrap_or(s);
            let groups: Vec<&str> = g.split('-').collect();
            let shape = groups.iter().map(|x| x.len()).collect::<Vec<_>>() == [8, 4, 4, 4, 12];
            (shape
                && groups
                    .iter()
                    .all(|x| x.bytes().all(|b| b.is_ascii_hexdigit())))
            .then(|| (n("uuid", vec![a(g.to_ascii_lowercase())]), None))
        }
        Target::Time { digits } => {
            let tm = time(s)?;
            // SQL Server keeps 7 digits, PostgreSQL 6 (it rounds further ones).
            let keep = if cast {
                digits
            } else if d == Dialect::Tsql {
                7
            } else {
                6
            };
            (tm.frac.len() as u32 <= keep).then(|| (tval("time", tm.show()), None))
        }
        Target::Date => {
            let dt = datetime(s, d)?;
            // Both engines drop the time of day; longer fractions are not checked.
            let fits = dt.time.as_ref().map_or(0, |t| t.frac.len()) <= 6;
            (fits && dt.valid_year(1, 9999)).then(|| (tval("date", dt.date()), None))
        }
        Target::Timestamp { digits } => {
            let dt = datetime(s, d)?;
            let keep = if cast {
                digits
            } else if d == Dialect::Tsql {
                7
            } else {
                6
            };
            let fits = dt.time.as_ref().map_or(0, |t| t.frac.len() as u32) <= keep;
            (fits && dt.valid_year(1, 9999)).then(|| (tval("ts", dt.show()), None))
        }
        Target::Datetime | Target::Smalldatetime => {
            if d != Dialect::Tsql {
                return None;
            }
            let dt = datetime(s, d)?;
            let exact = match (&dt.time, t) {
                (None, _) => true,
                // Multiples of 10 ms are whole 1/300 s ticks; others round.
                (Some(tm), Target::Datetime) => {
                    tm.frac.len() <= 3 && (tm.frac.len() < 3 || tm.frac.ends_with('0'))
                }
                (Some(tm), _) => tm.sec == 0 && tm.frac.bytes().all(|b| b == b'0'),
            };
            let range = if t == Target::Datetime {
                dt.valid_year(1753, 9999)
            } else {
                dt.valid_year(1900, 2078)
            };
            if !exact || !range {
                return None;
            }
            let assume = (dt.form == Form::Dash).then_some(DATEFORMAT);
            Some((tval("ts", dt.show()), assume))
        }
    }
}

/// What a T-SQL string literal becomes beside a value of another type in a
/// CASE or COALESCE ([`Branch`]), against PostgreSQL: `Some` when both
/// engines read the literal as the same value, unchanged, with the
/// assumption the T-SQL reading rests on. SQL Server converts the literal to
/// the branch type and its precision or scale; PostgreSQL resolves it to the
/// type without a type modifier, keeping every digit it holds (six of a
/// second). `None` when the value may be rounded, cut or rejected on either
/// side, or is read some other way.
///
/// A number must also be in the branch type's range, or an engine fails on it
/// (SQL Server on the rows that take the literal, PostgreSQL when it plans).
/// An integer literal is checked against the range of the T-SQL type
/// (tinyint is 0 to 255). `t` carries only the T-SQL type, so that range
/// stands for PostgreSQL's too: the type a column converts to is as wide or
/// wider. A real or float literal is refused when its magnitude may leave the
/// normal range, which PostgreSQL rejects as out of range: 38 (real) or 308
/// (double) integer digits or more, or, below 1, 37 or 307 leading zeros or
/// more in the fraction. Exponent forms are not read. An integer or float
/// type of unknown width is refused.
#[allow(clippy::option_option)]
pub fn same_in_branch(s: &str, t: Branch) -> Option<Option<(&'static str, &'static str)>> {
    const T: Dialect = Dialect::Tsql;
    let fraction = |f: &str| f.trim_end_matches('0').len() as u32;
    match t {
        Branch::Date => {
            let dt = datetime(s, T)?;
            (dt.time.is_none() && dt.valid_year(1, 9999)).then_some(None)
        }
        // datetime2(p) and time(p): SQL Server rounds to p digits and reads
        // at most 7, PostgreSQL rounds to 6.
        Branch::DateTime2(p) => {
            let dt = datetime(s, T)?;
            let frac = dt.time.as_ref().map_or("", |t| t.frac.as_str());
            (frac.len() <= 7 && fraction(frac) <= p.min(6) && dt.valid_year(1, 9999))
                .then_some(None)
        }
        Branch::Time(p) => {
            let tm = time(s)?;
            (tm.frac.len() <= 7 && fraction(&tm.frac) <= p.min(6)).then_some(None)
        }
        // More than three fraction digits fail the conversion on SQL Server.
        Branch::Datetime | Branch::Smalldatetime => {
            let target = if t == Branch::Datetime {
                Target::Datetime
            } else {
                Target::Smalldatetime
            };
            if datetime(s, T)?.time.is_some_and(|t| t.frac.len() > 3) {
                return None;
            }
            convert(s, target, T, true).map(|(_, asm)| asm)
        }
        Branch::Exact { p, s: scale } => {
            let (_, int, frac) = decimal(s)?;
            (frac.len() as u32 <= scale && int.len() as u32 <= p.saturating_sub(scale))
                .then_some(None)
        }
        Branch::Int(bits) => {
            let (lo, hi) = match bits {
                8 => (0, i128::from(u8::MAX)),
                16 => (i16::MIN.into(), i16::MAX.into()),
                32 => (i32::MIN.into(), i32::MAX.into()),
                64 => (i64::MIN.into(), i64::MAX.into()),
                _ => return None,
            };
            convert(s, Target::Int { lo, hi }, T, true).map(|(_, asm)| asm)
        }
        Branch::Float(bits) => {
            // The powers of ten just inside the largest and the smallest
            // normal value: 3.4e38 and 1.2e-38, 1.8e308 and 2.2e-308.
            let limit = match bits {
                24 => 37,
                53 => 307,
                _ => return None,
            };
            let (_, int, frac) = decimal(s)?;
            let zeros = frac.len() - frac.trim_start_matches('0').len();
            (int.len() <= limit && (!int.is_empty() || zeros < limit)).then_some(None)
        }
        Branch::Bit => convert(s, Target::Bit, T, true).map(|(_, asm)| asm),
        Branch::Uuid => convert(s, Target::Uuid, T, true).map(|(_, asm)| asm),
    }
}

/// The T-SQL type of a CASE or COALESCE branch beside a string literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Branch {
    Date,
    DateTime2(u32),
    Datetime,
    Smalldatetime,
    Time(u32),
    /// decimal, numeric and money: precision and scale.
    Exact {
        p: u32,
        s: u32,
    },
    /// tinyint, smallint, int and bigint: the width in bits (8, 16, 32,
    /// 64); tinyint is unsigned.
    Int(u32),
    /// real and float: the significand in bits (24 or 53).
    Float(u32),
    Bit,
    Uuid,
}

pub const FACT_V33: (&str, &str) = (
    "ASM-FACT-V33",
    "Db2 for i reads a date or timestamp string the same way when it is assigned or stored as when it is cast: 'yyyy-mm-dd' as that date, 'yyyy-mm-dd hh:mm:ss.n' and 'yyyy-mm-dd-hh.mm.ss.n' as that timestamp, the fraction padded with zeros (IBM i SQL Reference, Date strings and Timestamp strings; fact V33, not checked on a real system)",
);

/// A Db2 for i date or timestamp string, cast or assigned (see the module
/// notes). Anything else is not modelled.
fn db2i(s: &str, t: Target, cast: bool) -> Option<(Term, Option<(&'static str, &'static str)>)> {
    if !cast || !s.is_ascii() || s.len() < 10 {
        return None;
    }
    let tval = |kind: &str, v: String| n("tval", vec![a(kind), a(v)]);
    let (date, rest) = s.split_at(10);
    let b = date.as_bytes();
    if b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = num(&date[..4], 4, 4)?;
    let mo = num(&date[5..7], 2, 2)?;
    let day = num(&date[8..], 2, 2)?;
    if !valid_date(y, mo, day) {
        return None;
    }
    let dt = |time| Dt {
        y,
        mo,
        d: day,
        time,
        form: Form::Dash,
    };
    match t {
        Target::Date if rest.is_empty() => Some((tval("date", dt(None).date()), Some(FACT_V33))),
        Target::Timestamp { digits } => {
            // ` hh:mm:ss[.f]` (ISO) or `-hh.mm.ss[.f]` (IBM SQL).
            let (sep, field) = match rest.as_bytes().first()? {
                b' ' => (':', &rest[1..]),
                b'-' => ('.', &rest[1..]),
                _ => return None,
            };
            let (hms, frac) = match field.get(8..9) {
                None if field.len() == 8 => (field, ""),
                Some(".") => (&field[..8], &field[9..]),
                _ => return None,
            };
            let hb = hms.as_bytes();
            if hb[2] != sep as u8 || hb[5] != sep as u8 {
                return None;
            }
            let (h, m, sec) = (
                num(&hms[..2], 2, 2)?,
                num(&hms[3..5], 2, 2)?,
                num(&hms[6..], 2, 2)?,
            );
            let digits_ok = frac.bytes().all(|b| b.is_ascii_digit())
                && (frac.len() as u32) <= digits.min(12)
                && !(field.len() > 8 && frac.is_empty());
            if h > 23 || m > 59 || sec > 59 || !digits_ok {
                return None;
            }
            let tm = Tm {
                h,
                m,
                sec,
                frac: frac.to_string(),
            };
            Some((tval("ts", dt(Some(tm)).show()), Some(FACT_V33)))
        }
        _ => None,
    }
}

/// The ISO text of a T-SQL literal as the value `t` stores (assigned or
/// cast): `yyyy-mm-dd` for a date, `yyyy-mm-dd hh:mm:ss[.f]` otherwise, with
/// the assumption the T-SQL reading rests on. None unless `t` is a date or
/// time-of-day type the literal converts to exactly.
pub fn iso_tsql(s: &str, t: Target) -> Option<(String, Option<(&'static str, &'static str)>)> {
    if !matches!(
        t,
        Target::Date | Target::Timestamp { .. } | Target::Datetime | Target::Smalldatetime
    ) {
        return None;
    }
    let (_, asm) = convert(s, t, Dialect::Tsql, true)?;
    let dt = datetime(s, Dialect::Tsql)?;
    let text = if t == Target::Date {
        dt.date()
    } else {
        dt.show()
    };
    Some((text, asm))
}

pub const DATEFORMAT: (&str, &str) = (
    "ASM-TSQL-DATEFORMAT-YMD",
    "The session's DATEFORMAT is mdy (the us_english default), ymd or myd, so a 'yyyy-mm-dd' literal (one-digit month or day included, with or without a time after a space) compared with or converted to datetime or smalldatetime reads as year-month-day (under dmy, ydm or dym SQL Server reads it as year-day-month)",
);

/// Fractional-second digits of a literal written as a date and time or a
/// time of day; None for any other text.
pub fn fraction_digits(s: &str) -> Option<usize> {
    match datetime(s, Dialect::Postgres) {
        Some(dt) => Some(dt.time.map_or(0, |t| t.frac.len())),
        None => time(s).map(|t| t.frac.len()),
    }
}

/// `[+-]digits`, nothing else.
fn integer(s: &str) -> Option<i128> {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    if body.is_empty() || body.len() > 30 || !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `[+-]digits[.digits]`: sign, integer digits and fraction digits without
/// leading or trailing zeros.
fn decimal(s: &str) -> Option<(bool, String, String)> {
    let neg = s.starts_with('-');
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !digits(int) || !digits(frac) || (body.contains('.') && frac.is_empty()) {
        return None;
    }
    Some((
        neg,
        int.trim_start_matches('0').to_string(),
        frac.trim_end_matches('0').to_string(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// yyyy-mm-dd, optionally with ` hh:mm…`.
    Dash,
    /// yyyy-mm-ddThh:mm:ss…
    Iso,
    /// yyyymmdd, optionally with ` hh:mm…`.
    Compact,
}

#[derive(Debug)]
struct Tm {
    h: u32,
    m: u32,
    sec: u32,
    /// Fraction digits as written.
    frac: String,
}

impl Tm {
    fn show(&self) -> String {
        let f = self.frac.trim_end_matches('0');
        let mut s = format!("{:02}:{:02}:{:02}", self.h, self.m, self.sec);
        if !f.is_empty() {
            s.push('.');
            s.push_str(f);
        }
        s
    }
}

#[derive(Debug)]
struct Dt {
    y: u32,
    mo: u32,
    d: u32,
    time: Option<Tm>,
    form: Form,
}

impl Dt {
    fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.y, self.mo, self.d)
    }

    fn show(&self) -> String {
        let t = self.time.as_ref().map_or("00:00:00".to_string(), Tm::show);
        format!("{} {t}", self.date())
    }

    fn valid_year(&self, lo: u32, hi: u32) -> bool {
        (lo..=hi).contains(&self.y)
    }
}

fn num(s: &str, min: usize, max: usize) -> Option<u32> {
    (s.len() >= min && s.len() <= max && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// `h:mm[:ss[.f+]]`, hour 0-23 (both engines read one or two hour digits).
fn time(s: &str) -> Option<Tm> {
    let mut parts = s.split(':');
    let h = num(parts.next()?, 1, 2)?;
    let m = num(parts.next()?, 2, 2)?;
    let (sec, frac) = match parts.next() {
        None => (0, String::new()),
        Some(x) => {
            let (sec, frac) = x.split_once('.').unwrap_or((x, ""));
            if x.contains('.') && (frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit())) {
                return None;
            }
            (num(sec, 2, 2)?, frac.to_string())
        }
    };
    if parts.next().is_some() || h > 23 || m > 59 || sec > 59 {
        return None;
    }
    Some(Tm { h, m, sec, frac })
}

/// A date with an optional time of day in the forms both engines read the
/// same way. SQL Server does not read `yyyy-mm-ddThh:mm` (no seconds).
fn datetime(s: &str, d: Dialect) -> Option<Dt> {
    if !s.is_ascii() {
        return None;
    }
    let (date, rest, sep) = match s.find([' ', 'T']) {
        Some(i) => (&s[..i], Some(&s[i + 1..]), s.as_bytes()[i]),
        None => (s, None, b' '),
    };
    let (y, mo, day, form) = if date.contains('-') {
        let mut p = date.split('-');
        let y = num(p.next()?, 4, 4)?;
        let mo = num(p.next()?, 1, 2)?;
        let day = num(p.next()?, 1, 2)?;
        if p.next().is_some() {
            return None;
        }
        (y, mo, day, if sep == b'T' { Form::Iso } else { Form::Dash })
    } else {
        if sep == b'T' || date.len() != 8 {
            return None;
        }
        (
            num(&date[..4], 4, 4)?,
            num(&date[4..6], 2, 2)?,
            num(&date[6..], 2, 2)?,
            Form::Compact,
        )
    };
    if !valid_date(y, mo, day) {
        return None;
    }
    let time = match rest {
        None => None,
        Some(r) => {
            let t = time(r)?;
            let two_digit_hour = r.find(':') == Some(2);
            if form == Form::Iso
                && d == Dialect::Tsql
                && (r.matches(':').count() < 2 || !two_digit_hour)
            {
                return None;
            }
            Some(t)
        }
    };
    Some(Dt {
        y,
        mo,
        d: day,
        time,
        form,
    })
}

fn valid_date(y: u32, m: u32, d: u32) -> bool {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    y >= 1 && d >= 1 && d <= days
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Dialect = Dialect::Tsql;
    const P: Dialect = Dialect::Postgres;

    fn v(s: &str, t: Target, d: Dialect) -> Option<String> {
        convert(s, t, d, false).map(|(t, _)| t.to_string())
    }

    #[test]
    fn timestamps_keep_what_each_engine_keeps() {
        let ts = Target::Timestamp { digits: 7 };
        let pg = Target::Timestamp { digits: 6 };
        assert_eq!(v("2020-01-01", ts, T), v("2020-01-01 00:00", pg, P));
        assert_eq!(
            v("2020-01-01 10:00:00.5", ts, T),
            v("20200101 10:00:00.500000", pg, P)
        );
        // Seven digits: exact on SQL Server, rounded on PostgreSQL.
        assert!(v("9999-12-31 23:59:59.9999999", ts, T).is_some());
        assert_eq!(v("9999-12-31 23:59:59.9999999", pg, P), None);
        assert_eq!(v("2020-01-01 10:00:00.12345678", ts, T), None);
        assert_eq!(v("2020-02-30", ts, T), None);
        assert_eq!(v("2020-01-01T10:00", ts, T), None);
        assert!(v("2020-01-01T10:00", pg, P).is_some());
        assert_eq!(v("2020-01-01 10:00:00.", pg, P), None);
        assert_eq!(v("2020-01-01 24:00:00", pg, P), None);
        assert_eq!(v("20›0101", ts, T), None);
        assert_eq!(fraction_digits("abc›defgh"), None);
    }

    #[test]
    fn a_literal_beside_a_branch_keeps_its_value_or_is_refused() {
        let same = |s: &str, t| same_in_branch(s, t).is_some();
        assert!(same("2020-01-01 12:00", Branch::Smalldatetime));
        assert!(!same("2020-01-01 12:00:30", Branch::Smalldatetime));
        assert!(same("2020-01-01T12:00:00.500", Branch::DateTime2(1)));
        assert!(!same("2020-01-01T12:00:00.5", Branch::DateTime2(0)));
        // PostgreSQL rounds a seventh digit away.
        assert!(!same("2020-01-01T12:00:00.1234567", Branch::DateTime2(7)));
        assert!(!same("2079-06-07", Branch::Smalldatetime));
        for (bits, lo, hi) in [
            (8, "0", "255"),
            (16, "-32768", "32767"),
            (32, "-2147483648", "2147483647"),
            (64, "-9223372036854775808", "9223372036854775807"),
        ] {
            assert!(same(lo, Branch::Int(bits)) && same(hi, Branch::Int(bits)));
        }
        for (bits, out) in [
            (8, "-1"),
            (8, "256"),
            (16, "-32769"),
            (16, "32768"),
            (32, "-2147483649"),
            (32, "2147483648"),
            (64, "-9223372036854775809"),
            (64, "9223372036854775808"),
        ] {
            assert!(!same(out, Branch::Int(bits)), "{bits} {out}");
        }
        assert!(!same("1", Branch::Int(24)));
        for (bits, limit) in [(24, 37), (53, 307)] {
            let t = Branch::Float(bits);
            let large = |digits: usize| format!("-1{}", "0".repeat(digits - 1));
            let small = |zeros: usize| format!("0.{}1", "0".repeat(zeros));
            assert!(same(&large(limit), t) && same(&small(limit - 1), t));
            assert!(!same(&large(limit + 1), t) && !same(&small(limit), t));
            // Leading zeros of the integer part add no magnitude.
            assert!(same(&format!("{}1.5", "0".repeat(400)), t));
            assert!(same("0.000", t) && !same("1e2", t));
        }
        assert!(!same("1", Branch::Float(32)));
        assert_eq!(
            same_in_branch("2020-01-02", Branch::Datetime),
            Some(Some(DATEFORMAT))
        );
    }

    #[test]
    fn datetime_and_smalldatetime_round() {
        assert!(v("2020-01-01 10:00:00.120", Target::Datetime, T).is_some());
        assert_eq!(v("2020-01-01 10:00:00.001", Target::Datetime, T), None);
        assert_eq!(v("2020-01-01 10:00:00.1234", Target::Datetime, T), None);
        assert_eq!(v("1752-12-31", Target::Datetime, T), None);
        assert_eq!(v("2020-01-01 10:00:30", Target::Smalldatetime, T), None);
        assert!(v("2020-01-01 10:01", Target::Smalldatetime, T).is_some());
        let dash = convert("2020-01-02", Target::Datetime, T, false).unwrap();
        assert_eq!(dash.1, Some(DATEFORMAT));
        // One-digit fields: date and datetime2 read them as ymd under every
        // DATEFORMAT; datetime needs the assumption (eval/literal/dateformat.sql).
        let one = convert("2020-1-2 9:00", Target::Datetime, T, false).unwrap();
        assert_eq!(one.1, Some(DATEFORMAT));
        let d2 = convert("2020-1-2 9:00", Target::Timestamp { digits: 7 }, T, false).unwrap();
        assert_eq!(d2.1, None);
        assert_eq!(
            v("2020-01-02T9:00:00", Target::Timestamp { digits: 7 }, T),
            None
        );
        let compact = convert("20200102", Target::Datetime, T, false).unwrap();
        assert_eq!(compact.1, None);
        assert_eq!(dash.0, compact.0);
    }

    #[test]
    fn numbers_follow_the_declared_scale_on_sql_server_only() {
        let dec = Target::Exact {
            p: Some(10),
            s: Some(2),
        };
        assert_eq!(v("1.010", dec, T), v("+1.01", dec, P));
        assert_eq!(v("1.005", dec, T), None);
        assert!(v("1.005", dec, P).is_some());
        assert!(convert("1.005", dec, P, true).is_none());
        assert_eq!(v("123456789", dec, T), None);
        let int = Target::of("INTEGER", &[], T).unwrap();
        assert_eq!(v("05", int, T).as_deref(), Some("(num 5)"));
        assert_eq!(v("5.0", int, T), None);
        assert_eq!(v("9999999999", int, P), None);
        assert_eq!(v(" 5", int, P), None);
    }

    #[test]
    fn bits_booleans_and_uuids() {
        assert_eq!(v("TRUE", Target::Bit, T), v("1", Target::Bit, T));
        assert_eq!(v("yes", Target::Bit, T), None);
        assert_eq!(v("yes", Target::Bool, P).as_deref(), Some("(bool TRUE)"));
        let g = "6F9619FF-8B86-D011-B42D-00C04FC964FF";
        assert_eq!(
            v(g, Target::Uuid, T),
            v(&format!("{{{}}}", g.to_lowercase()), Target::Uuid, P)
        );
        assert_eq!(v("6F9619FF8B86D011B42D00C04FC964FF", Target::Uuid, P), None);
    }

    const D: Dialect = Dialect::Db2i;

    fn c(s: &str, t: Target, d: Dialect) -> Option<String> {
        convert(s, t, d, true).map(|(t, _)| t.to_string())
    }

    #[test]
    fn db2_for_i_reads_iso_and_ibm_sql_strings_on_assignment() {
        let ts7 = Target::of("TIMESTAMP", &[7], D).unwrap();
        assert_eq!(
            Target::of("TIMESTAMP", &[], D),
            Some(Target::Timestamp { digits: 6 })
        );
        let tsql7 = Target::Timestamp { digits: 7 };
        let end = c("99991231 23:59:59.9999999", tsql7, T);
        assert!(end.is_some());
        assert_eq!(c("9999-12-31 23:59:59.9999999", ts7, D), end);
        assert_eq!(c("9999-12-31-23.59.59.9999999", ts7, D), end);
        assert_eq!(c("2020-01-01 00:00:00", ts7, D), c("20200101", tsql7, T));
        assert_eq!(
            c("2020-01-01-00.00.00.000", ts7, D),
            c("20200101", tsql7, T)
        );
        assert_eq!(
            c("2020-01-01", Target::Date, D),
            c("20200101", Target::Date, T)
        );
        let (_, asm) = convert("2020-01-01", Target::Date, D, true).unwrap();
        assert_eq!(asm, Some(FACT_V33));
        // T-SQL's compact forms are not Db2 for i date or timestamp strings.
        assert_eq!(c("20200101", Target::Date, D), None);
        assert_eq!(c("20200101", ts7, D), None);
        assert_eq!(c("99991231 23:59:59.9999999", ts7, D), None);
        // Not modelled: a date alone as a timestamp, a time alone, one-digit
        // fields, more fraction digits than the precision (truncated), mixed
        // separators, a comparison.
        assert_eq!(c("2020-01-01", ts7, D), None);
        assert_eq!(c("2020-1-01 00:00:00", ts7, D), None);
        assert_eq!(c("2020-01-01 0:00:00", ts7, D), None);
        assert_eq!(c("2020-01-01 00:00:00.12345678", ts7, D), None);
        assert_eq!(c("2020-01-01 00.00.00", ts7, D), None);
        assert_eq!(c("2020-01-01-00:00:00", ts7, D), None);
        assert_eq!(c("2020-01-01 00:00:00.", ts7, D), None);
        assert_eq!(c("2020-01-01 24:00:00", ts7, D), None);
        assert_eq!(c("2020-02-30", Target::Date, D), None);
        assert_eq!(c("2020-01-01 ", Target::Date, D), None);
        assert_eq!(v("2020-01-01", Target::Date, D), None);
        assert_eq!(Target::of("INTEGER", &[], D), None);
    }

    #[test]
    fn iso_text_of_tsql_literals() {
        let ts = |p| Target::Timestamp { digits: p };
        assert_eq!(
            iso_tsql("20200101", ts(7)).unwrap().0,
            "2020-01-01 00:00:00"
        );
        assert_eq!(
            iso_tsql("99991231 23:59:59.9999999", ts(7)).unwrap().0,
            "9999-12-31 23:59:59.9999999"
        );
        assert_eq!(iso_tsql("20200101", Target::Date).unwrap().0, "2020-01-01");
        // T-SQL rounds to the precision: no exact text.
        assert_eq!(iso_tsql("2020-01-01 10:00:00.1234", ts(3)), None);
        assert_eq!(iso_tsql("93748567", ts(7)), None);
        assert_eq!(iso_tsql("20200101", Target::Uuid), None);
        let dash = iso_tsql("2020-01-02", Target::Datetime).unwrap();
        assert_eq!(
            (dash.0.as_str(), dash.1),
            ("2020-01-02 00:00:00", Some(DATEFORMAT))
        );
    }
}
