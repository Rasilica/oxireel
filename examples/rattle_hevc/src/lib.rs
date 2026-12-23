// Independent arithmetic model for the project's single-layer HEVC header.
// The caller supplies a complete big-endian header and checks payload presence.
pub fn classify(word: u16) -> Option<u8> {
    let kind = word / 512;
    let suffix = word % 512;
    if kind < 64 && suffix > 0 && suffix < 8 {
        Some(kind as u8)
    } else {
        None
    }
}
