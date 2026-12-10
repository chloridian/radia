use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use serde::de::DeserializeOwned;
use serde_saphyr::{Error as SaphyrError, MergeKeyPolicy};
use thiserror::Error;

#[derive(Debug, Error)]
pub(crate) enum YamlError {
    #[error("{0}")]
    Io(io::Error),
    #[error("over the size limit")]
    TooLarge,
    #[error("unknown field{}", at(*line, *column))]
    UnknownField { line: u64, column: u64 },
    #[error("missing field {field}")]
    MissingField { field: &'static str },
    #[error("invalid YAML{}", at(*line, *column))]
    Malformed { line: u64, column: u64 },
}

pub(crate) fn at(line: u64, column: u64) -> String {
    if line == 0 { String::new() } else { format!(" at line {line}, column {column}") }
}

pub(crate) fn read_yaml<T: DeserializeOwned>(
    path: &Path,
    limit: u64,
    max_depth: usize,
) -> Result<T, YamlError> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(YamlError::Io)?;
    if bytes.len() as u64 > limit {
        return Err(YamlError::TooLarge);
    }
    parse_yaml(&bytes, max_depth)
}

fn parse_yaml<T: DeserializeOwned>(bytes: &[u8], max_depth: usize) -> Result<T, YamlError> {
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_aliases: 0,
            max_anchors: 0,
            max_documents: 1,
            max_merge_keys: 0,
            max_depth: max_depth,
        },
        merge_keys: MergeKeyPolicy::Error,
    };
    serde_saphyr::from_slice_with_options(bytes, options).map_err(|error| {
        let (line, column) = error.location().map_or((0, 0), |at| (at.line(), at.column()));
        match error.without_snippet() {
            SaphyrError::SerdeUnknownField { .. } => YamlError::UnknownField { line, column },
            SaphyrError::SerdeMissingField { field, .. } => YamlError::MissingField { field },
            _ => YamlError::Malformed { line, column },
        }
    })
}
