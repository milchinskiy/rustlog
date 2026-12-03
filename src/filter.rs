use std::{env, error::Error, fmt, str::FromStr};

/// Record severity, ordered from least to most severe.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Level {
    /// Highly detailed diagnostics.
    Trace,
    /// Debugging diagnostics.
    Debug,
    /// Routine information.
    Info,
    /// A potentially problematic condition.
    Warn,
    /// An error condition.
    Error,
}

/// Minimum severity accepted by a filter.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum LevelFilter {
    /// Reject all severities.
    Off,
    /// Accept trace and above.
    Trace,
    /// Accept debug and above.
    Debug,
    /// Accept info and above.
    #[default]
    Info,
    /// Accept warnings and errors.
    Warn,
    /// Accept errors only.
    Error,
}

impl LevelFilter {
    /// Tests whether this threshold admits a severity.
    #[must_use]
    pub const fn allows(self, level: Level) -> bool {
        match self {
            Self::Off => false,
            Self::Trace => true,
            Self::Debug => level as u8 >= Level::Debug as u8,
            Self::Info => level as u8 >= Level::Info as u8,
            Self::Warn => level as u8 >= Level::Warn as u8,
            Self::Error => level as u8 >= Level::Error as u8,
        }
    }
}

impl Level {
    /// Returns the uppercase severity name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

impl From<Level> for LevelFilter {
    fn from(level: Level) -> Self {
        match level {
            Level::Trace => Self::Trace,
            Level::Debug => Self::Debug,
            Level::Info => Self::Info,
            Level::Warn => Self::Warn,
            Level::Error => Self::Error,
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}

impl fmt::Display for LevelFilter {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Off => "OFF",
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        })
    }
}

/// A string did not name a supported level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseLevelError;

impl fmt::Display for ParseLevelError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("invalid log level")
    }
}
impl Error for ParseLevelError {}

impl FromStr for Level {
    type Err = ParseLevelError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        [
            Self::Trace,
            Self::Debug,
            Self::Info,
            Self::Warn,
            Self::Error,
        ]
        .into_iter()
        .find(|level| text.trim().eq_ignore_ascii_case(level.as_str()))
        .ok_or(ParseLevelError)
    }
}

impl FromStr for LevelFilter {
    type Err = ParseLevelError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.trim().eq_ignore_ascii_case("off") {
            Ok(Self::Off)
        } else {
            text.parse::<Level>().map(Self::from)
        }
    }
}

/// A base threshold with literal, case-sensitive target-prefix overrides.
///
/// For example, `net` matches `network` as well as `net::client`. The
/// longest matching prefix wins.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Filter {
    base: LevelFilter,
    rules: Vec<(String, LevelFilter)>,
}

impl Default for Filter {
    fn default() -> Self {
        Self::new(LevelFilter::Info)
    }
}

impl Filter {
    /// Creates a filter with no target overrides.
    #[must_use]
    pub const fn new(base: LevelFilter) -> Self {
        Self {
            base,
            rules: Vec::new(),
        }
    }

    /// Adds or replaces a target prefix. An empty prefix changes the base threshold.
    #[must_use]
    pub fn with_target(mut self, prefix: impl Into<String>, level: LevelFilter) -> Self {
        let prefix = prefix.into();
        if prefix.is_empty() {
            self.base = level;
        } else {
            match self.rules.binary_search_by(|(key, _)| {
                prefix.len().cmp(&key.len()).then_with(|| key.cmp(&prefix))
            }) {
                Ok(index) => self.rules[index].1 = level,
                Err(index) => self.rules.insert(index, (prefix, level)),
            }
        }
        self
    }

    /// Returns the threshold for the longest matching prefix, or the base threshold.
    #[must_use]
    pub fn threshold(&self, target: &str) -> LevelFilter {
        self.rules
            .iter()
            .find(|(prefix, _)| target.starts_with(prefix))
            .map_or(self.base, |(_, level)| *level)
    }

    pub(crate) fn is_off(&self) -> bool {
        self.base == LevelFilter::Off
            && self
                .rules
                .iter()
                .all(|(_, level)| *level == LevelFilter::Off)
    }

    /// Tests a severity and target.
    #[must_use]
    pub fn enabled(&self, level: Level, target: &str) -> bool {
        self.threshold(target).allows(level)
    }

    /// Reads and validates `RUST_LOG`. An absent variable returns `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed directives or non-Unicode input.
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        match env::var("RUST_LOG") {
            Ok(value) => value.parse().map(Some),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => Err(ConfigError::NonUnicode),
        }
    }
}

/// Invalid environment or filter configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ConfigError {
    /// The environment value was not Unicode.
    NonUnicode,
    /// A comma-separated directive was malformed.
    Directive {
        /// One-based position of the directive.
        index: usize,
        /// The invalid directive.
        text: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonUnicode => out.write_str("RUST_LOG contains non-Unicode data"),
            Self::Directive { index, text } => {
                write!(out, "invalid filter directive {index}: {text:?}")
            }
        }
    }
}
impl Error for ConfigError {}

impl FromStr for Filter {
    type Err = ConfigError;

    /// Parses comma-separated `level` or `target=level` directives. Levels
    /// are case-insensitive and whitespace around tokens is ignored. The base
    /// defaults to INFO. The last directive for a prefix or the base wins.
    /// An empty or whitespace-only string selects defaults.
    ///
    /// Empty directives, invalid levels, and targets containing whitespace,
    /// control characters, `/`, `[`, `]`, or `*` are rejected.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut filter = Self::default();
        if text.trim().is_empty() {
            return Ok(filter);
        }
        for (index, directive) in text.split(',').enumerate() {
            let invalid = || ConfigError::Directive {
                index: index + 1,
                text: directive.into(),
            };
            if let Some((prefix, level)) = directive.split_once('=') {
                let prefix = prefix.trim();
                if prefix.is_empty()
                    || prefix.chars().any(|c| {
                        c.is_whitespace() || c.is_control() || matches!(c, '/' | '[' | ']' | '*')
                    })
                {
                    return Err(invalid());
                }
                filter = filter.with_target(prefix, level.parse().map_err(|_| invalid())?);
            } else {
                filter.base = directive.parse().map_err(|_| invalid())?;
            }
        }
        Ok(filter)
    }
}

impl From<LevelFilter> for Filter {
    fn from(level: LevelFilter) -> Self {
        Self::new(level)
    }
}
