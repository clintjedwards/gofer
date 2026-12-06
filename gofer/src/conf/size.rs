use serde::{Deserialize, Deserializer, de};
use std::fmt;

/// A size limit as written in the config, like `"20gb"`, `"512MiB"`, `"auto"` or `"unlimited"`.
///
/// Units are case-insensitive and mean what they say: `kb`, `mb`, `gb` and `tb` are powers of 1000, and `kib`,
/// `mib`, `gib` and `tib` are powers of 1024. A unit is required, `b` for bytes, so there's never any guessing about
/// what a bare number means.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SizeLimit {
    /// Gofer works out the limit itself; what that means is up to the setting using it.
    Auto,
    #[default]
    Unlimited,
    Bytes(u64),
}

const UNITS: &[(&str, u64)] = &[
    ("b", 1),
    ("kb", 1_000),
    ("mb", 1_000_000),
    ("gb", 1_000_000_000),
    ("tb", 1_000_000_000_000),
    ("kib", 1 << 10),
    ("mib", 1 << 20),
    ("gib", 1 << 30),
    ("tib", 1 << 40),
];

impl std::str::FromStr for SizeLimit {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim().to_lowercase();

        match value.as_str() {
            "auto" => return Ok(SizeLimit::Auto),
            "unlimited" => return Ok(SizeLimit::Unlimited),
            _ => {}
        }

        let invalid = || {
            format!(
                "'{value}' is not a valid size; use a number with a unit like '20gb' or '512mib', 'auto' or \
                 'unlimited'"
            )
        };

        let unit_start = value
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(value.len());
        let (number, unit) = value.split_at(unit_start);

        if unit.trim().is_empty() && !number.is_empty() {
            return Err(missing_unit(number));
        }

        let multiplier = UNITS
            .iter()
            .find(|(name, _)| *name == unit.trim())
            .map(|(_, multiplier)| *multiplier)
            .ok_or_else(invalid)?;

        let number: f64 = number.parse().map_err(|_| invalid())?;
        let bytes = number * multiplier as f64;

        if !bytes.is_finite() || bytes >= u64::MAX as f64 {
            return Err(invalid());
        }

        Ok(SizeLimit::Bytes(bytes as u64))
    }
}

impl fmt::Display for SizeLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SizeLimit::Auto => write!(f, "auto"),
            SizeLimit::Unlimited => write!(f, "unlimited"),
            SizeLimit::Bytes(bytes) => write!(f, "{}", format_bytes(*bytes)),
        }
    }
}

fn missing_unit(number: impl fmt::Display) -> String {
    format!("'{number}' needs a unit, like '{number}b' or '{number}gb'")
}

// Sizes are always strings with a unit, like `"20gb"` in the config file or `GOFER_WEB_..._MAX_SIZE=20gb`. A bare
// number is refused, but it can still show up here as an integer: from `max_size = 1024` in the file, or from
// `MAX_SIZE=1024`, since Figment guesses the type of every environment variable. Handling integers ourselves lets
// those get the same "needs a unit" error as the string "1024" instead of serde's generic type mismatch.
impl<'de> Deserialize<'de> for SizeLimit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = SizeLimit;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "a size like '20gb', 'auto' or 'unlimited'")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<SizeLimit, E> {
                value.parse().map_err(E::custom)
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<SizeLimit, E> {
                Err(E::custom(missing_unit(value)))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<SizeLimit, E> {
                Err(E::custom(missing_unit(value)))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// Formats bytes for people to read, in powers of 1000 so it lines up with how disks are sold, like "4.8 GB".
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB", "EB"];

    let mut value = bytes as f64;
    let mut unit = 0;

    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sizes() {
        let cases = [
            ("auto", SizeLimit::Auto),
            ("UNLIMITED", SizeLimit::Unlimited),
            ("10b", SizeLimit::Bytes(10)),
            ("20gb", SizeLimit::Bytes(20_000_000_000)),
            ("20GB", SizeLimit::Bytes(20_000_000_000)),
            ("20 GiB", SizeLimit::Bytes(20 * (1 << 30))),
            ("1.5tb", SizeLimit::Bytes(1_500_000_000_000)),
            ("512MiB", SizeLimit::Bytes(512 * (1 << 20))),
            (" 3kb ", SizeLimit::Bytes(3_000)),
        ];

        for (input, want) in cases {
            assert_eq!(input.parse::<SizeLimit>(), Ok(want), "input: {input}");
        }
    }

    #[test]
    fn rejects_bad_sizes() {
        for input in [
            "",
            "1024",
            "1.5",
            "gb",
            "5gn",
            "-5gb",
            "5 g b",
            "1.2.3gb",
            "five",
            "99999999999tb",
        ] {
            assert!(
                input.parse::<SizeLimit>().is_err(),
                "input '{input}' should not parse"
            );
        }
    }

    #[test]
    #[allow(clippy::result_large_err)]
    fn deserializes_only_sizes_with_units() {
        use figment::{
            Figment,
            providers::{Format, Toml},
        };

        #[derive(Debug, Deserialize)]
        struct Config {
            size: SizeLimit,
        }

        let parse = |toml: &str| Figment::from(Toml::string(toml)).extract::<Config>();

        assert_eq!(
            parse(r#"size = "20gb""#).unwrap().size,
            SizeLimit::Bytes(20_000_000_000)
        );
        assert!(parse(r#"size = "5gn""#).is_err());
        assert!(parse("size = -1").is_err());

        // Numbers in the file and strings without a unit get the same error.
        for toml in ["size = 1024", r#"size = "1024""#] {
            let err = parse(toml).unwrap_err().to_string();
            assert!(err.contains("'1024' needs a unit"), "{toml}: {err}");
        }
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1_000), "1.0 KB");
        assert_eq!(format_bytes(4_800_000_000), "4.8 GB");
        assert_eq!(format_bytes(20_000_000_000), "20.0 GB");
    }
}
