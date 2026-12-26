//! RFC 8032 §7.1 test 1 (empty message). Ed25519 is deterministic, so a key and signature made
//! before the move to `ed25519-dalek` 3 must be byte-identical afterwards; this pins that.

use ed25519_dalek::{Signer, SigningKey, Verifier};

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
}

#[test]
fn rfc8032_test_1() {
    let seed: [u8; 32] = hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60").try_into().unwrap();
    let key = SigningKey::from_bytes(&seed);
    assert_eq!(
        key.verifying_key().to_bytes().to_vec(),
        hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    );
    let sig = key.sign(b"");
    assert_eq!(
        sig.to_bytes().to_vec(),
        hex("e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b")
    );
    assert!(key.verifying_key().verify(b"", &sig).is_ok());
    assert!(key.verifying_key().verify(b"x", &sig).is_err());
}

#[test]
fn the_shared_random_signing_key_helper_makes_distinct_working_keys() {
    let (a, b) = (siar_crypto::random_signing_key(), siar_crypto::random_signing_key());
    assert_ne!(a.to_bytes(), b.to_bytes());
    let sig = a.sign(b"hello");
    assert!(a.verifying_key().verify(b"hello", &sig).is_ok());
    assert!(b.verifying_key().verify(b"hello", &sig).is_err());
}
