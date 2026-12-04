use peck_provider_protocol::{MAX_FRAME_BYTES, read_frame, write_frame};
use serde_json::{Value, json};
use std::io::{Cursor, ErrorKind};

#[test]
fn frames_are_individually_delimited_and_eof_is_distinct() {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &json!("first\nsecond")).unwrap();
    write_frame(&mut bytes, &true).unwrap();
    let mut input = Cursor::new(bytes);
    assert_eq!(
        read_frame::<_, Value>(&mut input).unwrap(),
        Some(json!("first\nsecond"))
    );
    assert_eq!(read_frame::<_, bool>(&mut input).unwrap(), Some(true));
    assert!(read_frame::<_, Value>(&mut input).unwrap().is_none());
}

#[test]
fn rejects_partial_invalid_and_oversized_frames() {
    for invalid in [b"null".as_slice(), b"xx\n", b"\n"] {
        assert!(read_frame::<_, Value>(&mut &*invalid).is_err());
    }
    let string = "x".repeat(MAX_FRAME_BYTES);
    let mut bytes = Vec::new();
    assert!(write_frame(&mut bytes, &string).is_err());
    assert!(bytes.is_empty());
    assert_eq!(
        read_frame::<_, Value>(&mut string.as_bytes())
            .unwrap_err()
            .kind(),
        ErrorKind::UnexpectedEof
    );
    let oversized = vec![b' '; MAX_FRAME_BYTES + 1];
    assert_eq!(
        read_frame::<_, Value>(&mut oversized.as_slice())
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
}
