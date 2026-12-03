use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use super::{BufferProblem, GltfError, Limit, document::Buffer};
use crate::paths::{self, ResolveError};

pub(super) fn load(path: &Path, buffers: &[Buffer]) -> Result<Vec<Vec<u8>>, GltfError> {
    let Some(folder) = path.parent() else {
        return Err(GltfError::OutsideFolder { path: path.to_owned() });
    };
    let mut loaded = Vec::with_capacity(buffers.len());
    for (index, buffer) in buffers.iter().enumerate() {
        loaded.push(load_one(path, folder, index, buffer)?);
    }
    Ok(loaded)
}

fn load_one(
    path: &Path,
    folder: &Path,
    index: usize,
    buffer: &Buffer,
) -> Result<Vec<u8>, GltfError> {
    let problem = |problem| GltfError::Buffer { path: path.to_owned(), index, problem };
    let Some(uri) = &buffer.uri else {
        return Err(problem(BufferProblem::MissingUri));
    };
    let Some(decoded) = percent_decode(uri) else {
        return Err(problem(BufferProblem::BadPercentEncoding));
    };
    let joined = folder.join(&decoded);
    let io_error = |source| GltfError::Io { path: joined.clone(), source };
    let resolved = match paths::resolve_inside(folder, &decoded) {
        Ok(resolved) => resolved,
        Err(ResolveError::Rule(rule)) => return Err(problem(BufferProblem::Uri(rule))),
        Err(ResolveError::Io(source)) => return Err(io_error(source)),
    };
    let Ok(length) = usize::try_from(buffer.byte_length) else {
        return Err(GltfError::Limit { path: path.to_owned(), limit: Limit::BufferBytes });
    };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| io_error(io::Error::from(io::ErrorKind::OutOfMemory)))?;
    let file = File::open(&resolved).map_err(io_error)?;
    file.take(buffer.byte_length).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() < length {
        return Err(problem(BufferProblem::Short));
    }
    Ok(bytes)
}

fn percent_decode(uri: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(uri.len());
    let mut bytes = uri.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = hex_value(bytes.next()?)?;
            let low = hex_value(bytes.next()?)?;
            decoded.push((high << 4) | low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).and_then(|value| u8::try_from(value).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_decodes_escapes() {
        let cases = [("a%20b.bin", "a b.bin"), ("plain.bin", "plain.bin"), ("%41%62", "Ab")];
        for (input, expected) in cases {
            assert_eq!(percent_decode(input).as_deref(), Some(expected), "{input}");
        }
    }

    #[test]
    fn percent_decode_rejects_bad_escapes() {
        for input in ["a%2", "a%zz", "%ff", "%"] {
            assert_eq!(percent_decode(input), None, "{input}");
        }
    }
}
