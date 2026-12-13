//! IDs for owner mutations whose effect can be queried after a lost reply.
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn new_id() -> Result<String, String> {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("Cannot timestamp operation: {error}"))?
        .as_millis();
    let mut bytes = [0_u8; 16];
    bytes[..6].copy_from_slice(&now.to_be_bytes()[10..]);
    std::fs::File::open("/dev/urandom")
        .and_then(|mut rng| rng.read_exact(&mut bytes[6..]))
        .map_err(|error| format!("Cannot generate operation ID: {error}"))?;
    let bits = u128::from_be_bytes(bytes);
    Ok((0..26)
        .rev()
        .map(|i| ALPHABET[((bits >> (i * 5)) & 31) as usize] as char)
        .collect())
}
