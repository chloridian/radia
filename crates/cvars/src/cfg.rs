use thiserror::Error;

pub(crate) const MAX_BYTES: usize = 64 * 1024;
pub(crate) const MAX_LINES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CfgLine<'a> {
    Section { first: &'a str, second: &'a str, line: usize },
    Entry { name: &'a str, value: &'a str, line: usize },
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("{reason}")]
pub(crate) struct CfgError {
    pub line: usize,
    pub reason: CfgReason,
}

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub(crate) enum CfgReason {
    #[error("the file is longer than {MAX_BYTES} bytes")]
    TooLarge,
    #[error("the file has more than {MAX_LINES} sections and entries")]
    TooManyLines,
    #[error("a section header must be \"[first second]\"")]
    MalformedSection,
    #[error("the entry has no value")]
    MissingValue,
}

impl CfgLine<'_> {
    pub(crate) fn line(&self) -> usize {
        match *self {
            Self::Section { line, .. } | Self::Entry { line, .. } => line,
        }
    }
}

pub(crate) fn parse(text: &str) -> Result<Vec<CfgLine<'_>>, CfgError> {
    if text.len() > MAX_BYTES {
        return Err(CfgError { line: 1, reason: CfgReason::TooLarge });
    }
    let mut parsed = Vec::new();
    for line in lines(text) {
        let line = line?;
        if parsed.len() == MAX_LINES {
            return Err(CfgError { line: line.line(), reason: CfgReason::TooManyLines });
        }
        parsed.push(line);
    }
    Ok(parsed)
}

pub(crate) fn lines(text: &str) -> impl Iterator<Item = Result<CfgLine<'_>, CfgError>> {
    text.lines().enumerate().filter_map(|(index, raw)| {
        let content = raw.split_once('#').map_or(raw, |(content, _)| content).trim();
        (!content.is_empty()).then(|| parse_line(index + 1, content))
    })
}

fn parse_line(line: usize, content: &str) -> Result<CfgLine<'_>, CfgError> {
    if let Some(header) = content.strip_prefix('[') {
        let malformed = CfgError { line, reason: CfgReason::MalformedSection };
        let inner = header.strip_suffix(']').ok_or(malformed.clone())?;
        let mut tokens = inner.split_whitespace();
        return match (tokens.next(), tokens.next(), tokens.next()) {
            (Some(first), Some(second), None) => Ok(CfgLine::Section { first, second, line }),
            _ => Err(malformed),
        };
    }
    let (name, value) = content
        .split_once(char::is_whitespace)
        .map(|(name, value)| (name, value.trim()))
        .filter(|(_, value)| !value.is_empty())
        .ok_or(CfgError { line, reason: CfgReason::MissingValue })?;
    Ok(CfgLine::Entry { name, value, line })
}

#[cfg(test)]
#[path = "cfg_tests.rs"]
mod tests;
