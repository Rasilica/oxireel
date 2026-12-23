use oxireel::encode::{ConvertOptions, convert_parallel};
use std::io::{self, Cursor};

#[test]
fn cancellation_joins_decoder_and_preserves_error() {
    let mut encoded = Cursor::new(Vec::new());
    oxireel::encode::encode(
        &vec![96u8; 32 * 32 * 3 / 2 * 40][..],
        &mut encoded,
        32,
        32,
        25,
    )
    .unwrap();
    let err = convert_parallel(
        Cursor::new(encoded.into_inner()),
        Cursor::new(Vec::new()),
        ConvertOptions::default(),
        |n, _| {
            if n == 2 {
                Err(io::Error::other("cancel after two"))
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "cancel after two");
}
