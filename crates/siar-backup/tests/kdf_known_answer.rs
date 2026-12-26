//! Existing encrypted backups depend on the key derivation staying byte-for-byte the same.
//! The expected value was produced by argon2 0.5.3 (before the move to 0.6, which was also
//! checked against 0.5.3 on 180 other derivations); an upgrade that changes it must fail here.

use argon2::{Algorithm, Argon2, Params, Version};

#[test]
fn argon2id_output_is_pinned() {
    let params = Params::new(32, 3, 4, Some(32)).unwrap();
    let mut out = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(b"siar-backup-kat", &[7u8; 16], &mut out)
        .unwrap();
    let hex: String = out.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "8facf7c63fadbbaf17052824f13da1dc21952c34336fa69510a66c9f1f6e5e61");
}
