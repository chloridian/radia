mod accessors;
mod buffers;
mod document;
mod error;
mod materials;
mod nodes;
mod read;
#[cfg(test)]
mod read_tests;

pub use error::{
    AccessorProblem, Attribute, BufferProblem, CameraProblem, GltfError, Limit, MaterialProblem,
    NodeProblem, PrimitiveProblem, SceneProblem,
};
pub(crate) use read::GltfFile;
pub use read::read_gltf;

pub(crate) const MAX_JSON_BYTES: u64 = 64 << 20;
const MAX_ACCESSORS: usize = 1_000_000;
const MAX_DEPTH: usize = 64;
const MAX_BUFFER_BYTES: u64 = 2 << 30;
const MAX_DISTANCE: f32 = 10_000.0;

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
