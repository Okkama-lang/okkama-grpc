//! Request and response metadata.
//!
//! Names are lowercase. A name ending in `-bin` carries arbitrary bytes
//! (base64 on the wire); any other carries visible ASCII text. Values marked
//! sensitive are sent with HPACK's never-indexed flag. Values never appear in
//! failure messages or `Debug` output.
use crate::failure::Failure;
use tonic::metadata::{
    AsciiMetadataKey, AsciiMetadataValue, BinaryMetadataKey, BinaryMetadataValue, KeyAndValueRef, MetadataMap,
};

/// Header names a caller may not set: HTTP/2 and gRPC transport headers.
const RESERVED: [&str; 10] = [
    "te",
    "content-type",
    "user-agent",
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "trailer",
];

/// Metadata a call sends.
#[derive(Clone, Default)]
pub struct RequestMetadata {
    entries: Vec<(String, Vec<u8>, bool)>,
}

impl std::fmt::Debug for RequestMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.entries.iter().map(|(name, _, _)| name)).finish()
    }
}

impl RequestMetadata {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one entry; names may repeat. Checked when the call is made.
    pub fn add(&mut self, name: impl Into<String>, value: impl Into<Vec<u8>>, sensitive: bool) {
        self.entries.push((name.into(), value.into(), sensitive));
    }

    /// Copies the entries into a request's metadata.
    pub(crate) fn apply(&self, map: &mut MetadataMap) -> Result<(), Failure> {
        for (name, value, sensitive) in &self.entries {
            if name.starts_with("grpc-") || name.starts_with(':') || RESERVED.contains(&name.as_str()) {
                return Err(Failure::invalid(format!("metadata name {name} is reserved for the transport")));
            }
            if name.is_empty() || !name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.')) {
                return Err(Failure::invalid(format!(
                    "metadata name {name:?} must be nonempty lowercase a-z, 0-9, -, _ or ."
                )));
            }
            if name.ends_with("-bin") {
                let key = BinaryMetadataKey::from_bytes(name.as_bytes())
                    .map_err(|_| Failure::invalid(format!("metadata name {name} is invalid")))?;
                let mut value = BinaryMetadataValue::from_bytes(value);
                value.set_sensitive(*sensitive);
                map.append_bin(key, value);
            } else {
                let key = AsciiMetadataKey::from_bytes(name.as_bytes())
                    .map_err(|_| Failure::invalid(format!("metadata name {name} is invalid")))?;
                if !value.iter().all(|b| (0x20..=0x7e).contains(b)) {
                    return Err(Failure::invalid(format!(
                        "metadata {name} must be visible ASCII; use a name ending in -bin for bytes"
                    )));
                }
                let mut value = AsciiMetadataValue::try_from(value.as_slice())
                    .map_err(|_| Failure::invalid(format!("metadata {name} is not a valid header value")))?;
                value.set_sensitive(*sensitive);
                map.append(key, value);
            }
        }
        Ok(())
    }
}

/// Metadata a server sent: entries in order, names may repeat. Binary
/// (`-bin`) values are decoded; transport headers are left out.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    pub entries: Vec<(String, Vec<u8>)>,
}

impl std::fmt::Debug for Metadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.entries.iter().map(|(name, value)| (name, value.len()))).finish()
    }
}

/// Response headers that are transport, not application metadata.
const TRANSPORT: [&str; 9] = [
    "content-type",
    "grpc-status",
    "grpc-message",
    "grpc-status-details-bin",
    "grpc-encoding",
    "grpc-accept-encoding",
    "te",
    "trailer",
    "content-length",
];

impl Metadata {
    pub(crate) fn from_map(map: &MetadataMap) -> Self {
        let entries = map
            .iter()
            .filter_map(|entry| match entry {
                KeyAndValueRef::Ascii(key, value) => Some((key.as_str().to_owned(), value.as_bytes().to_vec())),
                // A binary value that is not valid base64 is dropped rather than guessed at.
                KeyAndValueRef::Binary(key, value) => Some((key.as_str().to_owned(), value.to_bytes().ok()?.to_vec())),
            })
            .filter(|(name, _)| !TRANSPORT.contains(&name.as_str()))
            .collect();
        Self { entries }
    }

    /// The first value of name.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.entries.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_values_are_checked() {
        let cases: [(&str, &[u8]); 6] = [
            ("grpc-timeout", b"1S"),
            ("content-type", b"x"),
            ("Upper", b"x"),
            ("", b"x"),
            ("x-text", b"tab\there"),
            ("x-text", "caf\u{e9}".as_bytes()),
        ];
        for (name, value) in cases {
            let mut metadata = RequestMetadata::new();
            metadata.add(name, value, false);
            let failure = metadata.apply(&mut MetadataMap::new()).expect_err(name);
            assert_eq!(failure.kind, "invalid_options");
            assert!(!failure.message.contains("caf"), "a value leaked into {failure}");
        }
    }

    #[test]
    fn text_binary_and_repeated_entries_round_trip() {
        let mut metadata = RequestMetadata::new();
        metadata.add("x-trace", b"abc".to_vec(), false);
        metadata.add("x-trace", b"def".to_vec(), false);
        metadata.add("x-raw-bin", vec![0, 255, 10], false);
        metadata.add("authorization", b"Bearer secret-token".to_vec(), true);
        let mut map = MetadataMap::new();
        metadata.apply(&mut map).unwrap();
        assert!(map.get("authorization").unwrap().is_sensitive());
        let back = Metadata::from_map(&map);
        assert_eq!(back.entries.len(), 4);
        assert_eq!(back.get("x-raw-bin"), Some(&[0u8, 255, 10][..]));
        let values: Vec<_> = map.get_all("x-trace").iter().map(|v| v.to_str().unwrap().to_owned()).collect();
        assert_eq!(values, ["abc", "def"]);
        let shown = format!("{metadata:?} {back:?}");
        assert!(!shown.contains("secret-token"), "{shown}");
    }
}
